//! `caiman bind` (B-2375): Native C Header / Contract Binder + Sanitizer Harness + Crash-Isolated Worker.
//!
//! Subcommands:
//! - `caiman bind inspect <header.h> [-o <out.cbind.toml>] [--lib <LibName>] [--link <lib>]`
//! - `caiman bind generate <contract.cbind.toml> [--out-dir <dir>]`
//! - `caiman bind test <contract.cbind.toml> [--sanitize]`
//!
//! Pure Rust `std` only. Generates deterministic C11 ABI shims (`<stem>_shim.h`, `<stem>_shim.c`,
//! `<stem>_worker.c`) and idiomatic Caiman modules (`<stem>.cm`) supporting F1/F2/F3, `_Static_assert`
//! layout verification, `isolation = "worker"` subprocess supervision over pipes, and `Classified[T]`
//! PII sink wrappers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage: caiman bind inspect <header.h> [-o <out.cbind.toml>] [--lib <LibName>] [--link <lib>]
       caiman bind generate <contract.cbind.toml> [--out-dir <dir>]
       caiman bind test <contract.cbind.toml> [--sanitize]";

const PII_HINTS: &[&str] = &[
    "ssn",
    "token",
    "secret",
    "password",
    "passwd",
    "email",
    "pii",
    "tax_id",
    "account",
];

// =================================================================================================
// CLI Entrypoint
// =================================================================================================

pub fn main(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    }
    match args[0].as_str() {
        "inspect" => cmd_inspect(&args[1..]),
        "generate" => cmd_generate(&args[1..]),
        "test" => cmd_test(&args[1..]),
        "-h" | "--help" | "help" => {
            println!("{}", USAGE);
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("error: unknown `bind` subcommand `{}`\n{}", other, USAGE);
            ExitCode::from(2)
        }
    }
}

fn cmd_inspect(args: &[String]) -> ExitCode {
    let mut header_path: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut lib_name: Option<String> = None;
    let mut links: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" | "--out" => match it.next() {
                Some(v) => out_path = Some(v.clone()),
                None => {
                    eprintln!("error: {} needs a path", a);
                    return ExitCode::from(2);
                }
            },
            "--lib" => match it.next() {
                Some(v) => lib_name = Some(v.clone()),
                None => {
                    eprintln!("error: --lib needs a name");
                    return ExitCode::from(2);
                }
            },
            "--link" => match it.next() {
                Some(v) => {
                    for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !links.contains(&part.to_string()) {
                            links.push(part.to_string());
                        }
                    }
                }
                None => {
                    eprintln!("error: --link needs a library name");
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if header_path.replace(a.clone()).is_some() {
                    eprintln!("error: more than one header path given");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some(header_path) = header_path else {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    };
    let text = match std::fs::read_to_string(&header_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read `{}`: {}", header_path, e);
            return ExitCode::from(1);
        }
    };
    let header_name = Path::new(&header_path)
        .file_name()
        .map_or_else(|| header_path.clone(), |s| s.to_string_lossy().into_owned());
    let stem = Path::new(&header_name)
        .file_stem()
        .map_or_else(|| "binding".to_string(), |s| sanitize_ident(&s.to_string_lossy()));
    let lib = lib_name.unwrap_or_else(|| to_pascal_case(&stem));
    let toml_text = inspect_header_to_toml(&text, &header_name, &stem, &lib, &links);
    if let Some(out) = out_path {
        if let Some(parent) = Path::new(&out).parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("error: cannot create `{}`: {}", parent.display(), e);
                return ExitCode::from(1);
            }
        }
        if let Err(e) = std::fs::write(&out, &toml_text) {
            eprintln!("error: cannot write `{}`: {}", out, e);
            return ExitCode::from(1);
        }
    } else {
        print!("{}", toml_text);
    }
    ExitCode::SUCCESS
}

fn cmd_generate(args: &[String]) -> ExitCode {
    let mut contract_path: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--out-dir" => match it.next() {
                Some(v) => out_dir = Some(v.clone()),
                None => {
                    eprintln!("error: --out-dir needs a directory");
                    return ExitCode::from(2);
                }
            },
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if contract_path.replace(a.clone()).is_some() {
                    eprintln!("error: more than one contract path given");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some(contract_path) = contract_path else {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    };
    let contract = match load_contract(&contract_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", crate::loader::fatal_line(&e));
            return ExitCode::from(1);
        }
    };
    let dest_dir = match out_dir {
        Some(d) => PathBuf::from(d),
        None => Path::new(&contract_path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
    };
    if let Err(e) = write_generated(&contract, &dest_dir) {
        eprintln!("{}", crate::loader::fatal_line(&e));
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn cmd_test(args: &[String]) -> ExitCode {
    let mut contract_path: Option<String> = None;
    let mut sanitize = false;
    for a in args {
        match a.as_str() {
            "--sanitize" => sanitize = true,
            s if s.starts_with('-') => {
                eprintln!("error: unknown option `{}`\n{}", s, USAGE);
                return ExitCode::from(2);
            }
            _ => {
                if contract_path.replace(a.clone()).is_some() {
                    eprintln!("error: more than one contract path given");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let Some(contract_path) = contract_path else {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    };
    let contract = match load_contract(&contract_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", crate::loader::fatal_line(&e));
            return ExitCode::from(1);
        }
    };
    let contract_dir = Path::new(&contract_path)
        .canonicalize()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    match run_bind_test(&contract, &contract_dir, sanitize) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", crate::loader::fatal_line(&e));
            ExitCode::from(1)
        }
    }
}

// =================================================================================================
// Contract Data Model & Validation
// =================================================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Isolation {
    None,
    Worker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TypeKind {
    ReprC,
    Handle,
    Enum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusMap {
    None,
    NonZeroErr,
    NegErr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassifiedPolicy {
    Redact,
    AuditReveal,
}

#[derive(Debug, Clone)]
struct FieldSpec {
    name: String,
    ctype: String,
    cm_type: String,
    offset: Option<usize>,
    signed: Option<bool>,
}

#[derive(Debug, Clone)]
struct TypeSpec {
    name: String,
    kind: TypeKind,
    ctype: String,
    closes: String,
    reason: String,
    size: Option<usize>,
    align: Option<usize>,
    fields: Vec<FieldSpec>,
    variants: Vec<(String, Option<i64>)>,
}

#[derive(Debug, Clone)]
struct ParamSpec {
    name: String,
    cm_type: String,
    c_type: String,
}

#[derive(Debug, Clone)]
struct FnSpec {
    name: String,
    symbol: String,
    reason: String,
    blocking: bool,
    deadline_ms: Option<u64>,
    result_struct: Option<String>,
    status_type: String,
    isolation: Isolation,
    timeout_ms: u64,
    ret: String,
    status_map: StatusMap,
    classified_sinks: Vec<String>,
    classified_policy: ClassifiedPolicy,
    params: Vec<ParamSpec>,
}

#[derive(Debug, Clone)]
struct Contract {
    stem: String,
    lib: String,
    link: Vec<String>,
    header: String,
    isolation: Isolation,
    seed_standin: bool,
    max_probe_bytes: usize,
    error_type: String,
    types: Vec<TypeSpec>,
    fns: Vec<FnSpec>,
}

impl Contract {
    fn has_worker_isolation(&self) -> bool {
        self.isolation == Isolation::Worker || self.fns.iter().any(|f| f.isolation == Isolation::Worker)
    }

    fn has_handles(&self) -> bool {
        self.types.iter().any(|t| t.kind == TypeKind::Handle)
    }

    fn needs_error_enum(&self) -> bool {
        self.has_handles()
            || self.has_worker_isolation()
            || self.fns.iter().any(|f| {
                f.status_map != StatusMap::None || f.classified_policy == ClassifiedPolicy::AuditReveal
            })
    }

    fn needs_classified_import(&self) -> bool {
        self.fns.iter().any(|f| !f.classified_sinks.is_empty())
    }

    fn find_type(&self, name: &str) -> Option<&TypeSpec> {
        self.types.iter().find(|t| t.name == name)
    }

    fn is_handle(&self, name: &str) -> bool {
        self.types
            .iter()
            .any(|t| t.kind == TypeKind::Handle && t.name == name)
    }
}

// =================================================================================================
// Pure-Rust TOML Subset Parser for `.cbind.toml`
// =================================================================================================

#[derive(Debug, Clone)]
enum TVal {
    Str(String),
    Int(i64),
    Bool(bool),
    Arr(Vec<TVal>),
    Table(BTreeMap<String, TVal>),
}

impl TVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            TVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_int(&self) -> Option<i64> {
        match self {
            TVal::Int(n) => Some(*n),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            TVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[TVal]> {
        match self {
            TVal::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }
    fn as_table(&self) -> Option<&BTreeMap<String, TVal>> {
        match self {
            TVal::Table(t) => Some(t),
            _ => None,
        }
    }
}

struct TomlReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> TomlReader<'a> {
    fn new(src: &'a str) -> Self {
        TomlReader {
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self, allow_newlines: bool) {
        loop {
            while let Some(b) = self.peek() {
                if b == b' ' || b == b'\t' || b == b'\r' || (allow_newlines && b == b'\n') {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    if b == b'\n' {
                        break;
                    }
                    self.advance();
                }
                if allow_newlines && self.peek() == Some(b'\n') {
                    self.advance();
                    continue;
                }
            }
            break;
        }
    }

    fn parse_key(&mut self) -> Result<String, String> {
        self.skip_ws_and_comments(false);
        if self.peek() == Some(b'"') {
            return self.parse_string();
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                self.advance();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(format!("line {}: expected key", self.line));
        }
        Ok(String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let line = self.line;
        if self.advance() != Some(b'"') {
            return Err(format!("line {}: expected `\"`", line));
        }
        let mut out = String::new();
        loop {
            let Some(b) = self.advance() else {
                return Err(format!("line {}: unterminated string", line));
            };
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(esc) = self.advance() else {
                        return Err(format!("line {}: unterminated string escape", line));
                    };
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        other => {
                            out.push('\\');
                            out.push(other as char);
                        }
                    }
                }
                b'\n' => return Err(format!("line {}: newline in basic string", line)),
                other if other < 0x80 => out.push(other as char),
                first => {
                    // Preserve UTF-8 multi-byte sequence
                    let start = self.pos - 1;
                    let len = if first & 0xE0 == 0xC0 {
                        2
                    } else if first & 0xF0 == 0xE0 {
                        3
                    } else {
                        4
                    };
                    for _ in 1..len {
                        if self.advance().is_none() {
                            return Err(format!("line {}: truncated UTF-8 sequence", line));
                        }
                    }
                    let s = std::str::from_utf8(&self.bytes[start..self.pos])
                        .map_err(|_| format!("line {}: invalid UTF-8", line))?;
                    out.push_str(s);
                }
            }
        }
    }

    fn parse_value(&mut self) -> Result<TVal, String> {
        self.skip_ws_and_comments(false);
        let line = self.line;
        match self.peek() {
            Some(b'"') => self.parse_string().map(TVal::Str),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_inline_table(),
            Some(b't') if self.bytes[self.pos..].starts_with(b"true") => {
                for _ in 0..4 {
                    self.advance();
                }
                Ok(TVal::Bool(true))
            }
            Some(b'f') if self.bytes[self.pos..].starts_with(b"false") => {
                for _ in 0..5 {
                    self.advance();
                }
                Ok(TVal::Bool(false))
            }
            Some(b) if b == b'-' || b == b'+' || b.is_ascii_digit() => {
                let start = self.pos;
                self.advance();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() || c == b'_' {
                        self.advance();
                    } else {
                        break;
                    }
                }
                let raw = String::from_utf8_lossy(&self.bytes[start..self.pos]).replace('_', "");
                raw.parse::<i64>()
                    .map(TVal::Int)
                    .map_err(|_| format!("line {}: invalid integer `{}`", line, raw))
            }
            Some(b) => Err(format!("line {}: unexpected character `{}` in value", line, b as char)),
            None => Err(format!("line {}: unexpected EOF waiting for value", line)),
        }
    }

    fn parse_array(&mut self) -> Result<TVal, String> {
        let start_line = self.line;
        self.advance(); // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments(true);
            if self.peek() == Some(b']') {
                self.advance();
                return Ok(TVal::Arr(items));
            }
            if self.peek().is_none() {
                return Err(format!("line {}: unterminated array", start_line));
            }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments(true);
            match self.peek() {
                Some(b',') => {
                    self.advance();
                }
                Some(b']') => {
                    self.advance();
                    return Ok(TVal::Arr(items));
                }
                _ => return Err(format!("line {}: expected `,` or `]` in array", self.line)),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<TVal, String> {
        let start_line = self.line;
        self.advance(); // '{'
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws_and_comments(true);
            if self.peek() == Some(b'}') {
                self.advance();
                return Ok(TVal::Table(map));
            }
            if self.peek().is_none() {
                return Err(format!("line {}: unterminated inline table", start_line));
            }
            let key = self.parse_key()?;
            self.skip_ws_and_comments(false);
            if self.advance() != Some(b'=') {
                return Err(format!("line {}: expected `=` after `{}`", self.line, key));
            }
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws_and_comments(true);
            match self.peek() {
                Some(b',') => {
                    self.advance();
                }
                Some(b'}') => {
                    self.advance();
                    return Ok(TVal::Table(map));
                }
                _ => return Err(format!("line {}: expected `,` or `}}` in inline table", self.line)),
            }
        }
    }
}

enum SectionKind {
    Root,
    TypeNamed(String),
    TypeArray(usize),
    FnArray(usize),
}

fn load_contract(path: &str) -> Result<Contract, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read `{}`: {}", path, e))?;
    let default_stem = Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .map(|n| {
            n.strip_suffix(".cbind.toml")
                .or_else(|| n.strip_suffix(".toml"))
                .unwrap_or(&n)
                .to_string()
        })
        .unwrap_or_else(|| "binding".to_string());
    parse_contract(&text, &sanitize_ident(&default_stem))
}

fn parse_contract(text: &str, default_stem: &str) -> Result<Contract, String> {
    let mut rd = TomlReader::new(text);
    let mut root = BTreeMap::<String, TVal>::new();
    let mut named_types = BTreeMap::<String, BTreeMap<String, TVal>>::new();
    let mut type_tables = Vec::<BTreeMap<String, TVal>>::new();
    let mut fn_tables = Vec::<BTreeMap<String, TVal>>::new();
    let mut section = SectionKind::Root;

    loop {
        rd.skip_ws_and_comments(true);
        if rd.peek().is_none() {
            break;
        }
        if rd.peek() == Some(b'[') {
            let line = rd.line;
            rd.advance();
            if rd.peek() == Some(b'[') {
                rd.advance();
                let name = rd.parse_key()?;
                rd.skip_ws_and_comments(false);
                if rd.advance() != Some(b']') || rd.advance() != Some(b']') {
                    return Err(format!("line {}: expected `]]`", line));
                }
                match name.as_str() {
                    "type" => {
                        type_tables.push(BTreeMap::new());
                        section = SectionKind::TypeArray(type_tables.len() - 1);
                    }
                    "fn" => {
                        fn_tables.push(BTreeMap::new());
                        section = SectionKind::FnArray(fn_tables.len() - 1);
                    }
                    other => return Err(format!("line {}: unknown array table `[[{}]]`", line, other)),
                }
            } else {
                let first = rd.parse_key()?;
                rd.skip_ws_and_comments(false);
                if rd.peek() == Some(b'.') {
                    rd.advance();
                    let sub = rd.parse_key()?;
                    rd.skip_ws_and_comments(false);
                    if rd.advance() != Some(b']') {
                        return Err(format!("line {}: expected `]`", line));
                    }
                    if first != "types" {
                        return Err(format!("line {}: unknown section `[{}.{}]`", line, first, sub));
                    }
                    named_types.entry(sub.clone()).or_default();
                    section = SectionKind::TypeNamed(sub);
                } else {
                    return Err(format!("line {}: unknown section `[{}]`", line, first));
                }
            }
            rd.skip_ws_and_comments(false);
            if matches!(rd.peek(), Some(b) if b != b'\n') {
                return Err(format!("line {}: trailing tokens after section header", line));
            }
            continue;
        }

        let line = rd.line;
        let key = rd.parse_key()?;
        rd.skip_ws_and_comments(false);
        if rd.advance() != Some(b'=') {
            return Err(format!("line {}: expected `=` after `{}`", line, key));
        }
        let val = rd.parse_value()?;
        rd.skip_ws_and_comments(false);
        if matches!(rd.peek(), Some(b) if b != b'\n') {
            return Err(format!("line {}: trailing tokens after value", line));
        }
        let target = match &section {
            SectionKind::Root => &mut root,
            SectionKind::TypeNamed(n) => named_types.get_mut(n).expect("exists"),
            SectionKind::TypeArray(i) => &mut type_tables[*i],
            SectionKind::FnArray(i) => &mut fn_tables[*i],
        };
        if target.insert(key.clone(), val).is_some() {
            return Err(format!("line {}: duplicate key `{}`", line, key));
        }
    }

    let stem = root
        .get("stem")
        .and_then(TVal::as_str)
        .map(sanitize_ident)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_stem.to_string());
    let lib = root
        .get("lib")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| to_pascal_case(&stem));
    let link = match root.get("link") {
        None => Vec::new(),
        Some(TVal::Str(s)) => {
            if s.is_empty() {
                Vec::new()
            } else {
                vec![s.clone()]
            }
        }
        Some(TVal::Arr(arr)) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "`link` array elements must be strings".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("`link` must be a string or list of strings".to_string()),
    };
    let header = root
        .get("header")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required top-level `header = \"...\"`".to_string())?;
    let _shim_header = root
        .get("shim_header")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "stdint.h".to_string());
    let isolation = parse_isolation(root.get("isolation").and_then(TVal::as_str).unwrap_or("none"))?;
    let timeout_ms = root
        .get("timeout_ms")
        .and_then(TVal::as_int)
        .map(|n| if n > 0 { n as u64 } else { 5000 })
        .unwrap_or(5000);
    let seed_standin = root.get("seed_standin").and_then(TVal::as_bool).unwrap_or(false);
    let max_probe_bytes = match root.get("max_probe_bytes") {
        None => 1 << 20,
        Some(v) => {
            let n = v
                .as_int()
                .ok_or_else(|| "`max_probe_bytes` must be a positive integer".to_string())?;
            if n <= 0 {
                return Err("`max_probe_bytes` must be > 0".to_string());
            }
            n as usize
        }
    };
    let error_type = root
        .get("error_type")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "BindError".to_string());

    let mut types = Vec::new();
    for (name, tbl) in named_types {
        types.push(build_type_spec(Some(name), &tbl)?);
    }
    for tbl in type_tables {
        types.push(build_type_spec(None, &tbl)?);
    }

    let mut fns = Vec::new();
    for tbl in fn_tables {
        fns.push(build_fn_spec(&tbl, isolation, timeout_ms)?);
    }

    Ok(Contract {
        stem,
        lib,
        link,
        header,
        isolation,
        seed_standin,
        max_probe_bytes,
        error_type,
        types,
        fns,
    })
}

fn parse_isolation(s: &str) -> Result<Isolation, String> {
    match s {
        "none" => Ok(Isolation::None),
        "worker" => Ok(Isolation::Worker),
        other => Err(format!("unknown `isolation` value `{}` (expected \"none\" or \"worker\")", other)),
    }
}

fn build_type_spec(named: Option<String>, tbl: &BTreeMap<String, TVal>) -> Result<TypeSpec, String> {
    let name = named
        .or_else(|| tbl.get("name").and_then(TVal::as_str).map(str::to_string))
        .ok_or_else(|| "type entry missing `name`".to_string())?;
    let kind = match tbl.get("kind").and_then(TVal::as_str).unwrap_or("repr_c") {
        "repr_c" => TypeKind::ReprC,
        "handle" => TypeKind::Handle,
        "enum" => TypeKind::Enum,
        other => return Err(format!("type `{}`: unknown kind `{}`", name, other)),
    };
    let ctype = tbl
        .get("ctype")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.clone());
    let closes = tbl
        .get("closes")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    if kind == TypeKind::Handle && closes.is_empty() {
        return Err(format!("handle type `{}` requires `closes = \"...\"`", name));
    }
    let reason = tbl
        .get("reason")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("releases the `{}` C handle", name));
    let size = match tbl.get("size") {
        None => None,
        Some(v) => Some(
            v.as_int()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("type `{}`: `size` must be > 0", name))? as usize,
        ),
    };
    let align = match tbl.get("align") {
        None => None,
        Some(v) => Some(
            v.as_int()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("type `{}`: `align` must be > 0", name))? as usize,
        ),
    };

    let mut fields = Vec::new();
    if let Some(arr) = tbl.get("fields") {
        let items = arr
            .as_arr()
            .ok_or_else(|| format!("type `{}`: `fields` must be an array", name))?;
        for item in items {
            let ft = item
                .as_table()
                .ok_or_else(|| format!("type `{}`: each field must be an inline table", name))?;
            let fname = ft
                .get("name")
                .and_then(TVal::as_str)
                .ok_or_else(|| format!("type `{}`: field missing `name`", name))?
                .to_string();
            let fctype = ft
                .get("ctype")
                .and_then(TVal::as_str)
                .ok_or_else(|| format!("type `{}` field `{}`: missing `ctype`", name, fname))?
                .to_string();
            let fcm = ft
                .get("cm_type")
                .and_then(TVal::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| infer_cm_scalar_or_opaque(&fctype));
            let offset = match ft.get("offset") {
                None => None,
                Some(v) => Some(
                    v.as_int()
                        .filter(|n| *n >= 0)
                        .ok_or_else(|| format!("type `{}` field `{}`: `offset` must be >= 0", name, fname))?
                        as usize,
                ),
            };
            let signed = match ft.get("signed") {
                None => None,
                Some(v) => Some(
                    v.as_bool()
                        .ok_or_else(|| format!("type `{}` field `{}`: `signed` must be bool", name, fname))?,
                ),
            };
            fields.push(FieldSpec {
                name: fname,
                ctype: fctype,
                cm_type: fcm,
                offset,
                signed,
            });
        }
    }

    let mut variants = Vec::new();
    if let Some(arr) = tbl.get("variants") {
        let items = arr
            .as_arr()
            .ok_or_else(|| format!("type `{}`: `variants` must be an array", name))?;
        for item in items {
            match item {
                TVal::Str(s) => variants.push((s.clone(), None)),
                TVal::Table(vt) => {
                    let vname = vt
                        .get("name")
                        .and_then(TVal::as_str)
                        .ok_or_else(|| format!("type `{}`: variant missing `name`", name))?
                        .to_string();
                    let val = vt.get("value").and_then(TVal::as_int);
                    variants.push((vname, val));
                }
                _ => return Err(format!("type `{}`: invalid variant entry", name)),
            }
        }
    }

    Ok(TypeSpec {
        name,
        kind,
        ctype,
        closes,
        reason,
        size,
        align,
        fields,
        variants,
    })
}

fn build_fn_spec(
    tbl: &BTreeMap<String, TVal>,
    default_iso: Isolation,
    default_timeout: u64,
) -> Result<FnSpec, String> {
    let name = tbl
        .get("name")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .ok_or_else(|| "[[fn]] entry missing `name`".to_string())?;
    let symbol = tbl
        .get("symbol")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.clone());
    let reason = tbl
        .get("reason")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("calls `{}` across the C ABI boundary", symbol));
    let blocking = tbl.get("blocking").and_then(TVal::as_bool).unwrap_or(false);
    let deadline_ms = match tbl.get("deadline_ms") {
        None => None,
        Some(v) => {
            let n = v
                .as_int()
                .ok_or_else(|| format!("fn `{}`: `deadline_ms` must be an integer", name))?;
            if !(1..=600_000).contains(&n) {
                return Err(format!("fn `{}`: `deadline_ms` must be in 1..=600000", name));
            }
            Some(n as u64)
        }
    };
    if blocking && deadline_ms.is_none() {
        return Err(format!("fn `{}`: `blocking = true` requires `deadline_ms`", name));
    }
    let result_struct = tbl
        .get("result_struct")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());
    let status_type = tbl
        .get("status_type")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Int32".to_string());
    let isolation = match tbl.get("isolation").and_then(TVal::as_str) {
        None => default_iso,
        Some(s) => parse_isolation(s)?,
    };
    let timeout_ms = match tbl.get("timeout_ms") {
        None => deadline_ms.unwrap_or(default_timeout),
        Some(v) => {
            let n = v
                .as_int()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("fn `{}`: `timeout_ms` must be > 0", name))?;
            n as u64
        }
    };
    let ret = tbl
        .get("ret")
        .and_then(TVal::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unit".to_string());
    let status_map = match tbl.get("status_map").and_then(TVal::as_str).unwrap_or("none") {
        "none" => StatusMap::None,
        "nonzero_err" => StatusMap::NonZeroErr,
        "neg_err" => StatusMap::NegErr,
        other => return Err(format!("fn `{}`: unknown `status_map` `{}`", name, other)),
    };
    let classified_sinks = match tbl.get("classified_sinks") {
        None => Vec::new(),
        Some(v) => v
            .as_arr()
            .ok_or_else(|| format!("fn `{}`: `classified_sinks` must be an array", name))?
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("fn `{}`: `classified_sinks` items must be strings", name))
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let classified_policy = match tbl
        .get("classified_policy")
        .and_then(TVal::as_str)
        .unwrap_or("redact")
    {
        "redact" => ClassifiedPolicy::Redact,
        "audit_reveal" => ClassifiedPolicy::AuditReveal,
        other => return Err(format!("fn `{}`: unknown `classified_policy` `{}`", name, other)),
    };
    let mut params = Vec::new();
    if let Some(arr) = tbl.get("params") {
        let items = arr
            .as_arr()
            .ok_or_else(|| format!("fn `{}`: `params` must be an array", name))?;
        for item in items {
            let pt = item
                .as_table()
                .ok_or_else(|| format!("fn `{}`: each param must be an inline table", name))?;
            let pname = pt
                .get("name")
                .and_then(TVal::as_str)
                .ok_or_else(|| format!("fn `{}`: param missing `name`", name))?
                .to_string();
            let cm_type = pt
                .get("cm_type")
                .and_then(TVal::as_str)
                .ok_or_else(|| format!("fn `{}` param `{}`: missing `cm_type`", name, pname))?
                .to_string();
            let c_type = pt
                .get("c_type")
                .and_then(TVal::as_str)
                .map(str::to_string)
                .unwrap_or_default();
            params.push(ParamSpec {
                name: pname,
                cm_type,
                c_type,
            });
        }
    }

    Ok(FnSpec {
        name,
        symbol,
        reason,
        blocking,
        deadline_ms,
        result_struct,
        status_type,
        isolation,
        timeout_ms,
        ret,
        status_map,
        classified_sinks,
        classified_policy,
        params,
    })
}

// =================================================================================================
// C11 Header Inspector (`caiman bind inspect`)
// =================================================================================================

fn strip_c_comments_and_preproc(src: &str) -> String {
    // 1. Strip /* ... */ and // ... comments while preserving line breaks
    let bytes = src.as_bytes();
    let mut no_comments = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            no_comments.push(q as char);
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                no_comments.push(c as char);
                i += 1;
                if c == b'\\' && i < bytes.len() {
                    no_comments.push(bytes[i] as char);
                    i += 1;
                } else if c == q {
                    break;
                }
            }
        } else {
            no_comments.push(bytes[i] as char);
            i += 1;
        }
    }
    // 2. Strip preprocessor lines (`#...` with backslash continuations)
    let mut out = String::with_capacity(no_comments.len());
    let mut cont = false;
    for line in no_comments.lines() {
        let trimmed = line.trim();
        if cont || trimmed.starts_with('#') {
            cont = trimmed.ends_with('\\');
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn split_c_top_items(clean: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut brace = 0i32;
    let mut paren = 0i32;
    let mut chars = clean.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                brace += 1;
                cur.push(c);
            }
            '}' => {
                brace -= 1;
                cur.push(c);
                // If an inline function definition ended at brace 0 (`Ret f(...) { ... }`), emit prototype part
                if brace == 0 && paren == 0 {
                    // Check if next non-ws token is ';' (struct/enum typedef) or not (inline fn)
                    let mut look = chars.clone();
                    let mut next_non_ws = None;
                    for nc in look.by_ref() {
                        if !nc.is_whitespace() {
                            next_non_ws = Some(nc);
                            break;
                        }
                    }
                    if next_non_ws != Some(';')
                        && !cur.trim_start().starts_with("typedef")
                        && !cur.trim_start().starts_with("struct")
                        && !cur.trim_start().starts_with("enum")
                    {
                        if let Some(open_b) = cur.find('{') {
                            let proto = cur[..open_b].trim().to_string();
                            if !proto.is_empty() {
                                items.push(proto);
                            }
                        }
                        cur.clear();
                    }
                }
            }
            '(' => {
                paren += 1;
                cur.push(c);
            }
            ')' => {
                paren = (paren - 1).max(0);
                cur.push(c);
            }
            ';' if brace == 0 && paren == 0 => {
                let s = cur.trim().to_string();
                if !s.is_empty() {
                    items.push(s);
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    items
}

struct InspectedField {
    name: String,
    ctype: String,
    cm_type: String,
    signed: Option<bool>,
}

struct InspectedType {
    name: String,
    kind: &'static str,
    ctype: String,
    fields: Vec<InspectedField>,
    variants: Vec<(String, Option<i64>)>,
}

struct InspectedParam {
    name: String,
    cm_type: String,
    c_type: String,
}

struct InspectedFn {
    name: String,
    symbol: String,
    ret: String,
    params: Vec<InspectedParam>,
    pii_sinks: Vec<String>,
}

fn inspect_header_to_toml(
    src: &str,
    header_name: &str,
    stem: &str,
    lib: &str,
    links: &[String],
) -> String {
    let clean = strip_c_comments_and_preproc(src);
    let items = split_c_top_items(&clean);

    let mut types: Vec<InspectedType> = Vec::new();
    let mut scalar_aliases: BTreeMap<String, String> = BTreeMap::new();
    let mut handle_names: Vec<String> = Vec::new();
    let mut fns: Vec<InspectedFn> = Vec::new();

    for item in &items {
        let norm = normalize_ws(item);
        if norm.is_empty() || norm.starts_with("extern \"C\"") {
            continue;
        }
        if let Some(t) = parse_c_struct_or_enum(&norm, &scalar_aliases, &mut handle_names) {
            if !types.iter().any(|x| x.name == t.name) {
                types.push(t);
            }
            continue;
        }
        if let Some((alias, base)) = parse_c_scalar_typedef(&norm) {
            scalar_aliases.insert(alias, base);
            continue;
        }
        if let Some(f) = parse_c_fn_proto(&norm, &scalar_aliases, &handle_names) {
            fns.push(f);
        }
    }

    let mut out = String::new();
    out.push_str(&format!("# Generated by `caiman bind inspect {}`\n", header_name));
    out.push_str(&format!("stem = \"{}\"\n", escape_toml_str(stem)));
    out.push_str(&format!("lib = \"{}\"\n", escape_toml_str(lib)));
    let link_list = links
        .iter()
        .map(|l| format!("\"{}\"", escape_toml_str(l)))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("link = [{}]\n", link_list));
    out.push_str(&format!("header = \"{}\"\n", escape_toml_str(header_name)));
    out.push_str("shim_header = \"stdint.h\"\n");
    out.push_str("isolation = \"none\"\n");
    out.push_str("seed_standin = false\n");

    for t in &types {
        out.push('\n');
        out.push_str("[[type]]\n");
        out.push_str(&format!("name = \"{}\"\n", escape_toml_str(&t.name)));
        out.push_str(&format!("kind = \"{}\"\n", t.kind));
        out.push_str(&format!("ctype = \"{}\"\n", escape_toml_str(&t.ctype)));
        if t.kind == "handle" {
            out.push_str(&format!("closes = \"{}_close\"\n", to_snake_case(&t.name)));
        }
        if !t.fields.is_empty() {
            out.push_str("fields = [\n");
            for f in &t.fields {
                let signed_part = match f.signed {
                    Some(b) => format!(", signed = {}", b),
                    None => String::new(),
                };
                out.push_str(&format!(
                    "  {{ name = \"{}\", ctype = \"{}\", cm_type = \"{}\"{} }},\n",
                    escape_toml_str(&f.name),
                    escape_toml_str(&f.ctype),
                    escape_toml_str(&f.cm_type),
                    signed_part
                ));
            }
            out.push_str("]\n");
        }
        if !t.variants.is_empty() {
            out.push_str("variants = [\n");
            for (v, val) in &t.variants {
                match val {
                    Some(n) => out.push_str(&format!(
                        "  {{ name = \"{}\", value = {} }},\n",
                        escape_toml_str(v),
                        n
                    )),
                    None => out.push_str(&format!("  \"{}\",\n", escape_toml_str(v))),
                }
            }
            out.push_str("]\n");
        }
    }

    for f in &fns {
        out.push('\n');
        out.push_str("[[fn]]\n");
        out.push_str(&format!("name = \"{}\"\n", escape_toml_str(&f.name)));
        out.push_str(&format!("symbol = \"{}\"\n", escape_toml_str(&f.symbol)));
        out.push_str(&format!(
            "reason = \"calls `{}` within declared slice lengths; retains no caller pointers\"\n",
            escape_toml_str(&f.symbol)
        ));
        out.push_str(&format!("ret = \"{}\"\n", escape_toml_str(&f.ret)));
        if !f.pii_sinks.is_empty() {
            let list = f
                .pii_sinks
                .iter()
                .map(|s| format!("\"{}\"", escape_toml_str(s)))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("# candidate classified_sinks = [{}]\n", list));
            out.push_str("# classified_policy = \"redact\" # or \"audit_reveal\"\n");
        }
        out.push_str("params = [\n");
        for p in &f.params {
            out.push_str(&format!(
                "  {{ name = \"{}\", cm_type = \"{}\", c_type = \"{}\" }},\n",
                escape_toml_str(&p.name),
                escape_toml_str(&p.cm_type),
                escape_toml_str(&p.c_type)
            ));
        }
        out.push_str("]\n");
    }

    out
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_c_scalar_typedef(norm: &str) -> Option<(String, String)> {
    let rest = norm.strip_prefix("typedef ")?.trim();
    if rest.contains('{') || rest.contains('(') {
        return None;
    }
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let alias = parts.last()?.trim_start_matches('*');
    if !is_c_ident(alias) {
        return None;
    }
    let base = parts[..parts.len() - 1].join(" ");
    // `typedef struct Foo Foo;` is a forward-declared opaque handle, handled separately
    if base.starts_with("struct ") && base.strip_prefix("struct ") == Some(alias) {
        return None;
    }
    Some((alias.to_string(), base))
}

fn parse_c_struct_or_enum(
    norm: &str,
    scalar_aliases: &BTreeMap<String, String>,
    handle_names: &mut Vec<String>,
) -> Option<InspectedType> {
    let (is_typedef, body_str) = if let Some(r) = norm.strip_prefix("typedef ") {
        (true, r.trim())
    } else {
        (false, norm)
    };

    // Opaque forward typedef: `typedef struct Foo Foo;`
    if is_typedef && body_str.starts_with("struct ") && !body_str.contains('{') {
        let rest = body_str.strip_prefix("struct ")?.trim();
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() == 2 && is_c_ident(parts[1]) {
            let name = parts[1].to_string();
            if !handle_names.contains(&name) {
                handle_names.push(name.clone());
            }
            return Some(InspectedType {
                name,
                kind: "handle",
                ctype: format!("struct {}", parts[0]),
                fields: Vec::new(),
                variants: Vec::new(),
            });
        }
        return None;
    }

    if body_str.starts_with("struct ") || body_str.starts_with("struct{") {
        let open = body_str.find('{')?;
        let close = body_str.rfind('}')?;
        if close <= open {
            return None;
        }
        let header = body_str[..open].trim();
        let tag = header.strip_prefix("struct").map(str::trim).unwrap_or("");
        let tail = body_str[close + 1..].trim();
        let name = if is_typedef && is_c_ident(tail) {
            tail.to_string()
        } else if !tag.is_empty() && is_c_ident(tag) {
            tag.to_string()
        } else {
            return None;
        };
        let ctype = if is_typedef && is_c_ident(tail) && tag.is_empty() {
            tail.to_string()
        } else if !tag.is_empty() {
            format!("struct {}", tag)
        } else {
            name.clone()
        };
        let inner = &body_str[open + 1..close];
        let mut fields = Vec::new();
        let mut has_ptr = false;
        for raw_f in split_c_struct_fields(inner) {
            if raw_f.contains('*') {
                has_ptr = true;
            }
            if let Some(f) = parse_c_field(raw_f, scalar_aliases) {
                if f.ctype.contains('*') {
                    has_ptr = true;
                }
                fields.push(f);
            }
        }
        let kind = if has_ptr {
            if !handle_names.contains(&name) {
                handle_names.push(name.clone());
            }
            "handle"
        } else {
            "repr_c"
        };
        return Some(InspectedType {
            name,
            kind,
            ctype,
            fields,
            variants: Vec::new(),
        });
    }

    if body_str.starts_with("enum ") || body_str.starts_with("enum{") {
        let open = body_str.find('{')?;
        let close = body_str.rfind('}')?;
        if close <= open {
            return None;
        }
        let header = body_str[..open].trim();
        let tag = header.strip_prefix("enum").map(str::trim).unwrap_or("");
        let tail = body_str[close + 1..].trim();
        let name = if is_typedef && is_c_ident(tail) {
            tail.to_string()
        } else if !tag.is_empty() && is_c_ident(tag) {
            tag.to_string()
        } else {
            return None;
        };
        let ctype = if is_typedef && is_c_ident(tail) && tag.is_empty() {
            tail.to_string()
        } else if !tag.is_empty() {
            format!("enum {}", tag)
        } else {
            name.clone()
        };
        let inner = &body_str[open + 1..close];
        let mut variants = Vec::new();
        for raw_v in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((vn, vv)) = raw_v.split_once('=') {
                variants.push((vn.trim().to_string(), vv.trim().parse::<i64>().ok()));
            } else if is_c_ident(raw_v) {
                variants.push((raw_v.to_string(), None));
            }
        }
        return Some(InspectedType {
            name,
            kind: "enum",
            ctype,
            fields: Vec::new(),
            variants,
        });
    }

    None
}

fn split_c_struct_fields(inner: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut brace = 0i32;
    let mut paren = 0i32;
    let mut start = 0usize;
    for (idx, c) in inner.char_indices() {
        match c {
            '{' => brace += 1,
            '}' => brace = (brace - 1).max(0),
            '(' => paren += 1,
            ')' => paren = (paren - 1).max(0),
            ';' if brace == 0 && paren == 0 => {
                let s = inner[start..idx].trim();
                if !s.is_empty() {
                    fields.push(s);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        fields.push(tail);
    }
    fields
}

fn strip_c_handle_qualifiers(s: &str) -> &str {
    let mut cur = s.trim();
    loop {
        let next = cur
            .strip_prefix("const ")
            .or_else(|| cur.strip_prefix("volatile "))
            .or_else(|| cur.strip_prefix("restrict "))
            .or_else(|| cur.strip_prefix("struct "))
            .map(str::trim);
        match next {
            Some(n) => cur = n,
            None => return cur,
        }
    }
}

fn strip_c_ptr_suffix(ct: &str) -> Option<&str> {
    let mut s = ct.trim();
    loop {
        let next = s
            .strip_suffix(" const")
            .or_else(|| s.strip_suffix(" volatile"))
            .or_else(|| s.strip_suffix(" restrict"))
            .map(str::trim);
        match next {
            Some(n) => s = n,
            None => break,
        }
    }
    s.strip_suffix('*').map(str::trim)
}

fn parse_c_field(raw: &str, scalar_aliases: &BTreeMap<String, String>) -> Option<InspectedField> {
    let raw = raw.trim();
    // Skip nested anonymous struct/union declarations (`struct { ... } inner`)
    if raw.contains('{') || raw.contains('}') {
        return None;
    }
    // Function pointer field: `void (*release)(struct ArrowSchema*)`
    if let Some(p_open) = raw.find("(*") {
        if let Some(p_close) = raw[p_open + 2..].find(')') {
            let fname = raw[p_open + 2..p_open + 2 + p_close].trim();
            if is_c_ident(fname) {
                return Some(InspectedField {
                    name: fname.to_string(),
                    ctype: raw.to_string(),
                    cm_type: "UInt64".to_string(),
                    signed: None,
                });
            }
        }
    }
    // Strip array suffix `[N]` for field name extraction
    let base_raw = if let Some(idx) = raw.find('[') {
        raw[..idx].trim()
    } else {
        raw
    };
    let (ty_part, name_part) = split_c_type_and_name(base_raw)?;
    let (cm_type, signed) = ctype_to_cm_and_sign(&ty_part, scalar_aliases);
    Some(InspectedField {
        name: name_part,
        ctype: ty_part,
        cm_type,
        signed,
    })
}

fn split_c_type_and_name(decl: &str) -> Option<(String, String)> {
    let decl = decl.trim();
    let mut idx = decl.len();
    for (pos, c) in decl.char_indices().rev() {
        if c.is_ascii_alphanumeric() || c == '_' {
            idx = pos;
        } else {
            break;
        }
    }
    let name = decl[idx..].trim();
    if !is_c_ident(name) {
        return None;
    }
    let ty = decl[..idx].trim();
    if ty.is_empty() {
        return None;
    }
    Some((normalize_c_ptr_spacing(ty), name.to_string()))
}

fn normalize_c_ptr_spacing(ty: &str) -> String {
    let mut s = normalize_ws(ty);
    s = s.replace(" *", "*");
    s
}

fn ctype_to_cm_and_sign(ctype: &str, aliases: &BTreeMap<String, String>) -> (String, Option<bool>) {
    let resolved = aliases.get(ctype).map(String::as_str).unwrap_or(ctype);
    match resolved.trim() {
        "int8_t" | "signed char" => ("Int8".to_string(), Some(true)),
        "int16_t" | "short" | "short int" => ("Int16".to_string(), Some(true)),
        "int32_t" | "int" => ("Int32".to_string(), Some(true)),
        "int64_t" | "long" | "long int" | "long long" | "ssize_t" | "ptrdiff_t" => {
            ("Int64".to_string(), Some(true))
        }
        "uint8_t" | "unsigned char" => ("UInt8".to_string(), Some(false)),
        "uint16_t" | "unsigned short" => ("UInt16".to_string(), Some(false)),
        "uint32_t" | "unsigned int" | "unsigned" => ("UInt32".to_string(), Some(false)),
        "uint64_t" | "unsigned long" | "unsigned long long" | "size_t" => {
            ("UInt64".to_string(), Some(false))
        }
        "double" | "float" => ("Float".to_string(), None),
        "bool" | "_Bool" => ("Bool".to_string(), None),
        other => (other.to_string(), None),
    }
}

fn parse_c_fn_proto(
    norm: &str,
    scalar_aliases: &BTreeMap<String, String>,
    handle_names: &[String],
) -> Option<InspectedFn> {
    if norm.starts_with("typedef ") {
        return None;
    }
    let open = norm.find('(')?;
    let close = norm.rfind(')')?;
    if close <= open {
        return None;
    }
    let before = norm[..open].trim();
    let before = before
        .trim_start_matches("extern ")
        .trim_start_matches("static ")
        .trim_start_matches("inline ")
        .trim_start_matches("static ")
        .trim();
    let (ret_c, fn_name) = split_c_type_and_name(before)?;
    let raw_params = norm[open + 1..close].trim();
    let mut parsed_raw: Vec<(String, String)> = Vec::new();
    if !raw_params.is_empty() && raw_params != "void" {
        for (idx, p) in raw_params.split(',').enumerate() {
            let p = p.trim();
            if p == "..." {
                return None;
            }
            if let Some((ct, pn)) = split_c_type_and_name(p) {
                parsed_raw.push((ct, pn));
            } else {
                parsed_raw.push((normalize_c_ptr_spacing(p), format!("arg{}", idx)));
            }
        }
    }

    let mut params = Vec::new();
    let mut i = 0;
    while i < parsed_raw.len() {
        let (ct, pn) = &parsed_raw[i];
        let next_is_len = i + 1 < parsed_raw.len()
            && matches!(
                scalar_aliases
                    .get(&parsed_raw[i + 1].0)
                    .map(String::as_str)
                    .unwrap_or(&parsed_raw[i + 1].0),
                "size_t" | "int64_t" | "uint64_t" | "int32_t" | "uint32_t" | "int"
            )
            && (parsed_raw[i + 1].1.ends_with("len")
                || parsed_raw[i + 1].1.ends_with("length")
                || parsed_raw[i + 1].1.ends_with("size")
                || parsed_raw[i + 1].1 == "n");

        if next_is_len && matches!(ct.as_str(), "const uint8_t*" | "const void*") {
            params.push(InspectedParam {
                name: pn.clone(),
                cm_type: "borrow Bytes".to_string(),
                c_type: format!("{}, {}", ct, parsed_raw[i + 1].0),
            });
            i += 2;
            continue;
        }
        if next_is_len && matches!(ct.as_str(), "uint8_t*" | "void*") {
            params.push(InspectedParam {
                name: pn.clone(),
                cm_type: "var Bytes".to_string(),
                c_type: format!("{}, {}", ct, parsed_raw[i + 1].0),
            });
            i += 2;
            continue;
        }
        if next_is_len && ct == "const char*" {
            params.push(InspectedParam {
                name: pn.clone(),
                cm_type: "borrow Str".to_string(),
                c_type: format!("{}, {}", ct, parsed_raw[i + 1].0),
            });
            i += 2;
            continue;
        }
        if ct == "const char*" {
            params.push(InspectedParam {
                name: pn.clone(),
                cm_type: "borrow Str".to_string(),
                c_type: ct.clone(),
            });
            i += 1;
            continue;
        }
        if let Some(base_ptr) = strip_c_ptr_suffix(ct) {
            let clean_base = strip_c_handle_qualifiers(base_ptr);
            if handle_names.iter().any(|h| h == clean_base) {
                params.push(InspectedParam {
                    name: pn.clone(),
                    cm_type: format!("borrow {}", clean_base),
                    c_type: ct.clone(),
                });
                i += 1;
                continue;
            }
        }
        let (cm_type, _) = ctype_to_cm_and_sign(ct, scalar_aliases);
        params.push(InspectedParam {
            name: pn.clone(),
            cm_type,
            c_type: ct.clone(),
        });
        i += 1;
    }

    let ret = if ret_c == "void" {
        "Unit".to_string()
    } else if ret_c == "const char*" {
        "Option[Str]".to_string()
    } else if let Some(base_ptr) = strip_c_ptr_suffix(&ret_c) {
        let clean_base = strip_c_handle_qualifiers(base_ptr);
        if handle_names.iter().any(|h| h == clean_base) {
            format!("Option[{}]", clean_base)
        } else {
            infer_cm_scalar_or_opaque(&ret_c)
        }
    } else {
        ctype_to_cm_and_sign(&ret_c, scalar_aliases).0
    };

    let mut pii_sinks = Vec::new();
    for p in &params {
        let low = p.name.to_ascii_lowercase();
        if PII_HINTS.iter().any(|h| low.contains(h)) {
            pii_sinks.push(p.name.clone());
        }
    }

    Some(InspectedFn {
        name: fn_name.clone(),
        symbol: fn_name,
        ret,
        params,
        pii_sinks,
    })
}

fn infer_cm_scalar_or_opaque(ct: &str) -> String {
    ctype_to_cm_and_sign(ct, &BTreeMap::new()).0
}

// =================================================================================================
// Code Generation (`caiman bind generate`)
// =================================================================================================

fn write_generated(contract: &Contract, out_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("cannot create `{}`: {}", out_dir.display(), e))?;
    let files = generate_files(contract)?;
    for (name, content) in files {
        let path = out_dir.join(&name);
        std::fs::write(&path, content)
            .map_err(|e| format!("cannot write `{}`: {}", path.display(), e))?;
    }
    Ok(())
}

fn generate_files(contract: &Contract) -> Result<Vec<(String, String)>, String> {
    let shim_h = gen_shim_h(contract)?;
    let shim_c = gen_shim_c(contract)?;
    let worker_c = gen_worker_c(contract)?;
    let cm = gen_cm(contract)?;
    Ok(vec![
        (format!("{}_shim.h", contract.stem), shim_h),
        (format!("{}_shim.c", contract.stem), shim_c),
        (format!("{}_worker.c", contract.stem), worker_c),
        (format!("{}.cm", contract.stem), cm),
    ])
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParamKind {
    Scalar(String), // C11 type
    BorrowStr { pass_len: bool },
    BorrowBytes { is_void: bool },
    VarBytes { is_void: bool },
    UniqueBytes { is_void: bool },
    BorrowHandle { ctype: String },
    ReprC { name: String },
}

fn classify_param(contract: &Contract, p: &ParamSpec) -> Result<ParamKind, String> {
    let cm = p.cm_type.trim();
    if cm == "borrow Str" {
        let pass_len = p.c_type.contains("size_t") || p.c_type.is_empty();
        return Ok(ParamKind::BorrowStr { pass_len });
    }
    if cm == "borrow Bytes" {
        return Ok(ParamKind::BorrowBytes {
            is_void: p.c_type.contains("void*"),
        });
    }
    if cm == "var Bytes" {
        return Ok(ParamKind::VarBytes {
            is_void: p.c_type.contains("void*"),
        });
    }
    if cm == "unique Bytes" {
        return Ok(ParamKind::UniqueBytes {
            is_void: p.c_type.contains("void*"),
        });
    }
    if let Some(h) = cm.strip_prefix("borrow ").map(str::trim) {
        if let Some(ts) = contract.find_type(h) {
            if ts.kind == TypeKind::Handle {
                let ctype = if p.c_type.is_empty() {
                    format!("{}*", ts.ctype)
                } else {
                    p.c_type.clone()
                };
                return Ok(ParamKind::BorrowHandle { ctype });
            }
        }
        return Err(format!("param `{}`: unknown handle `{}`", p.name, h));
    }
    if let Some(ct) = cm_scalar_to_c(cm) {
        return Ok(ParamKind::Scalar(ct.to_string()));
    }
    if let Some(ts) = contract.find_type(cm) {
        if ts.kind == TypeKind::ReprC {
            return Ok(ParamKind::ReprC {
                name: ts.name.clone(),
            });
        }
    }
    Err(format!("param `{}`: unsupported cm_type `{}`", p.name, cm))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RetKind {
    Unit,
    Scalar(String), // C11 type
    Str,
    OptStr,
    Handle(String),
    OptHandle(String),
    ReprC(String),
}

fn classify_ret(contract: &Contract, ret: &str) -> Result<RetKind, String> {
    let r = ret.trim();
    if r == "Unit" {
        return Ok(RetKind::Unit);
    }
    if r == "Str" {
        return Ok(RetKind::Str);
    }
    if r == "Option[Str]" {
        return Ok(RetKind::OptStr);
    }
    if let Some(ct) = cm_scalar_to_c(r) {
        return Ok(RetKind::Scalar(ct.to_string()));
    }
    if let Some(inner) = r.strip_prefix("Option[").and_then(|s| s.strip_suffix(']')) {
        if contract.is_handle(inner.trim()) {
            return Ok(RetKind::OptHandle(inner.trim().to_string()));
        }
    }
    if contract.is_handle(r) {
        return Ok(RetKind::Handle(r.to_string()));
    }
    if let Some(ts) = contract.find_type(r) {
        if ts.kind == TypeKind::ReprC {
            return Ok(RetKind::ReprC(ts.name.clone()));
        }
    }
    Err(format!("unsupported return type `{}`", ret))
}

fn cm_scalar_to_c(cm: &str) -> Option<&'static str> {
    match cm.trim() {
        "Int" | "Int64" => Some("int64_t"),
        "Int32" => Some("int32_t"),
        "Int16" => Some("int16_t"),
        "Int8" => Some("int8_t"),
        "UInt64" => Some("uint64_t"),
        "UInt32" => Some("uint32_t"),
        "UInt16" => Some("uint16_t"),
        "UInt8" => Some("uint8_t"),
        "Float" => Some("double"),
        "Bool" => Some("bool"),
        _ => None,
    }
}

fn shim_fn_sym(contract: &Contract, f: &FnSpec) -> String {
    format!("cm_shim_{}_{}", contract.stem, f.name)
}

fn shim_closer_sym(contract: &Contract, t: &TypeSpec) -> String {
    format!("cm_shim_{}_{}_close", contract.stem, to_snake_case(&t.name))
}

fn is_closer_fn(contract: &Contract, f: &FnSpec) -> bool {
    contract
        .types
        .iter()
        .any(|t| t.kind == TypeKind::Handle && (t.closes == f.symbol || t.closes == f.name))
}

fn fn_has_unique_bytes(contract: &Contract, f: &FnSpec) -> bool {
    f.params
        .iter()
        .any(|p| matches!(classify_param(contract, p), Ok(ParamKind::UniqueBytes { .. })))
}

fn fn_result_struct_name(f: &FnSpec) -> String {
    f.result_struct
        .clone()
        .unwrap_or_else(|| format!("{}Out", to_pascal_case(&f.name)))
}

fn fn_env_struct_name(f: &FnSpec) -> String {
    format!("_{}Env", to_pascal_case(&f.name))
}

fn shim_c_proto(contract: &Contract, f: &FnSpec) -> Result<String, String> {
    let sym = shim_fn_sym(contract, f);
    let mut c_params = Vec::new();
    for p in &f.params {
        match classify_param(contract, p)? {
            ParamKind::Scalar(ct) => c_params.push(format!("{} {}", ct, p.name)),
            ParamKind::BorrowStr { .. } => c_params.push(format!("const char* {}, size_t {}_n", p.name, p.name)),
            ParamKind::BorrowBytes { .. } => {
                c_params.push(format!("const uint8_t* {}, size_t {}_n", p.name, p.name))
            }
            ParamKind::VarBytes { .. } | ParamKind::UniqueBytes { .. } => {
                c_params.push(format!("uint8_t* {}, size_t {}_n", p.name, p.name))
            }
            ParamKind::BorrowHandle { .. } => c_params.push(format!("void* {}", p.name)),
            ParamKind::ReprC { name } => c_params.push(format!("cm_repr_{} {}", name, p.name)),
        }
    }
    if f.isolation == Isolation::Worker && !f.blocking {
        c_params.push("uint8_t* env_p, size_t env_n".to_string());
    } else if f.isolation == Isolation::Worker && f.blocking && !fn_has_unique_bytes(contract, f) {
        c_params.push("uint8_t* env_p, size_t env_n".to_string());
    }
    let params_str = if c_params.is_empty() {
        "void".to_string()
    } else {
        c_params.join(", ")
    };

    let ret_c = if f.blocking {
        if f.isolation == Isolation::Worker {
            "int32_t".to_string()
        } else if fn_has_unique_bytes(contract, f) {
            cm_scalar_to_c(&f.status_type)
                .ok_or_else(|| format!("fn `{}`: unsupported status_type `{}`", f.name, f.status_type))?
                .to_string()
        } else {
            match classify_ret(contract, &f.ret)? {
                RetKind::Unit => "void".to_string(),
                RetKind::Scalar(ct) => ct,
                other => {
                    return Err(format!(
                        "fn `{}`: blocking function cannot return `{:?}`",
                        f.name, other
                    ))
                }
            }
        }
    } else if f.isolation == Isolation::Worker {
        "void".to_string()
    } else {
        match classify_ret(contract, &f.ret)? {
            RetKind::Unit => "void".to_string(),
            RetKind::Scalar(ct) => ct,
            RetKind::Str | RetKind::OptStr => "const char*".to_string(),
            RetKind::Handle(_) | RetKind::OptHandle(_) => "void*".to_string(),
            RetKind::ReprC(n) => format!("cm_repr_{}", n),
        }
    };

    Ok(format!("{} {}({})", ret_c, sym, params_str))
}

fn emit_repr_typedefs(contract: &Contract, out: &mut String) -> Result<(), String> {
    for t in &contract.types {
        if t.kind == TypeKind::ReprC {
            out.push_str("typedef struct {\n");
            if t.fields.is_empty() {
                out.push_str("    int dummy_;\n");
            } else {
                for f in &t.fields {
                    let ct = cm_scalar_to_c(&f.cm_type).unwrap_or(&f.ctype);
                    out.push_str(&format!("    {} f_{};\n", ct, f.name));
                }
            }
            out.push_str(&format!("}} cm_repr_{};\n", t.name));
        }
    }
    Ok(())
}

fn gen_shim_h(contract: &Contract) -> Result<String, String> {
    let guard = format!("CM_{}_SHIM_H", contract.stem.to_ascii_uppercase());
    let mut o = String::new();
    o.push_str(&format!("/* Generated by `caiman bind generate` for `{}` */\n", contract.stem));
    o.push_str(&format!("#ifndef {}\n#define {}\n\n", guard, guard));
    o.push_str("#ifndef _POSIX_C_SOURCE\n#define _POSIX_C_SOURCE 200809L\n#endif\n");
    o.push_str("#ifdef __APPLE__\n#ifndef _DARWIN_C_SOURCE\n#define _DARWIN_C_SOURCE\n#endif\n#endif\n");
    o.push_str("#include <stdint.h>\n#include <stddef.h>\n#include <stdbool.h>\n");
    o.push_str(&format!("#include \"{}\"\n\n", contract.header));
    emit_repr_typedefs(contract, &mut o)?;
    for t in &contract.types {
        if t.kind == TypeKind::Handle {
            o.push_str(&format!("void {}(void* p);\n", shim_closer_sym(contract, t)));
        }
    }
    for f in &contract.fns {
        if is_closer_fn(contract, f) {
            continue;
        }
        o.push_str(&format!("{};\n", shim_c_proto(contract, f)?));
    }
    o.push_str(&format!("\n#endif /* {} */\n", guard));
    Ok(o)
}

fn emit_static_asserts(contract: &Contract, o: &mut String) {
    o.push_str("/* ABI layout verification against target C header */\n");
    for t in &contract.types {
        if t.kind == TypeKind::Enum {
            o.push_str(&format!(
                "_Static_assert(sizeof({}) > 0, \"ABI enum `{}` has non-zero size\");\n",
                t.ctype, t.name
            ));
            continue;
        }
        if t.ctype.is_empty() {
            continue;
        }
        let has_layout = t.size.is_some()
            || t.align.is_some()
            || t.fields.iter().any(|f| f.offset.is_some() || f.signed.is_some());
        if !has_layout && t.kind == TypeKind::Handle {
            continue;
        }
        o.push_str(&format!(
            "_Static_assert(sizeof({}) > 0, \"ABI type `{}` must be complete\");\n",
            t.ctype, t.name
        ));
        if let Some(sz) = t.size {
            o.push_str(&format!(
                "_Static_assert(sizeof({}) == {}, \"ABI size mismatch for `{}`\");\n",
                t.ctype, sz, t.name
            ));
        }
        if let Some(al) = t.align {
            o.push_str(&format!(
                "_Static_assert(_Alignof({}) == {}, \"ABI alignment mismatch for `{}`\");\n",
                t.ctype, al, t.name
            ));
        }
        for f in &t.fields {
            if let Some(off) = f.offset {
                o.push_str(&format!(
                    "_Static_assert(offsetof({}, {}) == {}, \"ABI offset mismatch for `{}.{}`\");\n",
                    t.ctype, f.name, off, t.name, f.name
                ));
            }
            if let Some(signed) = f.signed {
                if signed {
                    o.push_str(&format!(
                        "_Static_assert((({})-1) < 0, \"ABI signedness mismatch for `{}.{}` (expected signed)\");\n",
                        f.ctype, t.name, f.name
                    ));
                } else {
                    o.push_str(&format!(
                        "_Static_assert((({})-1) > 0, \"ABI signedness mismatch for `{}.{}` (expected unsigned)\");\n",
                        f.ctype, t.name, f.name
                    ));
                }
            }
        }
    }
    o.push('\n');
}

fn emit_be_helpers(o: &mut String) {
    o.push_str(
        r#"static inline void cm_wr_be32(uint8_t* p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xFFu);
    p[1] = (uint8_t)((v >> 16) & 0xFFu);
    p[2] = (uint8_t)((v >> 8) & 0xFFu);
    p[3] = (uint8_t)(v & 0xFFu);
}

static inline uint32_t cm_rd_be32(const uint8_t* p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) | ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static inline void cm_wr_be64(uint8_t* p, uint64_t v) {
    cm_wr_be32(p, (uint32_t)(v >> 32));
    cm_wr_be32(p + 4, (uint32_t)(v & 0xFFFFFFFFu));
}

static inline uint64_t cm_rd_be64(const uint8_t* p) {
    return ((uint64_t)cm_rd_be32(p) << 32) | (uint64_t)cm_rd_be32(p + 4);
}

#if defined(__GNUC__) || defined(__clang__)
#define CM_BIND_UNUSED __attribute__((unused))
#else
#define CM_BIND_UNUSED
#endif

static inline CM_BIND_UNUSED uint64_t cm_f64_to_u64(double d) {
    uint64_t u = 0;
    memcpy(&u, &d, sizeof u);
    return u;
}

static inline CM_BIND_UNUSED double cm_u64_to_f64(uint64_t u) {
    double d = 0.0;
    memcpy(&d, &u, sizeof d);
    return d;
}

"#,
    );
}

fn emit_worker_dispatch_fn(contract: &Contract, o: &mut String, isolated_fns: &[&FnSpec]) -> Result<(), String> {
    o.push_str(
        r#"static int cm_fd_write_all(int fd, const uint8_t* buf, size_t n) {
    size_t off = 0;
    while (off < n) {
        ssize_t w = write(fd, buf + off, n - off);
        if (w < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        off += (size_t)w;
    }
    return 0;
}

static int cm_fd_read_all(int fd, uint8_t* buf, size_t n) {
    size_t off = 0;
    while (off < n) {
        ssize_t r = read(fd, buf + off, n - off);
        if (r < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (r == 0) return -1;
        off += (size_t)r;
    }
    return 0;
}

static void cm_worker_init(void) {
    /* Hook for hoisted dlopen/dlsym resolution prior to fork() */
}

static int cm_worker_handle_fd(int in_fd, int out_fd) {
    uint8_t hdr[12];
    if (cm_fd_read_all(in_fd, hdr, sizeof hdr) != 0) return 1;
    uint32_t op_id = cm_rd_be32(hdr);
    uint64_t req_len = cm_rd_be64(hdr + 4);
    if (req_len > (uint64_t)(256u * 1024u * 1024u)) return 1;
    uint8_t* req = NULL;
    if (req_len > 0) {
        req = (uint8_t*)malloc((size_t)req_len);
        if (!req) return 1;
        if (cm_fd_read_all(in_fd, req, (size_t)req_len) != 0) {
            free(req);
            return 1;
        }
    }

    size_t r_off = 0;
    int32_t c_status = 0;
    size_t resp_cap = 64;
    size_t resp_len = 0;
    uint8_t* resp = (uint8_t*)malloc(resp_cap);
    if (!resp) {
        free(req);
        return 1;
    }

    switch (op_id) {
"#,
    );

    for (op_id, f) in isolated_fns.iter().enumerate() {
        o.push_str(&format!("    case {}u: {{\n", op_id));
        let mut call_args = Vec::new();
        let mut mut_bufs: Vec<(String, String)> = Vec::new();
        let mut str_frees: Vec<String> = Vec::new();

        for (pi, p) in f.params.iter().enumerate() {
            match classify_param(contract, p)? {
                ParamKind::Scalar(ct) => {
                    o.push_str(&format!(
                        "        if (r_off + 8 > req_len) {{ free(req); free(resp); return 1; }}\n\
                         \x20       uint64_t raw_{pi} = cm_rd_be64(req + r_off); r_off += 8;\n"
                    ));
                    if ct == "double" {
                        o.push_str(&format!("        double arg_{pi} = cm_u64_to_f64(raw_{pi});\n"));
                    } else if ct == "bool" {
                        o.push_str(&format!("        bool arg_{pi} = (raw_{pi} != 0);\n"));
                    } else {
                        o.push_str(&format!("        {ct} arg_{pi} = ({ct})raw_{pi};\n"));
                    }
                    call_args.push(format!("arg_{pi}"));
                }
                ParamKind::BorrowStr { pass_len } => {
                    o.push_str(&format!(
                        "        if (r_off + 8 > req_len) {{ free(req); free(resp); return 1; }}\n\
                         \x20       uint64_t n_{pi} = cm_rd_be64(req + r_off); r_off += 8;\n\
                         \x20       if (n_{pi} > req_len - r_off || n_{pi} == SIZE_MAX) {{ free(req); free(resp); return 1; }}\n\
                         \x20       char* arg_{pi} = (char*)malloc((size_t)n_{pi} + 1);\n\
                         \x20       if (!arg_{pi}) {{ free(req); free(resp); return 1; }}\n\
                         \x20       if (n_{pi} > 0) memcpy(arg_{pi}, req + r_off, (size_t)n_{pi});\n\
                         \x20       arg_{pi}[n_{pi}] = '\\0'; r_off += (size_t)n_{pi};\n"
                    ));
                    str_frees.push(format!("arg_{pi}"));
                    if pass_len {
                        call_args.push(format!("(const char*)arg_{pi}, (size_t)n_{pi}"));
                    } else {
                        call_args.push(format!("(const char*)arg_{pi}"));
                    }
                }
                ParamKind::BorrowBytes { is_void } => {
                    o.push_str(&format!(
                        "        if (r_off + 8 > req_len) {{ free(req); free(resp); return 1; }}\n\
                         \x20       uint64_t n_{pi} = cm_rd_be64(req + r_off); r_off += 8;\n\
                         \x20       if (n_{pi} > req_len - r_off) {{ free(req); free(resp); return 1; }}\n\
                         \x20       const uint8_t* arg_{pi} = (n_{pi} > 0) ? (req + r_off) : (const uint8_t*)\"\";\n\
                         \x20       r_off += (size_t)n_{pi};\n"
                    ));
                    let cast = if is_void { "(const void*)" } else { "" };
                    call_args.push(format!("{cast}arg_{pi}, (size_t)n_{pi}"));
                }
                ParamKind::VarBytes { is_void } | ParamKind::UniqueBytes { is_void } => {
                    o.push_str(&format!(
                        "        if (r_off + 8 > req_len) {{ free(req); free(resp); return 1; }}\n\
                         \x20       uint64_t n_{pi} = cm_rd_be64(req + r_off); r_off += 8;\n\
                         \x20       if (n_{pi} > req_len - r_off) {{ free(req); free(resp); return 1; }}\n\
                         \x20       uint8_t empty_{pi} = 0;\n\
                         \x20       uint8_t* arg_{pi} = (n_{pi} > 0) ? (uint8_t*)malloc((size_t)n_{pi}) : &empty_{pi};\n\
                         \x20       if (!arg_{pi}) {{ free(req); free(resp); return 1; }}\n\
                         \x20       if (n_{pi} > 0) memcpy(arg_{pi}, req + r_off, (size_t)n_{pi});\n\
                         \x20       r_off += (size_t)n_{pi};\n"
                    ));
                    let cast = if is_void { "(void*)" } else { "" };
                    call_args.push(format!("{cast}arg_{pi}, (size_t)n_{pi}"));
                    mut_bufs.push((format!("arg_{pi}"), format!("n_{pi}")));
                }
                ParamKind::BorrowHandle { .. } | ParamKind::ReprC { .. } => {
                    return Err(format!(
                        "fn `{}`: `isolation = \"worker\"` does not support handle or struct parameters directly",
                        f.name
                    ));
                }
            }
        }

        let call_expr = format!("{}({})", f.symbol, call_args.join(", "));
        if f.blocking && fn_has_unique_bytes(contract, f) {
            o.push_str(&format!("        c_status = (int32_t)({});\n", call_expr));
        } else {
            match classify_ret(contract, &f.ret)? {
                RetKind::Unit => {
                    o.push_str(&format!("        {};\n", call_expr));
                }
                RetKind::Scalar(ct) => {
                    o.push_str(&format!("        {ct} ret_v = {call_expr};\n"));
                    o.push_str("        if (resp_len + 8 > resp_cap) { resp_cap = resp_len + 64; resp = (uint8_t*)realloc(resp, resp_cap); }\n");
                    if ct == "double" {
                        o.push_str("        cm_wr_be64(resp + resp_len, cm_f64_to_u64(ret_v)); resp_len += 8;\n");
                    } else if ct == "bool" {
                        o.push_str("        cm_wr_be64(resp + resp_len, ret_v ? 1ull : 0ull); resp_len += 8;\n");
                    } else {
                        o.push_str("        cm_wr_be64(resp + resp_len, (uint64_t)(int64_t)ret_v); resp_len += 8;\n");
                    }
                    if f.status_map != StatusMap::None {
                        o.push_str("        c_status = (int32_t)ret_v;\n");
                    }
                }
                RetKind::Str | RetKind::OptStr => {
                    o.push_str(&format!("        const char* ret_s = {call_expr};\n"));
                    o.push_str(
                        "        uint32_t present = ret_s ? 1u : 0u;\n\
                         \x20       uint32_t slen = ret_s ? (uint32_t)strlen(ret_s) : 0u;\n\
                         \x20       if (resp_len + 8 + slen > resp_cap) { resp_cap = resp_len + 8 + slen + 64; resp = (uint8_t*)realloc(resp, resp_cap); }\n\
                         \x20       cm_wr_be32(resp + resp_len, present);\n\
                         \x20       cm_wr_be32(resp + resp_len + 4, slen);\n\
                         \x20       resp_len += 8;\n\
                         \x20       if (slen > 0) { memcpy(resp + resp_len, ret_s, slen); resp_len += slen; }\n",
                    );
                }
                other => {
                    return Err(format!(
                        "fn `{}`: `isolation = \"worker\"` cannot return `{:?}`",
                        f.name, other
                    ));
                }
            }
        }

        for (ap, np) in &mut_bufs {
            o.push_str(&format!(
                "        if (resp_len + 8 + (size_t){np} > resp_cap) {{ resp_cap = resp_len + 8 + (size_t){np} + 64; resp = (uint8_t*)realloc(resp, resp_cap); }}\n\
                 \x20       cm_wr_be64(resp + resp_len, {np}); resp_len += 8;\n\
                 \x20       if ({np} > 0) {{ memcpy(resp + resp_len, {ap}, (size_t){np}); resp_len += (size_t){np}; free({ap}); }}\n"
            ));
        }
        for sf in &str_frees {
            o.push_str(&format!("        free({sf});\n"));
        }
        o.push_str("        break;\n    }\n");
    }

    o.push_str(
        r#"    default:
        free(req);
        free(resp);
        return 1;
    }

    free(req);
    uint8_t rhdr[16];
    cm_wr_be32(rhdr, 0x434D4F4Bu);
    cm_wr_be32(rhdr + 4, (uint32_t)c_status);
    cm_wr_be64(rhdr + 8, (uint64_t)resp_len);
    int wr_rc = cm_fd_write_all(out_fd, rhdr, sizeof rhdr);
    if (wr_rc == 0 && resp_len > 0) {
        wr_rc = cm_fd_write_all(out_fd, resp, resp_len);
    }
    free(resp);
    return wr_rc == 0 ? 0 : 1;
}
"#,
    );
    Ok(())
}

fn emit_worker_supervisor(contract: &Contract, o: &mut String) {
    let env_name = format!("CM_{}_WORKER", contract.stem.to_ascii_uppercase());
    o.push_str(&format!(
        r#"static void cm_ignore_sigpipe(void) {{
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = SIG_IGN;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGPIPE, &sa, NULL);
}}

static int cm_set_cloexec(int fd) {{
    int fl = fcntl(fd, F_GETFD);
    if (fl < 0) return -1;
    return fcntl(fd, F_SETFD, fl | FD_CLOEXEC);
}}

static uint64_t cm_now_ms(void) {{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ull + (uint64_t)ts.tv_nsec / 1000000ull;
}}

/* Returns: 0 = Ok, 2 = ForeignCrashed, 3 = ForeignTimeout */
static int32_t cm_run_isolated(
    uint32_t op_id,
    const uint8_t* req,
    size_t req_len,
    uint64_t timeout_ms,
    int32_t* out_c_status,
    uint8_t** out_payload,
    size_t* out_payload_len
) {{
    *out_c_status = 0;
    *out_payload = NULL;
    *out_payload_len = 0;
    cm_ignore_sigpipe();
    cm_worker_init();

    int req_pipe[2] = {{-1, -1}};
    int resp_pipe[2] = {{-1, -1}};
    if (pipe(req_pipe) != 0) return 2;
    if (pipe(resp_pipe) != 0) {{
        close(req_pipe[0]);
        close(req_pipe[1]);
        return 2;
    }}
    (void)cm_set_cloexec(req_pipe[0]);
    (void)cm_set_cloexec(req_pipe[1]);
    (void)cm_set_cloexec(resp_pipe[0]);
    (void)cm_set_cloexec(resp_pipe[1]);

    pid_t pid = -1;
    const char* wpath = getenv("{env_name}");
    if (!wpath || wpath[0] == '\0') wpath = getenv("CM_BIND_WORKER");
    if (wpath && wpath[0] != '\0') {{
        posix_spawn_file_actions_t fa;
        if (posix_spawn_file_actions_init(&fa) != 0) {{
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return 2;
        }}
        posix_spawn_file_actions_adddup2(&fa, req_pipe[0], STDIN_FILENO);
        posix_spawn_file_actions_adddup2(&fa, resp_pipe[1], STDOUT_FILENO);
        posix_spawn_file_actions_addclose(&fa, req_pipe[0]);
        posix_spawn_file_actions_addclose(&fa, req_pipe[1]);
        posix_spawn_file_actions_addclose(&fa, resp_pipe[0]);
        posix_spawn_file_actions_addclose(&fa, resp_pipe[1]);
        posix_spawnattr_t attr;
        if (posix_spawnattr_init(&attr) != 0) {{
            posix_spawn_file_actions_destroy(&fa);
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return 2;
        }}
        sigset_t empty_mask;
        sigemptyset(&empty_mask);
        posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETSIGMASK);
        posix_spawnattr_setsigmask(&attr, &empty_mask);
        char* argv_w[2] = {{ (char*)wpath, NULL }};
        extern char** environ;
        int sp_rc = posix_spawn(&pid, wpath, &fa, &attr, argv_w, environ);
        posix_spawnattr_destroy(&attr);
        posix_spawn_file_actions_destroy(&fa);
        if (sp_rc != 0) {{
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return 2;
        }}
    }} else {{
        pid = fork();
        if (pid < 0) {{
            close(req_pipe[0]); close(req_pipe[1]);
            close(resp_pipe[0]); close(resp_pipe[1]);
            return 2;
        }}
        if (pid == 0) {{
            sigset_t empty_mask;
            sigemptyset(&empty_mask);
            sigprocmask(SIG_SETMASK, &empty_mask, NULL);
            signal(SIGSEGV, SIG_DFL);
            signal(SIGABRT, SIG_DFL);
            signal(SIGBUS, SIG_DFL);
            signal(SIGFPE, SIG_DFL);
            close(req_pipe[1]);
            close(resp_pipe[0]);
            int rc = cm_worker_handle_fd(req_pipe[0], resp_pipe[1]);
            close(req_pipe[0]);
            close(resp_pipe[1]);
            _exit(rc);
        }}
    }}

    close(req_pipe[0]);
    close(resp_pipe[1]);

    uint8_t hdr[12];
    cm_wr_be32(hdr, op_id);
    cm_wr_be64(hdr + 4, (uint64_t)req_len);
    if (cm_fd_write_all(req_pipe[1], hdr, sizeof hdr) == 0 && req_len > 0) {{
        (void)cm_fd_write_all(req_pipe[1], req, req_len);
    }}
    close(req_pipe[1]);

    uint64_t deadline = cm_now_ms() + (timeout_ms > 0 ? timeout_ms : 1ull);
    size_t cap = 256;
    size_t len = 0;
    uint8_t* buf = (uint8_t*)malloc(cap);
    int timed_out = 0;
    for (;;) {{
        uint64_t now = cm_now_ms();
        if (now >= deadline) {{
            timed_out = 1;
            break;
        }}
        int rem = (int)(deadline - now);
        if (rem < 1) rem = 1;
        struct pollfd pfd;
        pfd.fd = resp_pipe[0];
        pfd.events = POLLIN;
        pfd.revents = 0;
        int prc = poll(&pfd, 1, rem);
        if (prc < 0) {{
            if (errno == EINTR) continue;
            break;
        }}
        if (prc == 0) {{
            timed_out = 1;
            break;
        }}
        if (len + 4096 > cap) {{
            cap *= 2;
            uint8_t* nb = (uint8_t*)realloc(buf, cap);
            if (!nb) {{ free(buf); buf = NULL; break; }}
            buf = nb;
        }}
        ssize_t r = read(resp_pipe[0], buf + len, cap - len);
        if (r < 0) {{
            if (errno == EINTR) continue;
            break;
        }}
        if (r == 0) break;
        len += (size_t)r;
    }}
    close(resp_pipe[0]);

    int wst = 0;
    if (timed_out) {{
        kill(pid, SIGKILL);
        while (waitpid(pid, &wst, 0) < 0 && errno == EINTR) {{}}
        free(buf);
        return 3;
    }}
    while (waitpid(pid, &wst, 0) < 0 && errno == EINTR) {{}}
    if (!buf || !WIFEXITED(wst) || WEXITSTATUS(wst) != 0 || len < 16) {{
        free(buf);
        return 2;
    }}
    uint32_t magic = cm_rd_be32(buf);
    if (magic != 0x434D4F4Bu) {{
        free(buf);
        return 2;
    }}
    int32_t c_status = (int32_t)cm_rd_be32(buf + 4);
    uint64_t plen = cm_rd_be64(buf + 8);
    if (16u + plen > len) {{
        free(buf);
        return 2;
    }}
    *out_c_status = c_status;
    if (plen > 0) {{
        uint8_t* pay = (uint8_t*)malloc((size_t)plen);
        if (!pay) {{ free(buf); return 2; }}
        memcpy(pay, buf + 16, (size_t)plen);
        *out_payload = pay;
        *out_payload_len = (size_t)plen;
    }}
    free(buf);
    return 0;
}}

"#
    ));
}

fn gen_shim_c(contract: &Contract) -> Result<String, String> {
    let mut o = String::new();
    let has_iso = contract.has_worker_isolation();
    o.push_str("#ifndef _POSIX_C_SOURCE\n#define _POSIX_C_SOURCE 200809L\n#endif\n");
    o.push_str("#ifdef __APPLE__\n#ifndef _DARWIN_C_SOURCE\n#define _DARWIN_C_SOURCE\n#endif\n#endif\n");
    o.push_str("#include <stdint.h>\n#include <stddef.h>\n#include <stdbool.h>\n");
    o.push_str(&format!("#include \"{}\"\n", contract.header));
    o.push_str("#include <stdlib.h>\n#include <string.h>\n");
    if has_iso {
        o.push_str("#include <errno.h>\n#include <fcntl.h>\n#include <poll.h>\n#include <signal.h>\n#include <spawn.h>\n#include <sys/types.h>\n#include <sys/wait.h>\n#include <time.h>\n#include <unistd.h>\n\n");
    } else {
        o.push('\n');
    }
    emit_repr_typedefs(contract, &mut o)?;
    o.push('\n');

    emit_static_asserts(contract, &mut o);

    // Closer wrappers for F2 handles
    for t in &contract.types {
        if t.kind == TypeKind::Handle {
            o.push_str(&format!(
                "void {}(void* p) {{\n    if (p) {}((({})p));\n}}\n\n",
                shim_closer_sym(contract, t),
                t.closes,
                if t.ctype.is_empty() { "void*".to_string() } else { format!("{}*", t.ctype) }
            ));
        }
    }

    let isolated_fns: Vec<&FnSpec> = contract
        .fns
        .iter()
        .filter(|f| !is_closer_fn(contract, f) && f.isolation == Isolation::Worker)
        .collect();

    if !isolated_fns.is_empty() {
        emit_be_helpers(&mut o);
        emit_worker_dispatch_fn(contract, &mut o, &isolated_fns)?;
        emit_worker_supervisor(contract, &mut o);
    }

    let mut iso_idx = 0usize;
    for f in &contract.fns {
        if is_closer_fn(contract, f) {
            continue;
        }
        let proto = shim_c_proto(contract, f)?;
        o.push_str(&format!("{} {{\n", proto));

        if f.isolation == Isolation::Worker {
            let op_id = iso_idx;
            iso_idx += 1;
            o.push_str("    size_t req_cap = 64;\n    size_t req_len = 0;\n    uint8_t* req = (uint8_t*)malloc(req_cap);\n");
            o.push_str("    if (!req) {\n");
            if f.blocking {
                o.push_str("        return 1;\n");
            } else {
                o.push_str("        if (env_p && env_n >= 4) cm_wr_be32(env_p, 1u);\n        return;\n");
            }
            o.push_str("    }\n");

            for p in &f.params {
                match classify_param(contract, p)? {
                    ParamKind::Scalar(ct) => {
                        o.push_str("    if (req_len + 8 > req_cap) { req_cap = req_len + 64; req = (uint8_t*)realloc(req, req_cap); }\n");
                        if ct == "double" {
                            o.push_str(&format!("    cm_wr_be64(req + req_len, cm_f64_to_u64({})); req_len += 8;\n", p.name));
                        } else if ct == "bool" {
                            o.push_str(&format!("    cm_wr_be64(req + req_len, {} ? 1ull : 0ull); req_len += 8;\n", p.name));
                        } else {
                            o.push_str(&format!("    cm_wr_be64(req + req_len, (uint64_t)(int64_t){}); req_len += 8;\n", p.name));
                        }
                    }
                    ParamKind::BorrowStr { .. }
                    | ParamKind::BorrowBytes { .. }
                    | ParamKind::VarBytes { .. }
                    | ParamKind::UniqueBytes { .. } => {
                        let pn = &p.name;
                        o.push_str(&format!(
                            "    size_t use_{pn} = {pn} ? {pn}_n : 0u;\n\
                             \x20   if (req_len + 8 + use_{pn} > req_cap) {{ req_cap = req_len + 8 + use_{pn} + 64; req = (uint8_t*)realloc(req, req_cap); }}\n\
                             \x20   cm_wr_be64(req + req_len, (uint64_t)use_{pn}); req_len += 8;\n\
                             \x20   if (use_{pn} > 0) {{ memcpy(req + req_len, {pn}, use_{pn}); req_len += use_{pn}; }}\n"
                        ));
                    }
                    ParamKind::BorrowHandle { .. } | ParamKind::ReprC { .. } => {
                        return Err(format!("fn `{}`: unsupported param in worker isolation", f.name));
                    }
                }
            }

            o.push_str(&format!(
                "    int32_t c_status = 0;\n\
                 \x20   uint8_t* pay = NULL;\n\
                 \x20   size_t pay_len = 0;\n\
                 \x20   int32_t iso = cm_run_isolated({op_id}u, req, req_len, {timeout}ull, &c_status, &pay, &pay_len);\n\
                 \x20   free(req);\n",
                timeout = f.timeout_ms
            ));

            if f.blocking && fn_has_unique_bytes(contract, f) {
                o.push_str("    if (iso != 0) { free(pay); return iso; }\n");
                // Copy mutated unique Bytes back
                o.push_str("    size_t p_off = 0;\n");
                for p in &f.params {
                    if matches!(classify_param(contract, p)?, ParamKind::UniqueBytes { .. }) {
                        let pn = &p.name;
                        o.push_str(&format!(
                            "    if (p_off + 8 <= pay_len) {{\n\
                             \x20       uint64_t on = cm_rd_be64(pay + p_off); p_off += 8;\n\
                             \x20       size_t cp = (size_t)on < {pn}_n ? (size_t)on : {pn}_n;\n\
                             \x20       if ({pn} && cp > 0 && p_off + cp <= pay_len) memcpy({pn}, pay + p_off, cp);\n\
                             \x20       p_off += (size_t)on;\n\
                             \x20   }}\n"
                        ));
                    }
                }
                o.push_str("    free(pay);\n");
                if f.status_map == StatusMap::NonZeroErr {
                    o.push_str("    return c_status == 0 ? 0 : 1;\n");
                } else if f.status_map == StatusMap::NegErr {
                    o.push_str("    return c_status >= 0 ? 0 : 1;\n");
                } else {
                    o.push_str("    return c_status;\n");
                }
            } else {
                o.push_str(
                    "    if (env_p && env_n >= 4) cm_wr_be32(env_p, (uint32_t)iso);\n\
                     \x20   if (iso != 0) {\n\
                     \x20       free(pay);\n",
                );
                if f.blocking {
                    o.push_str("        return iso;\n");
                } else {
                    o.push_str("        return;\n");
                }
                o.push_str("    }\n    size_t p_off = 0;\n");
                match classify_ret(contract, &f.ret)? {
                    RetKind::Unit => {}
                    RetKind::Scalar(_) => {
                        o.push_str(
                            "    if (p_off + 8 <= pay_len && env_p && env_n >= 16) {\n\
                             \x20       memcpy(env_p + 8, pay + p_off, 8);\n\
                             \x20   }\n\
                             \x20   p_off += 8;\n",
                        );
                    }
                    RetKind::Str | RetKind::OptStr => {
                        o.push_str(
                            "    if (p_off + 8 <= pay_len) {\n\
                             \x20       uint32_t pres = cm_rd_be32(pay + p_off);\n\
                             \x20       uint32_t slen = cm_rd_be32(pay + p_off + 4);\n\
                             \x20       p_off += 8;\n\
                             \x20       if (env_p && env_n >= 8) {\n\
                             \x20           size_t max_copy = env_n - 8;\n\
                             \x20           uint32_t cp = slen < (uint32_t)max_copy ? slen : (uint32_t)max_copy;\n\
                             \x20           cm_wr_be32(env_p + 4, (pres ? 0x80000000u : 0u) | (cp & 0x7FFFFFFFu));\n\
                             \x20           if (cp > 0 && p_off + cp <= pay_len) memcpy(env_p + 8, pay + p_off, cp);\n\
                             \x20       }\n\
                             \x20       p_off += slen;\n\
                             \x20   }\n",
                        );
                    }
                    _ => {}
                }
                for p in &f.params {
                    if matches!(classify_param(contract, p)?, ParamKind::VarBytes { .. }) {
                        let pn = &p.name;
                        o.push_str(&format!(
                            "    if (p_off + 8 <= pay_len) {{\n\
                             \x20       uint64_t on = cm_rd_be64(pay + p_off); p_off += 8;\n\
                             \x20       size_t cp = (size_t)on < {pn}_n ? (size_t)on : {pn}_n;\n\
                             \x20       if ({pn} && cp > 0 && p_off + cp <= pay_len) memcpy({pn}, pay + p_off, cp);\n\
                             \x20       p_off += (size_t)on;\n\
                             \x20   }}\n"
                        ));
                    }
                }
                o.push_str("    free(pay);\n");
                if f.blocking {
                    o.push_str("    return 0;\n");
                }
            }
            o.push_str("}\n\n");
            continue;
        }

        // Direct (in-process) shim wrapper
        let mut call_args = Vec::new();
        let mut cleanup = Vec::new();
        for p in &f.params {
            let pn = &p.name;
            match classify_param(contract, p)? {
                ParamKind::Scalar(_) => call_args.push(pn.clone()),
                ParamKind::BorrowStr { pass_len } => {
                    if pass_len {
                        call_args.push(format!("({pn} ? {pn} : \"\"), {pn}_n"));
                    } else {
                        o.push_str(&format!(
                            "    if ({pn}_n == SIZE_MAX) abort();\n\
                             \x20   char* z_{pn} = (char*)malloc({pn}_n + 1);\n\
                             \x20   if (!z_{pn}) abort();\n\
                             \x20   if ({pn} && {pn}_n > 0) memcpy(z_{pn}, {pn}, {pn}_n);\n\
                             \x20   z_{pn}[{pn}_n] = '\\0';\n"
                        ));
                        call_args.push(format!("z_{pn}"));
                        cleanup.push(format!("free(z_{pn});"));
                    }
                }
                ParamKind::BorrowBytes { is_void } => {
                    let cast = if is_void { "(const void*)" } else { "(const uint8_t*)" };
                    call_args.push(format!("{cast}({pn}_n > 0 ? {pn} : NULL), {pn}_n"));
                }
                ParamKind::VarBytes { is_void } | ParamKind::UniqueBytes { is_void } => {
                    let cast = if is_void { "(void*)" } else { "(uint8_t*)" };
                    call_args.push(format!("{cast}({pn}_n > 0 ? {pn} : NULL), {pn}_n"));
                }
                ParamKind::BorrowHandle { ctype } => {
                    call_args.push(format!("({ctype}){pn}"));
                }
                ParamKind::ReprC { name } => {
                    let ts = contract.find_type(&name).ok_or_else(|| format!("unknown type `{}`", name))?;
                    let assigns = ts
                        .fields
                        .iter()
                        .map(|fld| format!(".{} = {pn}.f_{}", fld.name, fld.name))
                        .collect::<Vec<_>>()
                        .join(", ");
                    o.push_str(&format!("    {} c_{pn} = {{ {} }};\n", ts.ctype, assigns));
                    call_args.push(format!("c_{pn}"));
                }
            }
        }

        let call_expr = format!("{}({})", f.symbol, call_args.join(", "));
        if f.blocking && fn_has_unique_bytes(contract, f) {
            let ct = cm_scalar_to_c(&f.status_type).unwrap_or("int32_t");
            o.push_str(&format!("    {ct} r_ = ({ct})({call_expr});\n"));
            for c in &cleanup {
                o.push_str(&format!("    {}\n", c));
            }
            o.push_str("    return r_;\n");
        } else {
            match classify_ret(contract, &f.ret)? {
                RetKind::Unit => {
                    o.push_str(&format!("    {};\n", call_expr));
                    for c in &cleanup {
                        o.push_str(&format!("    {}\n", c));
                    }
                }
                RetKind::Scalar(ct) => {
                    o.push_str(&format!("    {ct} r_ = {call_expr};\n"));
                    for c in &cleanup {
                        o.push_str(&format!("    {}\n", c));
                    }
                    o.push_str("    return r_;\n");
                }
                RetKind::Str | RetKind::OptStr => {
                    o.push_str(&format!("    const char* r_ = {call_expr};\n"));
                    for c in &cleanup {
                        o.push_str(&format!("    {}\n", c));
                    }
                    o.push_str("    return r_;\n");
                }
                RetKind::Handle(_) | RetKind::OptHandle(_) => {
                    o.push_str(&format!("    void* r_ = (void*)({call_expr});\n"));
                    for c in &cleanup {
                        o.push_str(&format!("    {}\n", c));
                    }
                    o.push_str("    return r_;\n");
                }
                RetKind::ReprC(name) => {
                    let ts = contract.find_type(&name).ok_or_else(|| format!("unknown type `{}`", name))?;
                    o.push_str(&format!("    {} c_r_ = {call_expr};\n", ts.ctype));
                    let assigns = ts
                        .fields
                        .iter()
                        .map(|fld| format!(".f_{} = c_r_.{}", fld.name, fld.name))
                        .collect::<Vec<_>>()
                        .join(", ");
                    for c in &cleanup {
                        o.push_str(&format!("    {}\n", c));
                    }
                    o.push_str(&format!("    return (cm_repr_{}){{ {} }};\n", name, assigns));
                }
            }
        }
        o.push_str("}\n\n");
    }

    Ok(o)
}

fn gen_worker_c(contract: &Contract) -> Result<String, String> {
    let mut o = String::new();
    let isolated_fns: Vec<&FnSpec> = contract
        .fns
        .iter()
        .filter(|f| !is_closer_fn(contract, f) && f.isolation == Isolation::Worker)
        .collect();

    if isolated_fns.is_empty() {
        o.push_str(&format!(
            "/* Generated by `caiman bind generate` for `{}` (no isolated worker ops) */\n",
            contract.stem
        ));
        o.push_str(&format!("#include \"{}_shim.h\"\n\nint main(void) {{\n    return 0;\n}}\n", contract.stem));
        return Ok(o);
    }

    o.push_str("#ifndef _POSIX_C_SOURCE\n#define _POSIX_C_SOURCE 200809L\n#endif\n");
    o.push_str(&format!("#include \"{}_shim.h\"\n", contract.stem));
    o.push_str("#include <errno.h>\n#include <signal.h>\n#include <stdlib.h>\n#include <string.h>\n#include <unistd.h>\n\n");
    emit_be_helpers(&mut o);
    emit_worker_dispatch_fn(contract, &mut o, &isolated_fns)?;
    o.push_str(
        r#"int main(void) {
    sigset_t empty_mask;
    sigemptyset(&empty_mask);
    sigprocmask(SIG_SETMASK, &empty_mask, NULL);
    signal(SIGSEGV, SIG_DFL);
    signal(SIGABRT, SIG_DFL);
    signal(SIGBUS, SIG_DFL);
    signal(SIGFPE, SIG_DFL);
    cm_worker_init();
    return cm_worker_handle_fd(STDIN_FILENO, STDOUT_FILENO);
}
"#,
    );
    Ok(o)
}

// =================================================================================================
// Caiman `.cm` Wrapper Generation
// =================================================================================================

fn gen_cm(contract: &Contract) -> Result<String, String> {
    let mut o = String::new();
    o.push_str(&format!("// Generated by `caiman bind generate` for `{}`\n", contract.stem));
    if contract.needs_classified_import() {
        o.push_str("import std.classified;\n");
    }
    o.push('\n');

    // Error enum (note: never emit `pub enum` or `pub struct`)
    if contract.needs_error_enum() {
        o.push_str(&format!(
            "enum {} {{ Invalid, ForeignCrashed, ForeignTimeout, AuditRefused }}\n",
            contract.error_type
        ));
        o.push_str(&format!(
            "impl Error for {} {{ code: \"E_BIND\", retryable: false, personal: false }}\n\n",
            contract.error_type
        ));
    }

    // Types (handles, repr_c structs, enums)
    for t in &contract.types {
        match t.kind {
            TypeKind::Handle => {
                o.push_str(&format!(
                    "@foreign(lib: {}, reason: \"{}\", closes: {})\n",
                    contract.lib,
                    escape_cm_str(&t.reason),
                    shim_closer_sym(contract, t)
                ));
                o.push_str(&format!(
                    "resource type {} closes {} {{ }}\n\n",
                    t.name, contract.error_type
                ));
            }
            TypeKind::ReprC => {
                o.push_str("@repr(c)\n");
                o.push_str(&format!("struct {} {{", t.name));
                if t.fields.is_empty() {
                    o.push_str(" _dummy: Int32 ");
                } else {
                    o.push(' ');
                    let fs = t
                        .fields
                        .iter()
                        .map(|f| format!("{}: {}", f.name, f.cm_type))
                        .collect::<Vec<_>>()
                        .join(", ");
                    o.push_str(&fs);
                    o.push(' ');
                }
                o.push_str("}\n\n");
            }
            TypeKind::Enum => {
                if !t.variants.is_empty() {
                    let vs = t
                        .variants
                        .iter()
                        .map(|(v, _)| v.clone())
                        .collect::<Vec<_>>()
                        .join(", ");
                    o.push_str(&format!("enum {} {{ {} }}\n\n", t.name, vs));
                }
            }
        }
    }

    // F3 unique result structs
    for f in &contract.fns {
        if is_closer_fn(contract, f) {
            continue;
        }
        if f.blocking && fn_has_unique_bytes(contract, f) {
            let rname = fn_result_struct_name(f);
            o.push_str(&format!(
                "unique type {} {{ status: {}, buf: Bytes }}\n\n",
                rname, f.status_type
            ));
        } else if f.blocking && f.isolation == Isolation::Worker {
            let ename = fn_env_struct_name(f);
            o.push_str(&format!(
                "unique type {} {{ status: Int32, buf: Bytes }}\n\n",
                ename
            ));
        }
    }

    // Functions
    for f in &contract.fns {
        if is_closer_fn(contract, f) {
            continue;
        }
        emit_cm_fn(contract, f, &mut o)?;
    }

    Ok(o)
}

fn standin_zero_expr(contract: &Contract, cm_ty: &str) -> String {
    match cm_ty.trim() {
        "Unit" => "{}".to_string(),
        "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64" => {
            "0".to_string()
        }
        "Float" => "0.0".to_string(),
        "Bool" => "false".to_string(),
        "Str" => "\"\"".to_string(),
        s if s.starts_with("Option[") => "None".to_string(),
        s => {
            if let Some(ts) = contract.find_type(s) {
                if ts.kind == TypeKind::ReprC {
                    let fields = ts
                        .fields
                        .iter()
                        .map(|f| format!("{}: {}", f.name, standin_zero_expr(contract, &f.cm_type)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return format!("{} {{ {} }}", ts.name, fields);
                }
            }
            "0".to_string()
        }
    }
}

fn wrapper_ok_type(f: &FnSpec, has_ub: bool) -> String {
    if f.blocking && has_ub {
        fn_result_struct_name(f)
    } else {
        match f.status_map {
            StatusMap::NonZeroErr => "Unit".to_string(),
            StatusMap::NegErr => "Int".to_string(),
            StatusMap::None => f.ret.clone(),
        }
    }
}

fn emit_cm_fn(contract: &Contract, f: &FnSpec, o: &mut String) -> Result<(), String> {
    let shim_sym = shim_fn_sym(contract, f);
    let mut reason = f.reason.clone();
    if !f.classified_sinks.is_empty() {
        reason.push_str(&format!(
            " [classified-sink: {}]",
            f.classified_sinks.join(", ")
        ));
    }
    let has_ub = fn_has_unique_bytes(contract, f);
    let needs_wrapper = f.isolation == Isolation::Worker || f.status_map != StatusMap::None;
    let raw_name = if needs_wrapper {
        format!("{}_raw", f.name)
    } else {
        f.name.clone()
    };

    let mut raw_params: Vec<String> = f
        .params
        .iter()
        .map(|p| format!("{}: {}", p.name, p.cm_type))
        .collect();
    if f.isolation == Isolation::Worker && !f.blocking {
        raw_params.push("env: var Bytes".to_string());
    } else if f.isolation == Isolation::Worker && f.blocking && !has_ub {
        raw_params.push("env: unique Bytes".to_string());
    }

    let raw_ret = if f.blocking {
        if has_ub {
            format!("Result[IoError, {}]", fn_result_struct_name(f))
        } else if f.isolation == Isolation::Worker {
            format!("Result[IoError, {}]", fn_env_struct_name(f))
        } else {
            format!("Result[IoError, {}]", f.ret)
        }
    } else if f.isolation == Isolation::Worker {
        "Unit".to_string()
    } else {
        f.ret.clone()
    };

    let mut effects = vec![format!("Foreign[{}]", contract.lib)];
    if f.blocking {
        effects.push("Suspend".to_string());
    }
    let eff_str = effects.join(", ");

    let mut attr_parts = vec![
        format!("lib: {}", contract.lib),
        format!("reason: \"{}\"", escape_cm_str(&reason)),
        format!("symbol: \"{}\"", escape_cm_str(&shim_sym)),
    ];
    if f.blocking {
        attr_parts.push("blocking: true".to_string());
        attr_parts.push(format!("deadline: {}", f.deadline_ms.unwrap_or(1000)));
    }
    o.push_str(&format!("@foreign({})\n", attr_parts.join(", ")));

    let raw_vis = if needs_wrapper { "" } else { "pub " };
    let ret_ann = if raw_ret == "Unit" {
        String::new()
    } else {
        format!(": {}", raw_ret)
    };

    // Note: F2 handles cannot have stand-in bodies in interpreter; keep handle-returning/taking fns bodyless.
    let uses_handle = matches!(
        classify_ret(contract, &f.ret)?,
        RetKind::Handle(_) | RetKind::OptHandle(_)
    ) || f.params
        .iter()
        .any(|p| matches!(classify_param(contract, p), Ok(ParamKind::BorrowHandle { .. })));

    if contract.seed_standin && !uses_handle {
        o.push_str(&format!(
            "{}fn {}({}){} with {} {{\n",
            raw_vis,
            raw_name,
            raw_params.join(", "),
            ret_ann,
            eff_str
        ));
        for p in &f.params {
            match classify_param(contract, p)? {
                ParamKind::UniqueBytes { .. } => {}
                ParamKind::BorrowBytes { .. } | ParamKind::VarBytes { .. } => {
                    o.push_str(&format!("    discard bytes_len({});\n", p.name));
                }
                ParamKind::BorrowStr { .. } => {
                    o.push_str(&format!("    discard len({});\n", p.name));
                }
                _ => {
                    o.push_str(&format!("    let _ = {};\n", p.name));
                }
            }
        }
        if f.isolation == Isolation::Worker && !f.blocking {
            o.push_str("    bytes_put_be(env, 0, 4, 0);\n");
            if f.ret.trim() == "Str" {
                o.push_str("    bytes_put_be(env, 4, 4, 2147483648);\n");
            }
        }
        if f.blocking {
            if has_ub {
                let ub_name = f
                    .params
                    .iter()
                    .find(|p| matches!(classify_param(contract, p), Ok(ParamKind::UniqueBytes { .. })))
                    .map(|p| p.name.as_str())
                    .unwrap_or("buf");
                let rstruct = fn_result_struct_name(f);
                o.push_str(&format!(
                    "    Ok({} {{ status: 0, buf: {} }})\n",
                    rstruct, ub_name
                ));
            } else if f.isolation == Isolation::Worker {
                let ename = fn_env_struct_name(f);
                if f.ret.trim() == "Str" {
                    o.push_str("    var env_w = env;\n    bytes_put_be(env_w, 4, 4, 2147483648);\n");
                    o.push_str(&format!("    Ok({} {{ status: 0, buf: env_w }})\n", ename));
                } else {
                    o.push_str(&format!("    Ok({} {{ status: 0, buf: env }})\n", ename));
                }
            } else if f.ret == "Unit" {
                o.push_str("    Ok({})\n");
            } else {
                o.push_str(&format!("    Ok({})\n", standin_zero_expr(contract, &f.ret)));
            }
        } else if f.isolation == Isolation::Worker || f.ret == "Unit" {
            // Unit return
        } else {
            o.push_str(&format!("    {}\n", standin_zero_expr(contract, &f.ret)));
        }
        o.push_str("}\n\n");
    } else {
        o.push_str(&format!(
            "{}fn {}({}){} with {};\n\n",
            raw_vis,
            raw_name,
            raw_params.join(", "),
            ret_ann,
            eff_str
        ));
    }

    // Public wrapper when isolation == "worker" or status_map != None
    if needs_wrapper {
        emit_cm_wrapper(contract, f, &raw_name, &eff_str, o)?;
    }

    // Classified[T] safe sink helper when classified_sinks is non-empty
    if !f.classified_sinks.is_empty() {
        emit_cm_classified_helper(contract, f, &eff_str, o)?;
    }

    Ok(())
}

fn emit_cm_wrapper(
    contract: &Contract,
    f: &FnSpec,
    raw_name: &str,
    eff_str: &str,
    o: &mut String,
) -> Result<(), String> {
    let pub_params: Vec<String> = f
        .params
        .iter()
        .map(|p| format!("{}: {}", p.name, p.cm_type))
        .collect();
    let arg_names: Vec<String> = f.params.iter().map(|p| p.name.clone()).collect();
    let err_ty = &contract.error_type;
    let has_ub = fn_has_unique_bytes(contract, f);
    let wrap_ok = wrapper_ok_type(f, has_ub);

    if f.blocking && f.isolation == Isolation::Worker {
        if has_ub {
            o.push_str(&format!(
                "pub fn {}({}): Result[{}, {}] with {} {{\n",
                f.name,
                pub_params.join(", "),
                err_ty,
                wrap_ok,
                eff_str
            ));
            o.push_str(&format!("    match {}({}) {{\n", raw_name, arg_names.join(", ")));
            o.push_str(&format!(
                "        Err(_) => Err({}::ForeignTimeout),\n",
                err_ty
            ));
            o.push_str("        Ok(res) => {\n");
            o.push_str("            let st = widen(res.status);\n");
            o.push_str(&format!(
                "            if st == 2 {{ Err({err_ty}::ForeignCrashed) }} else if st == 3 {{ Err({err_ty}::ForeignTimeout) }} else if st != 0 {{ Err({err_ty}::Invalid) }} else {{ Ok(res) }}\n"
            ));
            o.push_str("        },\n    }\n}\n\n");
        } else {
            let env_cap = match classify_ret(contract, &f.ret)? {
                RetKind::Str | RetKind::OptStr => contract.max_probe_bytes.max(4096),
                _ => 16,
            };
            o.push_str(&format!(
                "pub fn {}({}): Result[{}, {}] with {} {{\n",
                f.name,
                pub_params.join(", "),
                err_ty,
                wrap_ok,
                eff_str
            ));
            let mut call_args = arg_names;
            call_args.push("env".to_string());
            let ename = fn_env_struct_name(f);
            o.push_str(&format!("    let env = bytes_new({});\n", env_cap));
            o.push_str(&format!("    match {}({}) {{\n", raw_name, call_args.join(", ")));
            o.push_str(&format!(
                "        Err(_) => Err({}::ForeignTimeout),\n",
                err_ty
            ));
            o.push_str("        Ok(res) => {\n");
            o.push_str(&format!("            let {ename} {{ status, buf }} = res;\n"));
            o.push_str("            let st = widen(status);\n");
            o.push_str(&format!(
                "            if st == 2 {{ Err({err_ty}::ForeignCrashed) }} else if st == 3 {{ Err({err_ty}::ForeignTimeout) }} else if st != 0 {{ Err({err_ty}::Invalid) }} else {{\n"
            ));
            let decode = emit_decode_env_ret(&f.ret, "buf", err_ty, f.status_map);
            o.push_str(&format!("                {}\n", decode));
            o.push_str("            }\n        },\n    }\n}\n\n");
        }
        return Ok(());
    }

    if f.isolation == Isolation::Worker {
        let env_cap = match classify_ret(contract, &f.ret)? {
            RetKind::Str | RetKind::OptStr => contract.max_probe_bytes.max(4096),
            _ => 16,
        };
        o.push_str(&format!(
            "pub fn {}({}): Result[{}, {}] with {} {{\n",
            f.name,
            pub_params.join(", "),
            err_ty,
            wrap_ok,
            eff_str
        ));
        let mut call_args = arg_names;
        call_args.push("env".to_string());
        o.push_str(&format!("    var env = bytes_new({});\n", env_cap));
        o.push_str(&format!("    {}({});\n", raw_name, call_args.join(", ")));
        o.push_str("    let iso = widen(bytes_get_i32(env, 0));\n");
        o.push_str(&format!(
            "    if iso == 2 {{ return Err({err_ty}::ForeignCrashed); }}\n\
             \x20   if iso == 3 {{ return Err({err_ty}::ForeignTimeout); }}\n\
             \x20   if iso != 0 {{ return Err({err_ty}::Invalid); }}\n"
        ));
        let decode = emit_decode_env_ret(&f.ret, "env", err_ty, f.status_map);
        o.push_str(&format!("    {}\n", decode));
        o.push_str("}\n\n");
        return Ok(());
    }

    // status_map != None with isolation == None
    o.push_str(&format!(
        "pub fn {}({}): Result[{}, {}] with {} {{\n",
        f.name,
        pub_params.join(", "),
        err_ty,
        wrap_ok,
        eff_str
    ));
    let call_expr = format!("{}({})", raw_name, arg_names.join(", "));
    if f.blocking {
        o.push_str(&format!("    match {} {{\n", call_expr));
        o.push_str(&format!("        Err(_) => Err({}::ForeignTimeout),\n", err_ty));
        if has_ub {
            let st_expr = if f.status_type == "Int" {
                "res.status".to_string()
            } else {
                "widen(res.status)".to_string()
            };
            match f.status_map {
                StatusMap::NonZeroErr => o.push_str(&format!(
                    "        Ok(res) => if {st_expr} == 0 {{ Ok(res) }} else {{ Err({err_ty}::Invalid) }},\n"
                )),
                StatusMap::NegErr => o.push_str(&format!(
                    "        Ok(res) => if {st_expr} >= 0 {{ Ok(res) }} else {{ Err({err_ty}::Invalid) }},\n"
                )),
                StatusMap::None => o.push_str("        Ok(res) => Ok(res),\n"),
            }
        } else {
            let val_expr = if f.ret == "Int" {
                "rc".to_string()
            } else {
                "widen(rc)".to_string()
            };
            match f.status_map {
                StatusMap::NonZeroErr => o.push_str(&format!(
                    "        Ok(rc) => if {val_expr} == 0 {{ Ok({{}}) }} else {{ Err({err_ty}::Invalid) }},\n"
                )),
                StatusMap::NegErr => o.push_str(&format!(
                    "        Ok(rc) => {{ let v = {val_expr}; if v >= 0 {{ Ok(v) }} else {{ Err({err_ty}::Invalid) }} }},\n"
                )),
                StatusMap::None => o.push_str("        Ok(rc) => Ok(rc),\n"),
            }
        }
        o.push_str("    }\n}\n\n");
        return Ok(());
    }

    let val_expr = if f.ret == "Int" {
        "rc".to_string()
    } else {
        "widen(rc)".to_string()
    };
    match f.status_map {
        StatusMap::NonZeroErr => {
            o.push_str(&format!("    let rc = {};\n", call_expr));
            o.push_str(&format!(
                "    if {} == 0 {{ Ok({{}}) }} else {{ Err({}::Invalid) }}\n",
                val_expr, err_ty
            ));
        }
        StatusMap::NegErr => {
            o.push_str(&format!("    let rc = {};\n", call_expr));
            o.push_str(&format!(
                "    let v = {};\n    if v >= 0 {{ Ok(v) }} else {{ Err({}::Invalid) }}\n",
                val_expr, err_ty
            ));
        }
        StatusMap::None => {
            o.push_str(&format!("    Ok({})\n", call_expr));
        }
    }
    o.push_str("}\n\n");
    Ok(())
}

fn emit_decode_env_ret(ret: &str, buf_name: &str, err_ty: &str, status_map: StatusMap) -> String {
    let raw_expr = match ret.trim() {
        "Unit" => "{}".to_string(),
        "Int" => format!("widen(bytes_get_i64({}, 8))", buf_name),
        "Int64" => format!("bytes_get_i64({}, 8)", buf_name),
        "Int32" => format!("bytes_get_i32({}, 12)", buf_name),
        "Int16" => format!("bytes_get_i16({}, 14)", buf_name),
        "Int8" => format!("bytes_get_i8({}, 15)", buf_name),
        "UInt64" => format!("bytes_get_u64({}, 8)", buf_name),
        "UInt32" => format!("bytes_get_u32({}, 12)", buf_name),
        "UInt16" => format!("bytes_get_u16({}, 14)", buf_name),
        "UInt8" => format!("bytes_get({}, 15)", buf_name),
        "Float" => format!("float_from_bits(widen(bytes_get_i64({}, 8)))", buf_name),
        "Bool" => format!("widen(bytes_get({}, 15)) != 0", buf_name),
        "Str" => {
            return format!(
                "let tag = widen(bytes_get_u32({buf_name}, 4)); let slen = tag & 2147483647; if (tag >> 31) == 0 {{ Err({err_ty}::Invalid) }} else {{ match str_from_bytes(slice({buf_name}, 8, slen)) {{ Ok(s) => Ok(s), Err(_) => Err({err_ty}::Invalid) }} }}"
            );
        }
        "Option[Str]" => {
            return format!(
                "let tag = widen(bytes_get_u32({buf_name}, 4)); let slen = tag & 2147483647; if (tag >> 31) == 0 {{ Ok(None) }} else {{ match str_from_bytes(slice({buf_name}, 8, slen)) {{ Ok(s) => Ok(Some(s)), Err(_) => Err({err_ty}::Invalid) }} }}"
            );
        }
        _ => "{}".to_string(),
    };

    match status_map {
        StatusMap::None => format!("Ok({})", raw_expr),
        StatusMap::NonZeroErr => {
            let v = if ret.trim() == "Int" {
                raw_expr
            } else {
                format!("widen({})", raw_expr)
            };
            format!("if {} == 0 {{ Ok({{}}) }} else {{ Err({}::Invalid) }}", v, err_ty)
        }
        StatusMap::NegErr => {
            let v = if ret.trim() == "Int" {
                raw_expr
            } else {
                format!("widen({})", raw_expr)
            };
            format!("let v = {}; if v >= 0 {{ Ok(v) }} else {{ Err({}::Invalid) }}", v, err_ty)
        }
    }
}

fn emit_cm_classified_helper(
    contract: &Contract,
    f: &FnSpec,
    base_eff: &str,
    o: &mut String,
) -> Result<(), String> {
    let err_ty = &contract.error_type;
    let has_ub = fn_has_unique_bytes(contract, f);
    let mut safe_params = Vec::new();
    let mut call_args = Vec::new();
    let mut redact_stmts = Vec::new();
    let mut reveal_chain: Vec<(String, bool)> = Vec::new(); // (param_name, is_str)

    for p in &f.params {
        let is_sink = f.classified_sinks.iter().any(|s| s == &p.name);
        if !is_sink {
            safe_params.push(format!("{}: {}", p.name, p.cm_type));
            call_args.push(p.name.clone());
            continue;
        }
        let is_str = p.cm_type.trim() == "borrow Str" || p.cm_type.trim() == "Str";
        if is_str {
            safe_params.push(format!("{}: borrow Classified[Str]", p.name));
            match f.classified_policy {
                ClassifiedPolicy::Redact => {
                    redact_stmts.push(format!("    let _safe_{n} = cls_mask_full({n});", n = p.name));
                }
                ClassifiedPolicy::AuditReveal => {
                    reveal_chain.push((p.name.clone(), true));
                }
            }
            call_args.push(format!("_safe_{}", p.name));
        } else {
            safe_params.push(format!("{}: borrow Classified[Int]", p.name));
            match f.classified_policy {
                ClassifiedPolicy::Redact => {
                    redact_stmts.push(format!("    let _safe_{n} = 0;", n = p.name));
                }
                ClassifiedPolicy::AuditReveal => {
                    reveal_chain.push((p.name.clone(), false));
                }
            }
            call_args.push(format!("_safe_{}", p.name));
        }
    }

    let mut effs = base_eff.to_string();
    if f.classified_policy == ClassifiedPolicy::AuditReveal {
        safe_params.push("audit: Channel[RevealEntry]".to_string());
        safe_params.push("principal: Int".to_string());
        safe_params.push("kind: Int".to_string());
        safe_params.push("object: Int".to_string());
        safe_params.push("reason_code: Int".to_string());
        if !effs.contains("Suspend") {
            effs.push_str(", Suspend");
        }
    }

    let needs_wrapper = f.isolation == Isolation::Worker || f.status_map != StatusMap::None;
    let blocking_io = f.blocking && !needs_wrapper;
    let direct_ok = if f.blocking && has_ub {
        fn_result_struct_name(f)
    } else {
        f.ret.clone()
    };

    let wrapper_ret = if needs_wrapper {
        format!("Result[{}, {}]", err_ty, wrapper_ok_type(f, has_ub))
    } else if blocking_io {
        match f.classified_policy {
            ClassifiedPolicy::Redact => format!("Result[IoError, {}]", direct_ok),
            ClassifiedPolicy::AuditReveal => format!("Result[{}, {}]", err_ty, direct_ok),
        }
    } else if f.classified_policy == ClassifiedPolicy::AuditReveal {
        format!("Result[{}, {}]", err_ty, f.ret)
    } else {
        f.ret.clone()
    };

    let ret_ann = if wrapper_ret == "Unit" {
        String::new()
    } else {
        format!(": {}", wrapper_ret)
    };

    o.push_str(&format!(
        "pub fn {}_safe({}){} with {} {{\n",
        f.name,
        safe_params.join(", "),
        ret_ann,
        effs
    ));
    for s in &redact_stmts {
        o.push_str(s);
        o.push('\n');
    }
    let inner_call = format!("{}({})", f.name, call_args.join(", "));
    let leaf_expr = if f.classified_policy == ClassifiedPolicy::AuditReveal && !needs_wrapper {
        if blocking_io {
            format!(
                "match {inner_call} {{\n\
                 \x20           Ok(v) => Ok(v),\n\
                 \x20           Err(_) => Err({err_ty}::ForeignTimeout),\n\
                 \x20       }}"
            )
        } else if f.ret == "Unit" {
            format!("{{ {}; Ok({{}}) }}", inner_call)
        } else {
            format!("Ok({})", inner_call)
        }
    } else {
        inner_call
    };

    let mut body_expr = leaf_expr;
    for (pname, is_str) in reveal_chain.into_iter().rev() {
        let reveal_fn = if is_str { "cls_reveal_str" } else { "cls_reveal_int" };
        body_expr = format!(
            "match {reveal_fn}({pname}, audit, principal, kind, object, reason_code) {{\n\
             \x20       Ok(_safe_{pname}) => {body_expr},\n\
             \x20       Err(_) => Err({err_ty}::AuditRefused),\n\
             \x20   }}"
        );
    }
    o.push_str(&format!("    {}\n", body_expr));
    o.push_str("}\n\n");
    Ok(())
}

// =================================================================================================
// Sanitizer Boundary Probe & Harness (`caiman bind test [--sanitize]`)
// =================================================================================================

struct TempBuildDir(PathBuf);

impl Drop for TempBuildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn resolve_cc() -> String {
    if let Ok(v) = std::env::var("CAIMAN_CC") {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if cfg!(target_os = "macos") {
        if let Ok(mut cur) = std::env::current_dir() {
            loop {
                let cand = cur.join("tools/macos/bin/cc");
                if cand.is_file() {
                    return cand.display().to_string();
                }
                if !cur.pop() {
                    break;
                }
            }
        }
    }
    "cc".to_string()
}

fn run_bind_test(contract: &Contract, contract_dir: &Path, sanitize: bool) -> Result<(), String> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_path = std::env::temp_dir().join(format!("caiman_cbind_test_{}_{}_{}", contract.stem, pid, nanos));
    std::fs::create_dir_all(&tmp_path)
        .map_err(|e| format!("cannot create scratch dir `{}`: {}", tmp_path.display(), e))?;
    let _guard = TempBuildDir(tmp_path.clone());

    write_generated(contract, &tmp_path)?;
    let probe_c = gen_probe_c(contract)?;
    let probe_path = tmp_path.join("_cbind_probe.c");
    std::fs::write(&probe_path, &probe_c)
        .map_err(|e| format!("cannot write probe `{}`: {}", probe_path.display(), e))?;

    let cc = resolve_cc();
    let mut cflags = vec![
        "-std=c11",
        "-Wall",
        "-Wextra",
        "-Wno-unused-parameter",
        "-Werror",
    ];
    if sanitize {
        cflags.extend([
            "-O1",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "-fno-omit-frame-pointer",
        ]);
    } else {
        cflags.extend(["-O2"]);
    }

    let worker_bin = tmp_path.join(format!("{}_worker", contract.stem));
    if contract.has_worker_isolation() {
        let mut wcmd = Command::new(&cc);
        wcmd.args(&cflags)
            .arg("-I")
            .arg(&tmp_path)
            .arg("-I")
            .arg(contract_dir)
            .arg("-o")
            .arg(&worker_bin)
            .arg(tmp_path.join(format!("{}_worker.c", contract.stem)));
        for l in &contract.link {
            wcmd.arg(format!("-l{}", l));
        }
        let wout = wcmd.output().map_err(|e| format!("failed to run `{}`: {}", cc, e))?;
        if !wout.status.success() {
            return Err(format!(
                "worker compilation failed:\n{}",
                String::from_utf8_lossy(&wout.stderr)
            ));
        }
    }

    let probe_bin = tmp_path.join("_cbind_probe");
    let mut pcmd = Command::new(&cc);
    pcmd.args(&cflags)
        .arg("-I")
        .arg(&tmp_path)
        .arg("-I")
        .arg(contract_dir)
        .arg("-o")
        .arg(&probe_bin)
        .arg(tmp_path.join(format!("{}_shim.c", contract.stem)))
        .arg(&probe_path);
    for l in &contract.link {
        pcmd.arg(format!("-l{}", l));
    }
    let pout = pcmd.output().map_err(|e| format!("failed to run `{}`: {}", cc, e))?;
    if !pout.status.success() {
        return Err(format!(
            "probe compilation failed:\n{}",
            String::from_utf8_lossy(&pout.stderr)
        ));
    }

    let mut rcmd = Command::new(&probe_bin);
    rcmd.current_dir(contract_dir);
    if sanitize {
        rcmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    if contract.has_worker_isolation() {
        let env_name = format!("CM_{}_WORKER", contract.stem.to_ascii_uppercase());
        rcmd.env(&env_name, &worker_bin);
    }
    let rout = rcmd.output().map_err(|e| format!("failed to run probe: {}", e))?;
    let stderr = String::from_utf8_lossy(&rout.stderr);
    for marker in [
        "AddressSanitizer",
        "LeakSanitizer",
        "UndefinedBehaviorSanitizer",
        "runtime error:",
    ] {
        if stderr.contains(marker) {
            return Err(format!("sanitizer reported `{}`:\n{}", marker, stderr));
        }
    }
    if !rout.status.success() {
        return Err(format!(
            "probe failed with exit {:?}:\nstdout:\n{}\nstderr:\n{}",
            rout.status.code(),
            String::from_utf8_lossy(&rout.stdout),
            stderr
        ));
    }
    Ok(())
}

fn gen_probe_c(contract: &Contract) -> Result<String, String> {
    let mut o = String::new();
    o.push_str("#ifndef _POSIX_C_SOURCE\n#define _POSIX_C_SOURCE 200809L\n#endif\n");
    o.push_str("#ifdef __APPLE__\n#ifndef _DARWIN_C_SOURCE\n#define _DARWIN_C_SOURCE\n#endif\n#endif\n");
    o.push_str(&format!("#include \"{}_shim.h\"\n", contract.stem));
    o.push_str("#include <stdint.h>\n#include <stdlib.h>\n#include <string.h>\n#include <limits.h>\n\n");
    o.push_str("static void cm_probe_overflow_guard(size_t n) {\n");
    o.push_str("    if (n > SIZE_MAX / 2u) return;\n");
    o.push_str("    volatile size_t ok = n + 1u;\n");
    o.push_str("    (void)ok;\n");
    o.push_str("}\n\n");
    o.push_str("int main(void) {\n");
    o.push_str(&format!(
        "    const size_t max_probe = {}u;\n",
        contract.max_probe_bytes
    ));
    o.push_str("    cm_probe_overflow_guard(SIZE_MAX);\n");
    o.push_str("    cm_probe_overflow_guard((size_t)INT64_MAX);\n");
    o.push_str("    uint8_t* max_buf = (uint8_t*)calloc(1, max_probe);\n");
    o.push_str("    if (!max_buf) return 1;\n");
    o.push_str("    uint8_t small_buf[64];\n");
    o.push_str("    memset(small_buf, 0x41, sizeof small_buf);\n");
    o.push_str("    small_buf[63] = 0;\n");

    let mut handle_vars: BTreeMap<String, String> = BTreeMap::new();
    for t in &contract.types {
        if t.kind == TypeKind::Handle {
            let v = format!("h_{}", to_snake_case(&t.name));
            o.push_str(&format!("    void* {} = NULL;\n", v));
            handle_vars.insert(t.name.clone(), v);
        }
    }

    // Track whether any function takes/returns handles so we probe constructors first if simple
    for f in &contract.fns {
        if is_closer_fn(contract, f) {
            continue;
        }
        let shim_sym = shim_fn_sym(contract, f);
        let ret_kind = classify_ret(contract, &f.ret)?;
        let needs_env = f.isolation == Isolation::Worker
            && (!f.blocking || !fn_has_unique_bytes(contract, f));
        let uses_handle_arg = f
            .params
            .iter()
            .any(|p| matches!(classify_param(contract, p), Ok(ParamKind::BorrowHandle { .. })));

        // If this function takes a handle, only call if handle var was constructed (non-NULL)
        if uses_handle_arg {
            let mut conds = Vec::new();
            for p in &f.params {
                if let Some(h) = p.cm_type.trim().strip_prefix("borrow ").map(str::trim) {
                    if let Some(hv) = handle_vars.get(h) {
                        conds.push(format!("{} != NULL", hv));
                    }
                }
            }
            if !conds.is_empty() {
                o.push_str(&format!("    if ({}) {{\n", conds.join(" && ")));
            }
        }

        // Probe modes:
        // 0 = zero scalars + (NULL, 0) buffers
        // 1 = boundary 1 scalars + valid 64B buffers
        // 2 = boundary -1 scalars + max_probe_bytes buffers (skipped for blocking timeout-sensitive or hang fns? No, worker handles timeout cleanly!)
        let modes: &[(&str, i64)] = &[("zero_null", 0), ("one_small", 1), ("neg_max", -1)];
        for (mname, sval) in modes {
            // Skip probing handle constructors more than once to avoid redundant allocations; close immediately or store
            if matches!(ret_kind, RetKind::Handle(_) | RetKind::OptHandle(_)) && *mname != "one_small"
            {
                continue;
            }
            o.push_str(&format!("    {{ /* probe {} : {} */\n", f.name, mname));
            if needs_env {
                o.push_str("        uint8_t env[256]; memset(env, 0, sizeof env);\n");
            }
            let mut args = Vec::new();
            for p in &f.params {
                match classify_param(contract, p)? {
                    ParamKind::Scalar(ct) => {
                        let lit = if ct == "double" {
                            format!("{}.0", sval)
                        } else if ct == "bool" {
                            if *sval == 0 { "false".to_string() } else { "true".to_string() }
                        } else if ct.starts_with('u') && *sval < 0 {
                            "1u".to_string()
                        } else {
                            format!("({}){}", ct, sval)
                        };
                        args.push(lit);
                    }
                    ParamKind::BorrowStr { .. } => match *mname {
                        "zero_null" => args.push("(const char*)NULL, 0u".to_string()),
                        "one_small" => args.push("(const char*)small_buf, 63u".to_string()),
                        _ => args.push("(const char*)max_buf, max_probe - 1u".to_string()),
                    },
                    ParamKind::BorrowBytes { .. } => match *mname {
                        "zero_null" => args.push("(const uint8_t*)NULL, 0u".to_string()),
                        "one_small" => args.push("small_buf, sizeof small_buf".to_string()),
                        _ => args.push("max_buf, max_probe".to_string()),
                    },
                    ParamKind::VarBytes { .. } | ParamKind::UniqueBytes { .. } => match *mname {
                        "zero_null" => args.push("(uint8_t*)NULL, 0u".to_string()),
                        "one_small" => args.push("small_buf, sizeof small_buf".to_string()),
                        _ => args.push("max_buf, max_probe".to_string()),
                    },
                    ParamKind::BorrowHandle { .. } => {
                        let h = p.cm_type.trim().strip_prefix("borrow ").unwrap().trim();
                        let hv = handle_vars.get(h).cloned().unwrap_or_else(|| "NULL".to_string());
                        args.push(hv);
                    }
                    ParamKind::ReprC { name } => {
                        o.push_str(&format!(
                            "        cm_repr_{name} st_{};\n        memset(&st_{}, 0, sizeof st_{});\n",
                            p.name, p.name, p.name
                        ));
                        args.push(format!("st_{}", p.name));
                    }
                }
            }
            if needs_env {
                args.push("env, sizeof env".to_string());
            }

            let call = format!("{}({})", shim_sym, args.join(", "));
            match &ret_kind {
                RetKind::Handle(h) | RetKind::OptHandle(h) if !f.blocking && f.isolation != Isolation::Worker => {
                    let hv = handle_vars.get(h).cloned().unwrap_or_else(|| "tmp_h".to_string());
                    if let Some(ts) = contract.find_type(h) {
                        o.push_str(&format!(
                            "        void* tmp_h = {call};\n\
                             \x20       if (tmp_h) {{ if ({hv} != NULL) {closer}({hv}); {hv} = tmp_h; }}\n",
                            closer = shim_closer_sym(contract, ts)
                        ));
                    } else {
                        o.push_str(&format!("        (void){call};\n"));
                    }
                }
                RetKind::Unit if !f.blocking => {
                    o.push_str(&format!("        {call};\n"));
                }
                _ if f.isolation == Isolation::Worker && !f.blocking => {
                    o.push_str(&format!("        {call};\n"));
                }
                _ => {
                    o.push_str(&format!("        (void){call};\n"));
                }
            }
            o.push_str("    }\n");
        }

        if uses_handle_arg {
            let has_cond = f
                .params
                .iter()
                .any(|p| p.cm_type.trim().starts_with("borrow ") && handle_vars.contains_key(p.cm_type.trim().strip_prefix("borrow ").unwrap().trim()));
            if has_cond {
                o.push_str("    }\n");
            }
        }
    }

    // Close any open handles before exit so LSan stays at 0 leaks
    for t in &contract.types {
        if t.kind == TypeKind::Handle {
            if let Some(hv) = handle_vars.get(&t.name) {
                o.push_str(&format!(
                    "    if ({hv} != NULL) {{ {}({hv}); {hv} = NULL; }}\n",
                    shim_closer_sym(contract, t)
                ));
            }
        }
    }

    o.push_str("    free(max_buf);\n");
    o.push_str("    return 0;\n");
    o.push_str("}\n");
    Ok(o)
}

// =================================================================================================
// String & Identifier Utilities
// =================================================================================================

fn is_c_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn sanitize_ident(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    out
}

fn to_pascal_case(s: &str) -> String {
    let mut out = String::new();
    for part in s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| !p.is_empty()) {
        let mut cs = part.chars();
        if let Some(first) = cs.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(cs);
        }
    }
    if out.is_empty() {
        "Binding".to_string()
    } else {
        out
    }
}

fn to_snake_case(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

fn escape_toml_str(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn escape_cm_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
