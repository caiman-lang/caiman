//! Native LSP 3.17 stdio JSON-RPC 2.0 server (`caiman lsp`, `B-2539`..`B-2541`).
//!
//! Zero external crates (`std` only), zero outbound sockets, strict workspace-root path
//! sandboxing, and SHA-256 incremental package caching (`IdePackageCache`) targeting
//! `P-LSP-1` (`p95 <= 15 ms`, `p99 <= 30 ms`).

use crate::diag;
use crate::fix_snippets;
use crate::ide_ast::{self, IdeHoleKind, IdeSpan, LineStarts};
use crate::ide_complete::{self, CompleteItem, CompleteKind, TextEditPatch};
use crate::loader::{self, Loaded};
use crate::lsp_audit;
use crate::parser::{self, FnDef, Program, Type};
use crate::pkg::{self, Limits, SrcFile, World};
use crate::sha256::sha256_hex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

// ---------- Minimal RFC 8259 JSON parser & emitter (std-only) ----------

#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            Json::Float(f) => Some(*f as i64),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_obj(&self) -> Option<&BTreeMap<String, Json>> {
        match self {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&Json> {
        self.as_obj()?.get(key)
    }

    fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Float(f) => {
                if f.is_finite() {
                    out.push_str(&f.to_string());
                } else {
                    out.push_str("null");
                }
            }
            Json::Str(s) => write_json_str(out, s),
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Json::Obj(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_str(out, k);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { bytes: s.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse(&mut self) -> Result<Json, String> {
        let v = self.parse_val(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("trailing bytes at {}", self.pos));
        }
        Ok(v)
    }

    fn parse_val(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 128 {
            return Err("JSON nesting depth exceeded".to_string());
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| "unexpected EOF".to_string())?;
        match b {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(Json::Str),
            b't' => self.expect_lit(b"true", Json::Bool(true)),
            b'f' => self.expect_lit(b"false", Json::Bool(false)),
            b'n' => self.expect_lit(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.parse_num(),
            _ => Err(format!("unexpected byte `{}` at {}", b as char, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_num(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at {}", start)),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction at {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "invalid UTF-8")?;
        if is_float {
            let f = raw.parse::<f64>().map_err(|_| "invalid float")?;
            Ok(Json::Float(f))
        } else if let Ok(n) = raw.parse::<i64>() {
            Ok(Json::Int(n))
        } else {
            let f = raw.parse::<f64>().map_err(|_| "invalid number")?;
            Ok(Json::Float(f))
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".to_string());
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|_| "bad utf8")?;
        let val = u16::from_str_radix(s, 16).map_err(|_| "bad hex")?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut out = String::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err("unterminated string".to_string());
            }
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or_else(|| "unterminated escape".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xd800..=0xdbff).contains(&u1) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err("unpaired high surrogate".to_string());
                            }
                            self.pos += 2;
                            let u2 = self.parse_hex4()?;
                            if !(0xdc00..=0xdfff).contains(&u2) {
                                return Err("invalid low surrogate".to_string());
                            }
                            let cp = 0x10000 + (((u1 as u32 - 0xd800) << 10) | (u2 as u32 - 0xdc00));
                            let ch = char::from_u32(cp).ok_or_else(|| "invalid unicode".to_string())?;
                            out.push(ch);
                        } else if (0xdc00..=0xdfff).contains(&u1) {
                            return Err("unpaired low surrogate".to_string());
                        } else {
                            let ch = char::from_u32(u1 as u32).ok_or_else(|| "invalid unicode".to_string())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err("invalid escape".to_string()),
                }
            } else if b < 0x20 {
                return Err("control byte in string".to_string());
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| "bad utf8")?;
                let ch = rest.chars().next().ok_or_else(|| "unexpected EOF".to_string())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
    }

    fn parse_arr(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.parse_val(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err("expected `,` or `]`".to_string()),
            }
        }
    }

    fn parse_obj(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err("expected string key".to_string());
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("expected `:`".to_string());
            }
            self.pos += 1;
            let val = self.parse_val(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(map));
                }
                _ => return Err("expected `,` or `}`".to_string()),
            }
        }
    }
}

fn jobj(pairs: Vec<(&str, Json)>) -> Json {
    let mut m = BTreeMap::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Json::Obj(m)
}

fn lsp_pos(line0: u32, col0: u32) -> Json {
    jobj(vec![
        ("line", Json::Int(line0 as i64)),
        ("character", Json::Int(col0 as i64)),
    ])
}

fn lsp_range(l0: u32, c0: u32, l1: u32, c1: u32) -> Json {
    jobj(vec![("start", lsp_pos(l0, c0)), ("end", lsp_pos(l1, c1))])
}

fn span_to_lsp_range(src: &str, ls: &LineStarts, span: IdeSpan) -> Json {
    let (sl, sc) = ls.byte_to_lsp(src, span.start_byte);
    let (el, ec) = ls.byte_to_lsp(src, span.end_byte);
    lsp_range(sl, sc, el, ec)
}

fn patch_to_text_edit(src: &str, ls: &LineStarts, patch: &TextEditPatch) -> Json {
    let (sl, sc) = ls.byte_to_lsp(src, patch.start_byte as u32);
    let (el, ec) = ls.byte_to_lsp(src, patch.end_byte as u32);
    jobj(vec![
        ("range", lsp_range(sl, sc, el, ec)),
        ("newText", Json::Str(patch.new_text.clone())),
    ])
}

// ---------- URI & Workspace Sandboxing ----------

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn canonicalize_soft(path: &Path) -> Result<PathBuf, String> {
    if let Ok(c) = std::fs::canonicalize(path) {
        return Ok(c);
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path;
    loop {
        if cur.exists() {
            let mut base = std::fs::canonicalize(cur).map_err(|e| e.to_string())?;
            for part in tail.iter().rev() {
                base.push(part);
            }
            return Ok(base);
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return Err("cannot resolve path".to_string()),
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{}", s)
    } else {
        format!("file:///{}", s)
    }
}

// ---------- Incremental Package & Active-Buffer Cache ----------

#[derive(Clone, Debug)]
struct CachedDepFile {
    sha256: String,
    pkg: String,
    shown: String,
    raw_text: String,
    prog: Option<Program>,
    docs: HashMap<String, String>,
}

#[derive(Clone, Debug)]
struct CachedWorldDeps {
    dep_key: String,
    world_template: World,
    limits: Limits,
    deps: Vec<CachedDepFile>,
}

#[derive(Clone)]
struct ActiveState {
    src_hash: String,
    imp_fp: String,
    dep_count: usize,
    full_checked: bool,
    diagnostics: Vec<Json>,
    loaded: Option<std::sync::Arc<Loaded>>,
}

#[derive(Default)]
struct IdePackageCache {
    dep_files: HashMap<String, CachedDepFile>,
    entry_deps: HashMap<String, CachedWorldDeps>,
    active: HashMap<String, ActiveState>,
}

fn extract_doc_comments(src: &str) -> HashMap<String, String> {
    let mut docs = HashMap::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut pending: Vec<String> = Vec::new();
    for line in &lines {
        let t = line.trim();
        if let Some(d) = t.strip_prefix("///") {
            pending.push(d.trim().to_string());
        } else if let Some(c) = t.strip_prefix("// core:") {
            pending.push(format!("core: {}", c.trim()));
        } else if t.starts_with("//") || t.is_empty() || t.starts_with('@') {
            if t.is_empty() {
                pending.clear();
            }
        } else {
            if !pending.is_empty() {
                if let Some(name) = declared_item_name_on_line(t) {
                    docs.insert(name, pending.join("\n"));
                }
                pending.clear();
            }
        }
    }
    docs
}

fn declared_item_name_on_line(trimmed: &str) -> Option<String> {
    let mut rest = trimmed;
    for prefix in ["pub ", "idempotent ", "nocancel ", "sealed ", "unique ", "resource "] {
        if let Some(r) = rest.strip_prefix(prefix) {
            rest = r.trim_start();
        }
    }
    for kw in ["fn ", "struct ", "enum ", "trait ", "type ", "static ", "registry "] {
        if let Some(r) = rest.strip_prefix(kw) {
            let ident: String = r
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !ident.is_empty() {
                return Some(ident);
            }
        }
    }
    None
}

fn strip_imports_preserve_lines(src: &str) -> Result<String, String> {
    let mut body = String::with_capacity(src.len());
    let mut item_seen = false;
    for (n, line) in src.lines().enumerate() {
        match loader::directive(line).map_err(|e| format!("line {}: {}", n + 1, e))? {
            Some(_) => {
                if item_seen {
                    return Err(format!("line {}: `import` must come before the first item", n + 1));
                }
                body.push('\n');
            }
            None => {
                let t = line.trim();
                item_seen |= !t.is_empty() && !t.starts_with("//");
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    Ok(body)
}

fn import_header_fingerprint(src: &str) -> String {
    let mut out = String::new();
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with("import ") || t.starts_with("include ") {
            out.push_str(t);
            out.push('\n');
        } else if !t.is_empty() && !t.starts_with("//") {
            break;
        }
    }
    sha256_hex(out.as_bytes())
}

fn resolve_unsaved_entry_imports(world: &mut World, entry_path: &Path, active_src: &str) {
    fn find_manifest_up(file: &Path) -> Option<PathBuf> {
        let mut dir = file.parent();
        while let Some(d) = dir {
            let cand = d.join("caiman.toml");
            if cand.is_file() {
                return Some(cand);
            }
            dir = d.parent();
        }
        None
    }

    fn resolve_target(from: &Path, segs: &[String]) -> Option<PathBuf> {
        if segs.is_empty() {
            return None;
        }
        if segs[0] == "std" {
            if segs.len() < 2 {
                return None;
            }
            let root = loader::std_root()?;
            let cand = root.join(format!("{}.cm", segs[1..].join("/")));
            cand.is_file().then_some(cand)
        } else {
            loader::find_file(from, &format!("{}.cm", segs.join("/")))
        }
    }

    fn add_dep_file(world: &mut World, file: &Path, depth: usize) -> Option<usize> {
        if depth > 16 {
            return None;
        }
        let canon = std::fs::canonicalize(file).ok()?;
        let canon_str = canon.to_string_lossy().to_string();
        if let Some(idx) = world.files.iter().position(|f| f.path == canon_str) {
            return Some(idx);
        }
        let raw_text = std::fs::read_to_string(&canon).ok()?;
        let (pkg_name, dir_str) = match find_manifest_up(&canon) {
            None => (pkg::DEFAULT_PKG.to_string(), None),
            Some(mp) => {
                let dir_s = mp.parent().map(|d| d.display().to_string());
                if let Ok(mt) = std::fs::read_to_string(&mp) {
                    if let Ok(m) = pkg::parse_manifest(&mt) {
                        let name = m.name.clone();
                        if !world.manifests.iter().any(|ex| ex.name == name) {
                            world.manifests.push(m);
                        }
                        (name, dir_s)
                    } else {
                        (pkg::DEFAULT_PKG.to_string(), dir_s)
                    }
                } else {
                    (pkg::DEFAULT_PKG.to_string(), dir_s)
                }
            }
        };
        let shown = if let Some(std_dir) = loader::std_root() {
            if let Ok(rel) = canon.strip_prefix(&std_dir) {
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if rel_slash.is_empty() {
                    "std".to_string()
                } else {
                    format!("std/{}", rel_slash)
                }
            } else {
                canon
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("dep.cm")
                    .to_string()
            }
        } else {
            canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("dep.cm")
                .to_string()
        };
        let stripped = strip_imports_preserve_lines(&raw_text).unwrap_or(raw_text.clone());
        let idx = world.files.len();
        world.files.push(SrcFile {
            path: canon_str,
            pkg: pkg_name,
            text: stripped,
            dir: dir_str,
            shown,
            base: 0,
            imports: Vec::new(),
        });
        let mut sub_imports = Vec::new();
        for (n, line) in raw_text.lines().enumerate() {
            if let Ok(Some(loader::Directive::Import(segs))) = loader::directive(line) {
                if let Some(target) = resolve_target(&canon, &segs) {
                    if let Some(target_idx) = add_dep_file(world, &target, depth + 1) {
                        sub_imports.push(pkg::Import {
                            qual: segs.last().cloned().unwrap_or_default(),
                            path: segs.join("."),
                            file: target_idx,
                            line: n + 1,
                        });
                    }
                }
            }
        }
        world.files[idx].imports = sub_imports;
        Some(idx)
    }

    if world.files.is_empty() {
        return;
    }
    let mut new_imports = Vec::new();
    for (n, line) in active_src.lines().enumerate() {
        match loader::directive(line) {
            Ok(Some(loader::Directive::Import(segs))) => {
                if let Some(target) = resolve_target(entry_path, &segs) {
                    if let Some(target_idx) = add_dep_file(world, &target, 1) {
                        new_imports.push(pkg::Import {
                            qual: segs.last().cloned().unwrap_or_default(),
                            path: segs.join("."),
                            file: target_idx,
                            line: n + 1,
                        });
                    }
                }
            }
            Ok(None) => {
                let t = line.trim();
                if !t.is_empty() && !t.starts_with("//") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    world.files[0].imports = new_imports;
}

// ---------- LSP Server ----------

pub struct LspServer {
    root_canon: PathBuf,
    initialized: bool,
    shutdown_requested: bool,
    auditor_mode: bool,
    inlay_hints_enabled: bool,
    style_lints_enabled: bool,
    docs: HashMap<String, String>,
    cache: IdePackageCache,
}

impl LspServer {
    pub fn new(root: PathBuf) -> Self {
        let root_canon = canonicalize_soft(&root).unwrap_or_else(|_| normalize_lexical(&root));
        Self {
            root_canon,
            initialized: false,
            shutdown_requested: false,
            auditor_mode: false,
            inlay_hints_enabled: true,
            style_lints_enabled: false,
            docs: HashMap::new(),
            cache: IdePackageCache::default(),
        }
    }

    pub fn set_auditor_mode(&mut self, on: bool) {
        self.auditor_mode = on;
    }

    pub fn set_style_lints(&mut self, on: bool) {
        self.style_lints_enabled = on;
    }

    fn collect_publish_diagnostics(&self, uri: &str, path: &Path, text: &str) -> Vec<Json> {
        let mut diags = self
            .cache
            .active
            .get(uri)
            .map(|s| s.diagnostics.clone())
            .unwrap_or_default();
        if self.style_lints_enabled {
            let lines: Vec<&str> = text.lines().collect();
            for v in crate::lint_style::check_source(&path.display().to_string(), text) {
                let line0 = v.line.saturating_sub(1) as u32;
                let end_col = lines
                    .get(line0 as usize)
                    .map(|l| l.encode_utf16().count() as u32)
                    .unwrap_or(1);
                diags.push(jobj(vec![
                    ("range", lsp_range(line0, 0, line0, end_col)),
                    ("severity", Json::Int(2)),
                    ("code", Json::Str(v.rule.to_string())),
                    ("source", Json::Str("caiman-style".to_string())),
                    ("message", Json::Str(v.message)),
                ]));
            }
        }
        diags
    }

    fn uri_to_path(&self, uri: &str) -> Result<PathBuf, (i64, String)> {
        let rest = uri
            .strip_prefix("file://")
            .ok_or_else(|| (-32602, format!("unsupported URI scheme: {}", uri)))?;
        let decoded = percent_decode(rest);
        let candidate = Path::new(&decoded);
        let resolved = canonicalize_soft(candidate)
            .unwrap_or_else(|_| normalize_lexical(candidate));
        if !resolved.starts_with(&self.root_canon) {
            return Err((
                -32602,
                format!("path escapes workspace root: {}", uri),
            ));
        }
        Ok(resolved)
    }

    fn open_or_disk_text(&self, uri: &str, path: &Path) -> Option<String> {
        if let Some(s) = self.docs.get(uri) {
            return Some(s.clone());
        }
        std::fs::read_to_string(path).ok()
    }

    fn has_imports_or_manifest(src: &str, path: &Path) -> bool {
        if src.lines().any(|l| l.trim_start().starts_with("import ")) {
            return true;
        }
        let mut dir = path.parent();
        while let Some(d) = dir {
            if d.join("caiman.toml").is_file() {
                return true;
            }
            if d.join(".git").exists() {
                break;
            }
            dir = d.parent();
        }
        false
    }

    fn ensure_deps_cached(&mut self, entry_path: &Path, active_src: &str) -> Option<CachedWorldDeps> {
        let key_path = entry_path.to_string_lossy().to_string();
        let imp_fp = import_header_fingerprint(active_src);
        if let Some(existing) = self.cache.entry_deps.get(&key_path) {
            let mut still_valid = existing.dep_key.starts_with(&imp_fp);
            if still_valid {
                for dep in &existing.deps {
                    let path_ref = Path::new(&existing.world_template.files[0].path);
                    let _ = path_ref;
                    let dep_disk_path = existing
                        .world_template
                        .files
                        .iter()
                        .find(|f| f.shown == dep.shown)
                        .map(|f| f.path.as_str())
                        .unwrap_or("");
                    if dep_disk_path.is_empty() {
                        still_valid = false;
                        break;
                    }
                    let Ok(bytes) = std::fs::read(dep_disk_path) else {
                        still_valid = false;
                        break;
                    };
                    if sha256_hex(&bytes) != dep.sha256 {
                        still_valid = false;
                        break;
                    }
                }
            }
            if still_valid {
                return Some(existing.clone());
            }
        }

        let (mut world, limits) = loader::load_world(&key_path).ok()?;
        resolve_unsaved_entry_imports(&mut world, entry_path, active_src);
        let mut deps = Vec::new();
        let mut combined_hashes = imp_fp.clone();
        for f in world.files.iter().skip(1) {
            let raw_text = std::fs::read_to_string(&f.path).unwrap_or_default();
            let sha = sha256_hex(raw_text.as_bytes());
            combined_hashes.push('|');
            combined_hashes.push_str(&sha);
            let cached_dep = if let Some(prev) = self.cache.dep_files.get(&f.path) {
                if prev.sha256 == sha {
                    prev.clone()
                } else {
                    let stripped = strip_imports_preserve_lines(&raw_text).unwrap_or_else(|_| f.text.clone());
                    let prog = parser::parse_at(&stripped, f.base + 1).ok();
                    let docs = extract_doc_comments(&raw_text);
                    let entry = CachedDepFile {
                        sha256: sha.clone(),
                        pkg: f.pkg.clone(),
                        shown: f.shown.clone(),
                        raw_text,
                        prog,
                        docs,
                    };
                    self.cache.dep_files.insert(f.path.clone(), entry.clone());
                    entry
                }
            } else {
                let stripped = strip_imports_preserve_lines(&raw_text).unwrap_or_else(|_| f.text.clone());
                let prog = parser::parse_at(&stripped, f.base + 1).ok();
                let docs = extract_doc_comments(&raw_text);
                let entry = CachedDepFile {
                    sha256: sha.clone(),
                    pkg: f.pkg.clone(),
                    shown: f.shown.clone(),
                    raw_text,
                    prog,
                    docs,
                };
                self.cache.dep_files.insert(f.path.clone(), entry.clone());
                entry
            };
            deps.push(cached_dep);
        }

        let cached = CachedWorldDeps {
            dep_key: combined_hashes,
            world_template: world,
            limits,
            deps,
        };
        self.cache.entry_deps.insert(key_path, cached.clone());
        Some(cached)
    }

    fn build_in_memory_loaded_and_diags(
        &mut self,
        uri: &str,
        path: &Path,
        src: &str,
    ) -> (Option<Loaded>, Vec<Json>) {
        let path_str = path.to_string_lossy().to_string();
        let ls = LineStarts::new(src);
        diag::set_source_text(&path_str, src);

        let multi_pkg = Self::has_imports_or_manifest(src, path);
        if !multi_pkg {
            let stripped = match strip_imports_preserve_lines(src) {
                Ok(s) => s,
                Err(e) => {
                    let diag_json = self.format_lsp_diag(uri, src, &ls, &path_str, &e);
                    return (None, vec![diag_json]);
                }
            };
            let prog = match parser::parse(&stripped) {
                Ok(p) => p,
                Err(e) => {
                    let diag_json = self.format_lsp_diag(uri, src, &ls, &path_str, &e);
                    return (None, vec![diag_json]);
                }
            };
            let shown = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("main.cm")
                .to_string();
            diag::set_source_text(&shown, src);
            let world = World {
                manifests: Vec::new(),
                files: vec![SrcFile {
                    path: path_str.clone(),
                    pkg: pkg::DEFAULT_PKG.to_string(),
                    text: stripped,
                    dir: None,
                    shown: shown.clone(),
                    base: 0,
                    imports: Vec::new(),
                }],
            };
            let map = loader::line_map(&world);
            loader::set_display(map.clone());
            loader::set_names(Vec::new());
            let loaded = Loaded {
                prog: prog.clone(),
                map,
                world,
                limits: Limits::default(),
                typed: pkg::TypedCtx::default(),
            };
            match run_front_end_checks_in_mem(prog, None) {
                Ok(()) => (Some(loaded), Vec::new()),
                Err(errs) => {
                    let diags = self.format_lsp_diags(uri, src, &ls, &path_str, &shown, &errs);
                    (Some(loaded), diags)
                }
            }
        } else {
            let Some(deps_cached) = self.ensure_deps_cached(path, src) else {
                // Fallback to standalone parse if world failed to load (e.g. unsaved manifest/broken import).
                let stripped = strip_imports_preserve_lines(src).unwrap_or_else(|_| src.to_string());
                match parser::parse(&stripped) {
                    Ok(prog) => {
                        let shown = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("main.cm")
                            .to_string();
                        let world = World {
                            manifests: Vec::new(),
                            files: vec![SrcFile {
                                path: path_str.clone(),
                                pkg: pkg::DEFAULT_PKG.to_string(),
                                text: stripped,
                                dir: None,
                                shown: shown.clone(),
                                base: 0,
                                imports: Vec::new(),
                            }],
                        };
                        let map = loader::line_map(&world);
                        let loaded = Loaded {
                            prog: prog.clone(),
                            map,
                            world,
                            limits: Limits::default(),
                            typed: pkg::TypedCtx::default(),
                        };
                        let diags = match run_front_end_checks_in_mem(prog, None) {
                            Ok(()) => Vec::new(),
                            Err(errs) => self.format_lsp_diags(uri, src, &ls, &path_str, &shown, &errs),
                        };
                        return (Some(loaded), diags);
                    }
                    Err(e) => {
                        let d = self.format_lsp_diag(uri, src, &ls, &path_str, &e);
                        return (None, vec![d]);
                    }
                }
            };

            let mut world = deps_cached.world_template.clone();
            let stripped0 = match strip_imports_preserve_lines(src) {
                Ok(s) => s,
                Err(e) => {
                    let d = self.format_lsp_diag(uri, src, &ls, &path_str, &e);
                    return (None, vec![d]);
                }
            };
            world.files[0].text = stripped0;
            let mut base = 0usize;
            for f in world.files.iter_mut() {
                f.base = base;
                base += f.text.lines().count() + 1;
            }
            let entry_shown = world.files[0].shown.clone();
            diag::set_source_text(&entry_shown, src);

            let mut res = loader::resolve_world(&world);
            let map = loader::line_map(&world);
            loader::set_display(map.clone());
            loader::set_names(res.display.clone());

            if let Some((_, e)) = res.parse_errors.first() {
                let d = self.format_lsp_diag(uri, src, &ls, &entry_shown, e);
                return (None, vec![d]);
            }
            let mut a = pkg::analyze_resolved(&world, &res, &deps_cached.limits);
            let typed = std::mem::take(&mut a.typed);
            if !a.errors.is_empty() {
                let diags = self.format_lsp_diags(uri, src, &ls, &path_str, &entry_shown, &a.errors);
                return (None, diags);
            }
            if !res.errors.is_empty() {
                let errs = std::mem::take(&mut res.errors);
                let diags = self.format_lsp_diags(uri, src, &ls, &path_str, &entry_shown, &errs);
                return (None, diags);
            }

            let mut parts = Vec::new();
            for i in loader::join_order(&world) {
                if let Some(mut p) = res.progs[i].take() {
                    let pkg = world.files[i].pkg.clone();
                    for f in &mut p.fns {
                        f.pkg = pkg.clone();
                    }
                    parts.push(p);
                }
            }
            let mut prog = join_programs(parts);
            prog.imported_from = world.files.get(1).map_or(0, |f| f.base + 1);
            let loaded = Loaded {
                prog: prog.clone(),
                map,
                world,
                limits: deps_cached.limits.clone(),
                typed: typed.clone(),
            };
            match run_front_end_checks_in_mem(prog, Some(&typed)) {
                Ok(()) => (Some(loaded), Vec::new()),
                Err(errs) => {
                    let diags = self.format_lsp_diags(uri, src, &ls, &path_str, &entry_shown, &errs);
                    (Some(loaded), diags)
                }
            }
        }
    }

    fn format_lsp_diags(
        &self,
        _uri: &str,
        src: &str,
        ls: &LineStarts,
        path_str: &str,
        entry_shown: &str,
        raw_errs: &[String],
    ) -> Vec<Json> {
        let mut out = Vec::new();
        for raw in raw_errs {
            let shown = loader::show_lines(raw);
            for single in split_diag_blocks(&shown) {
                let parsed = diag::parse(&single, "compile");
                if let Some(ref f) = parsed.file {
                    if f != entry_shown && f != path_str && !path_str.ends_with(&format!("/{}", f)) {
                        continue;
                    }
                }
                let enriched = diag::enrich_diagnostic(&single, src, Some(path_str));
                let d = diag::parse(&enriched, "compile");
                let line1 = d.line.unwrap_or(1).max(1) as u32;
                let sp = ls.line_span(src, line1);
                let range = span_to_lsp_range(src, ls, sp);
                let severity = if d.severity == "warning" { 2 } else { 1 };
                let mut msg = d.reason.clone();
                if let Some(fix) = &d.fix {
                    msg.push_str("\nhelp: ");
                    msg.push_str(fix);
                }
                let mut pairs = vec![
                    ("range", range),
                    ("severity", Json::Int(severity)),
                    ("source", Json::Str("caiman".to_string())),
                    ("message", Json::Str(msg)),
                ];
                if let Some(code) = d.code {
                    pairs.push(("code", Json::Str(code)));
                }
                out.push(jobj(pairs));
            }
        }
        out
    }

    fn format_lsp_diag(
        &self,
        uri: &str,
        src: &str,
        ls: &LineStarts,
        path_str: &str,
        raw: &str,
    ) -> Json {
        self.format_lsp_diags(uri, src, ls, path_str, path_str, &[raw.to_string()])
            .into_iter()
            .next()
            .unwrap_or_else(|| {
                jobj(vec![
                    ("range", lsp_range(0, 0, 0, 1)),
                    ("severity", Json::Int(1)),
                    ("source", Json::Str("caiman".to_string())),
                    ("message", Json::Str(raw.to_string())),
                ])
            })
    }

    fn refresh_active_light(&mut self, uri: &str, path: &Path, src: &str, run_full: bool) {
        let src_hash = sha256_hex(src.as_bytes());
        let imp_fp = import_header_fingerprint(src);
        let needs_update = self
            .cache
            .active
            .get(uri)
            .is_none_or(|st| st.src_hash != src_hash || (run_full && !st.full_checked));
        if !needs_update {
            return;
        }
        let ide_parse = ide_ast::parse_for_ide(src, src.len());
        let (loaded, diagnostics, full_checked) = if run_full {
            let prev_loaded = self.cache.active.get(uri).and_then(|st| st.loaded.clone());
            let (l, d) = self.build_in_memory_loaded_and_diags(uri, path, src);
            (l.map(std::sync::Arc::new).or(prev_loaded), d, true)
        } else {
            // Fast path for keystroke latency (`P-LSP-1`): preserve cached `loaded` if unchanged deps,
            // or run quick single-file parse error reporting without re-checking 50 dependency packages.
            let prev_loaded = self.cache.active.get(uri).and_then(|st| st.loaded.clone());
            let ls = &ide_parse.line_starts;
            let diags: Vec<Json> = ide_parse
                .parse_errors
                .iter()
                .map(|(sp, msg)| {
                    jobj(vec![
                        ("range", span_to_lsp_range(src, ls, *sp)),
                        ("severity", Json::Int(1)),
                        ("source", Json::Str("caiman".to_string())),
                        ("message", Json::Str(msg.clone())),
                    ])
                })
                .collect();
            (prev_loaded, diags, false)
        };
        let dep_count = loaded.as_ref().map_or(0, |l| l.world.files.len().saturating_sub(1));
        self.cache.active.insert(
            uri.to_string(),
            ActiveState {
                src_hash,
                imp_fp,
                dep_count,
                full_checked,
                diagnostics,
                loaded,
            },
        );
    }

    pub fn handle_message(&mut self, raw: &str) -> Vec<String> {
        let Ok(msg) = JsonParser::new(raw).parse() else {
            return vec![jsonrpc_err(Json::Null, -32700, "Parse error")];
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Json::as_str).unwrap_or("");
        let params = msg.get("params");

        if method.is_empty() {
            return Vec::new();
        }

        match method {
            "initialize" => {
                if let Some(opts) = params.and_then(|p| p.get("initializationOptions")) {
                    if let Some(am) = opts.get("auditorMode").and_then(Json::as_bool) {
                        self.set_auditor_mode(am);
                    }
                    if let Some(ih) = opts.get("inlayHints").and_then(|v| v.get("enabled")).and_then(Json::as_bool) {
                        self.inlay_hints_enabled = ih;
                    }
                    if let Some(st) = opts.get("style").or_else(|| opts.get("styleLints")).and_then(Json::as_bool) {
                        self.set_style_lints(st);
                    }
                }
                self.initialized = true;
                let res = server_capabilities();
                id.map(|i| jsonrpc_ok(i, res)).into_iter().collect()
            }
            "initialized" => Vec::new(),
            "shutdown" => {
                self.shutdown_requested = true;
                diag::clear_source_texts();
                id.map(|i| jsonrpc_ok(i, Json::Null)).into_iter().collect()
            }
            "exit" => Vec::new(),
            "workspace/didChangeConfiguration" => {
                if let Some(settings) = params.and_then(|p| p.get("settings")).and_then(|s| s.get("caiman")) {
                    if let Some(am) = settings.get("auditorMode").and_then(Json::as_bool) {
                        self.set_auditor_mode(am);
                    }
                    if let Some(ih) = settings.get("inlayHints").and_then(|v| v.get("enabled")).and_then(Json::as_bool) {
                        self.inlay_hints_enabled = ih;
                    }
                    if let Some(st) = settings.get("style").or_else(|| settings.get("styleLints")).and_then(Json::as_bool) {
                        self.set_style_lints(st);
                    }
                }
                Vec::new()
            }
            "caiman/setAuditorMode" => {
                if let Some(on) = params.and_then(|p| p.get("enabled")).and_then(Json::as_bool) {
                    self.set_auditor_mode(on);
                }
                id.map(|i| jsonrpc_ok(i, jobj(vec![("auditorMode", Json::Bool(self.auditor_mode))])))
                    .into_iter()
                    .collect()
            }
            "textDocument/didOpen" => {
                let Some(td) = params.and_then(|p| p.get("textDocument")) else {
                    return Vec::new();
                };
                let Some(uri) = td.get("uri").and_then(Json::as_str) else {
                    return Vec::new();
                };
                let Ok(path) = self.uri_to_path(uri) else {
                    return Vec::new();
                };
                let text = td
                    .get("text")
                    .and_then(Json::as_str)
                    .map(str::to_string)
                    .or_else(|| std::fs::read_to_string(&path).ok())
                    .unwrap_or_default();
                self.docs.insert(uri.to_string(), text.clone());
                self.refresh_active_light(uri, &path, &text, true);
                let diags = self.collect_publish_diagnostics(uri, &path, &text);
                vec![publish_diagnostics(uri, diags)]
            }
            "textDocument/didChange" => {
                let Some(td) = params.and_then(|p| p.get("textDocument")) else {
                    return Vec::new();
                };
                let Some(uri) = td.get("uri").and_then(Json::as_str) else {
                    return Vec::new();
                };
                let Ok(path) = self.uri_to_path(uri) else {
                    return Vec::new();
                };
                let Some(changes) = params.and_then(|p| p.get("contentChanges")).and_then(Json::as_arr) else {
                    return Vec::new();
                };
                if let Some(last) = changes.last().and_then(|c| c.get("text")).and_then(Json::as_str) {
                    let text = last.to_string();
                    self.docs.insert(uri.to_string(), text.clone());
                    let new_imp_fp = import_header_fingerprint(&text);
                    let prev_info = self.cache.active.get(uri).map(|st| (st.imp_fp.clone(), st.dep_count));
                    let run_full = !Self::has_imports_or_manifest(&text, &path)
                        || prev_info.as_ref().is_none_or(|(old_fp, deps)| *old_fp != new_imp_fp || *deps <= 10);
                    self.refresh_active_light(uri, &path, &text, run_full);
                    let diags = self.collect_publish_diagnostics(uri, &path, &text);
                    return vec![publish_diagnostics(uri, diags)];
                }
                Vec::new()
            }
            "textDocument/didSave" => {
                let Some(td) = params.and_then(|p| p.get("textDocument")) else {
                    return Vec::new();
                };
                let Some(uri) = td.get("uri").and_then(Json::as_str) else {
                    return Vec::new();
                };
                let Ok(path) = self.uri_to_path(uri) else {
                    return Vec::new();
                };
                let text = params
                    .and_then(|p| p.get("text"))
                    .and_then(Json::as_str)
                    .map(str::to_string)
                    .or_else(|| self.docs.get(uri).cloned())
                    .or_else(|| std::fs::read_to_string(&path).ok())
                    .unwrap_or_default();
                self.docs.insert(uri.to_string(), text.clone());
                self.cache.active.remove(uri);
                self.refresh_active_light(uri, &path, &text, true);
                let diags = self.collect_publish_diagnostics(uri, &path, &text);
                vec![publish_diagnostics(uri, diags)]
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|t| t.get("uri"))
                    .and_then(Json::as_str)
                {
                    self.docs.remove(uri);
                    self.cache.active.remove(uri);
                    return vec![publish_diagnostics(uri, Vec::new())];
                }
                Vec::new()
            }
            _ => {
                let Some(req_id) = id else {
                    return Vec::new();
                };
                let res = self.handle_request(method, params);
                match res {
                    Ok(val) => vec![jsonrpc_ok(req_id, val)],
                    Err((code, msg)) => vec![jsonrpc_err(req_id, code, &msg)],
                }
            }
        }
    }

    fn handle_request(&mut self, method: &str, params: Option<&Json>) -> Result<Json, (i64, String)> {
        let p = params.ok_or_else(|| (-32602, "missing params".to_string()))?;
        let uri = p
            .get("textDocument")
            .and_then(|t| t.get("uri"))
            .and_then(Json::as_str)
            .ok_or_else(|| (-32602, "missing textDocument.uri".to_string()))?;
        let path = self.uri_to_path(uri)?;
        let src = self
            .open_or_disk_text(uri, &path)
            .ok_or_else(|| (-32602, format!("cannot read document: {}", uri)))?;
        let path_str = path.to_string_lossy().to_string();

        match method {
            "textDocument/completion" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0);
                let (line1, col1) = ls.byte_to_line_col(&src, byte_off);
                // Active-buffer completion: avoid re-loading 50-pkg workspace on disk when deps are cached (`P-LSP-1`).
                let has_deps = Self::has_imports_or_manifest(&src, &path);
                let mut result = if has_deps {
                    let _ = self.ensure_deps_cached(&path, &src);
                    let mut res = ide_complete::complete_at(&src, None, line1, col1);
                    self.augment_completion_from_cache(&path, &src, byte_off as usize, &mut res.items);
                    res
                } else {
                    ide_complete::complete_at(&src, None, line1, col1)
                };
                result.items.sort_by_key(|item| item.sort_priority);
                let lsp_items: Vec<Json> = result
                    .items
                    .iter()
                    .map(|item| complete_item_to_lsp(&src, &ls, item))
                    .collect();
                Ok(jobj(vec![
                    ("isIncomplete", Json::Bool(false)),
                    ("items", Json::Arr(lsp_items)),
                ]))
            }
            "textDocument/hover" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                let (line1, col1) = ls.byte_to_line_col(&src, byte_off as u32);
                Ok(self.compute_hover(&path, &path_str, &src, &ls, byte_off, line1, col1))
            }
            "textDocument/signatureHelp" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                Ok(self.compute_signature_help(&path, &src, byte_off))
            }
            "textDocument/definition" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                Ok(self.compute_definition(uri, &path, &src, &ls, byte_off))
            }
            "textDocument/typeDefinition" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                let (line1, col1) = ls.byte_to_line_col(&src, byte_off as u32);
                Ok(self.compute_type_definition(uri, &path, &src, &ls, byte_off, line1, col1))
            }
            "textDocument/implementation" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                let (line1, col1) = ls.byte_to_line_col(&src, byte_off as u32);
                Ok(self.compute_implementation(uri, &path, &src, &ls, byte_off, line1, col1))
            }
            "textDocument/references" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                Ok(self.compute_references(uri, &path, &src, &ls, byte_off))
            }
            "textDocument/prepareRename" => {
                let (line0, col0) = extract_position(p)?;
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                self.compute_prepare_rename(&src, &ls, byte_off)
            }
            "textDocument/rename" => {
                let (line0, col0) = extract_position(p)?;
                let new_name = p
                    .get("newName")
                    .and_then(Json::as_str)
                    .ok_or_else(|| (-32602, "missing newName".to_string()))?;
                if !is_valid_ident(new_name) || is_keyword(new_name) {
                    return Err((-32602, format!("invalid identifier `{}`", new_name)));
                }
                let ls = LineStarts::new(&src);
                let byte_off = ls.lsp_to_byte(&src, line0, col0) as usize;
                self.compute_rename(uri, &path, &src, &ls, byte_off, new_name)
            }
            "textDocument/formatting" => {
                let ls = LineStarts::new(&src);
                let formatted = format_caiman_source(&src);
                let (end_line, end_col) = ls.byte_to_lsp(&src, src.len() as u32);
                let edit = jobj(vec![
                    ("range", lsp_range(0, 0, end_line, end_col)),
                    ("newText", Json::Str(formatted)),
                ]);
                Ok(Json::Arr(vec![edit]))
            }
            "textDocument/codeAction" => {
                let start_line0 = p
                    .get("range")
                    .and_then(|r| r.get("start"))
                    .and_then(|s| s.get("line"))
                    .and_then(Json::as_i64)
                    .unwrap_or(0)
                    .max(0) as u32;
                let diags = p
                    .get("context")
                    .and_then(|c| c.get("diagnostics"))
                    .and_then(Json::as_arr)
                    .unwrap_or(&[]);
                Ok(self.compute_code_actions(uri, &src, start_line0 + 1, diags))
            }
            "textDocument/inlayHint" => {
                if !self.inlay_hints_enabled {
                    return Ok(Json::Arr(Vec::new()));
                }
                self.refresh_active_light(uri, &path, &src, true);
                let loaded = self.cache.active.get(uri).and_then(|st| st.loaded.as_deref());
                let hints = lsp_audit::inlay_hints(&src, Some(&path_str), loaded, self.auditor_mode);
                let items: Vec<Json> = hints
                    .into_iter()
                    .map(|h| {
                        jobj(vec![
                            ("position", lsp_pos(h.line0, h.col0)),
                            ("label", Json::Str(h.label)),
                            ("kind", Json::Int(h.kind as i64)),
                            ("tooltip", Json::Str(h.tooltip)),
                        ])
                    })
                    .collect();
                Ok(Json::Arr(items))
            }
            "textDocument/semanticTokens/full" => {
                self.refresh_active_light(uri, &path, &src, true);
                let loaded = self.cache.active.get(uri).and_then(|st| st.loaded.as_deref());
                let toks = lsp_audit::semantic_tokens(&src, Some(&path_str), loaded);
                let encoded: Vec<Json> = lsp_audit::encode_semantic_tokens(&toks)
                    .into_iter()
                    .map(|n| Json::Int(n as i64))
                    .collect();
                Ok(jobj(vec![("data", Json::Arr(encoded))]))
            }
            "textDocument/codeLens" => {
                self.refresh_active_light(uri, &path, &src, true);
                let loaded = self.cache.active.get(uri).and_then(|st| st.loaded.as_deref());
                let lenses = lsp_audit::code_lenses(&src, Some(&path_str), uri, loaded);
                let items: Vec<Json> = lenses
                    .into_iter()
                    .map(|l| {
                        let args: Vec<Json> = l.args_json.into_iter().map(Json::Str).collect();
                        jobj(vec![
                            ("range", lsp_range(l.line0, 0, l.line0, 0)),
                            (
                                "command",
                                jobj(vec![
                                    ("title", Json::Str(l.title)),
                                    ("command", Json::Str(l.command)),
                                    ("arguments", Json::Arr(args)),
                                ]),
                            ),
                        ])
                    })
                    .collect();
                Ok(Json::Arr(items))
            }
            _ => Err((-32601, format!("method not found: {}", method))),
        }
    }

    fn augment_completion_from_cache(
        &self,
        path: &Path,
        src: &str,
        cursor_byte: usize,
        items: &mut Vec<CompleteItem>,
    ) {
        let parsed = ide_ast::parse_for_ide(src, cursor_byte);
        let Some(hole) = parsed.hole else {
            return;
        };
        let key = path.to_string_lossy().to_string();
        let Some(deps) = self.cache.entry_deps.get(&key) else {
            return;
        };
        let existing: BTreeSet<String> = items.iter().map(|i| i.label.clone()).collect();
        match hole.kind {
            IdeHoleKind::Path { ref prefix } => {
                for dep in &deps.deps {
                    let Some(prog) = &dep.prog else { continue };
                    for ed in &prog.enums {
                        if ed.name == *prefix {
                            for (idx, (vname, fields)) in ed.variants.iter().enumerate() {
                                let label = format!("{}::{}", ed.name, vname);
                                if existing.contains(&label) {
                                    continue;
                                }
                                let snippet = if fields.is_empty() {
                                    label.clone()
                                } else {
                                    let args: Vec<String> = fields
                                        .iter()
                                        .enumerate()
                                        .map(|(i, t)| format!("${{{}:{}}}", i + 1, snake_binder(&t.name)))
                                        .collect();
                                    format!("{}({})", label, args.join(", "))
                                };
                                items.push(CompleteItem {
                                    label,
                                    kind: CompleteKind::Variant,
                                    detail: format!("{}::{}", dep.pkg, ed.name),
                                    doc: dep.docs.get(&ed.name).cloned(),
                                    insert_text: snippet,
                                    is_snippet: !fields.is_empty(),
                                    sort_priority: 10 + idx as u32,
                                    replace_span: None,
                                    additional_edits: Vec::new(),
                                    badges: vec![dep.pkg.clone()],
                                });
                            }
                        }
                    }
                    let stem = Path::new(&dep.shown)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    if stem == *prefix || dep.pkg == *prefix {
                        for f in &prog.fns {
                            if f.is_pub && !existing.contains(&f.name) {
                                items.push(CompleteItem {
                                    label: f.name.clone(),
                                    kind: CompleteKind::Symbol,
                                    detail: format_fn_sig(f),
                                    doc: dep.docs.get(&f.name).cloned(),
                                    insert_text: format!("{}($0)", f.name),
                                    is_snippet: true,
                                    sort_priority: 500,
                                    replace_span: None,
                                    additional_edits: Vec::new(),
                                    badges: vec![dep.pkg.clone()],
                                });
                            }
                        }
                    }
                }
            }
            IdeHoleKind::Dot { ref base_expr } => {
                let ls = &parsed.line_starts;
                let (line1, col1) = ls.byte_to_line_col(src, hole.span.start_byte);
                let ty_res = ide_complete::infer_type_at(src, None, line1, Some(col1));
                let raw_ty = ty_res
                    .target_expr_type
                    .or_else(|| {
                        ty_res
                            .items
                            .iter()
                            .find(|i| i.name == *base_expr)
                            .map(|i| i.ty.clone())
                    })
                    .unwrap_or_default();
                let base_ty = strip_mode_and_generic(&raw_ty);
                if base_ty.is_empty() {
                    return;
                }
                for dep in &deps.deps {
                    let Some(prog) = &dep.prog else { continue };
                    let is_opaque = deps
                        .world_template
                        .manifests
                        .iter()
                        .find(|m| m.name == dep.pkg)
                        .is_some_and(|m| m.opaque.contains(&base_ty) || m.aggregates.contains(&base_ty));
                    if !is_opaque {
                        if let Some(sd) = prog.structs.iter().find(|s| s.name == base_ty) {
                            for (idx, (fname, fty)) in sd.fields.iter().enumerate() {
                                if !existing.contains(fname) {
                                    items.push(CompleteItem {
                                        label: fname.clone(),
                                        kind: CompleteKind::Field,
                                        detail: format_type(fty),
                                        doc: None,
                                        insert_text: fname.clone(),
                                        is_snippet: false,
                                        sort_priority: 100 + idx as u32,
                                        replace_span: None,
                                        additional_edits: Vec::new(),
                                        badges: vec![dep.pkg.clone()],
                                    });
                                }
                            }
                        }
                    }
                    // UFCS imported functions taking base_ty
                    for f in &prog.fns {
                        if !f.is_pub || f.impl_method || existing.contains(&f.name) {
                            continue;
                        }
                        let takes_recv = f
                            .params
                            .iter()
                            .any(|p| strip_mode_and_generic(&format_type(&p.ty)) == base_ty);
                        if takes_recv {
                            let call_args: Vec<String> = f
                                .params
                                .iter()
                                .enumerate()
                                .map(|(i, p)| {
                                    if strip_mode_and_generic(&format_type(&p.ty)) == base_ty {
                                        base_expr.clone()
                                    } else {
                                        format!("${{{}:{}}}", i + 1, p.name)
                                    }
                                })
                                .collect();
                            let rewrite = format!("{}({})", f.name, call_args.join(", "));
                            items.push(CompleteItem {
                                label: f.name.clone(),
                                kind: CompleteKind::UfcsFunction,
                                detail: format_fn_sig(f),
                                doc: dep.docs.get(&f.name).cloned(),
                                insert_text: rewrite,
                                is_snippet: true,
                                sort_priority: 400,
                                replace_span: Some((hole.span.start_byte as usize, cursor_byte)),
                                additional_edits: Vec::new(),
                                badges: vec!["UFCS".to_string(), dep.pkg.clone()],
                            });
                        }
                    }
                }
            }
            IdeHoleKind::Field { ref type_name, ref filled_fields } => {
                for dep in &deps.deps {
                    let Some(prog) = &dep.prog else { continue };
                    if let Some(sd) = prog.structs.iter().find(|s| s.name == *type_name) {
                        for (idx, (fname, fty)) in sd.fields.iter().enumerate() {
                            if !filled_fields.contains(fname) && !existing.contains(fname) {
                                items.push(CompleteItem {
                                    label: fname.clone(),
                                    kind: CompleteKind::Field,
                                    detail: format_type(fty),
                                    doc: None,
                                    insert_text: format!("{}: $0", fname),
                                    is_snippet: true,
                                    sort_priority: 10 + idx as u32,
                                    replace_span: None,
                                    additional_edits: Vec::new(),
                                    badges: vec![dep.pkg.clone()],
                                });
                            }
                        }
                    }
                }
            }
            IdeHoleKind::Variant { .. } => {}
        }
    }

    fn compute_hover(
        &mut self,
        path: &Path,
        path_str: &str,
        src: &str,
        ls: &LineStarts,
        byte_off: usize,
        line1: u32,
        col1: u16,
    ) -> Json {
        let Some((ident, id_span)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Json::Null;
        };
        let has_deps = Self::has_imports_or_manifest(src, path);
        let ty_info = ide_complete::infer_type_at(
            src,
            if has_deps { None } else { Some(path_str) },
            line1,
            Some(col1),
        );
        let parsed = ide_ast::parse_for_ide(src, byte_off);
        let local_docs = extract_doc_comments(src);

        let mut parts: Vec<String> = Vec::new();
        // 1. Check local binding / target expression type (STRICT PII GUARD: never echo literal values).
        if let Some(loc) = ty_info.items.iter().find(|i| i.name == ident) {
            let mode_prefix = loc
                .mode
                .as_deref()
                .map_or_else(String::new, |m| format!("{} ", m));
            let mut sig = format!("```caiman\nlet {}: {}{}\n```", ident, mode_prefix, loc.ty);
            if loc.is_mutable_var {
                sig = format!("```caiman\nvar {}: {}{}\n```", ident, mode_prefix, loc.ty);
            }
            parts.push(sig);
            if loc.is_classified || loc.ty.contains("Classified") {
                parts.push("**PII**: `Classified` value (raw contents redacted)".to_string());
            }
            if loc.is_resource {
                parts.push("**Linear resource**: must be closed on every path (`with` or `.close()`)".to_string());
            }
        }

        // 2. Check top-level items in active AST & cached deps.
        let mut found_decl = false;
        if let Some(prog) = &parsed.prog {
            found_decl = self.append_decl_hover(prog, &ident, &local_docs, &mut parts);
        }
        if !found_decl && has_deps {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                for dep in &deps.deps {
                    if let Some(prog) = &dep.prog {
                        if self.append_decl_hover(prog, &ident, &dep.docs, &mut parts) {
                            break;
                        }
                    }
                }
            }
        }

        // 3. Builtin effects fallback.
        if parts.is_empty() {
            if let Some(effs) = crate::checker::builtin_effects(&ident) {
                let eff_txt = if effs.is_empty() {
                    "pure".to_string()
                } else {
                    format!("with {}", effs.join(", "))
                };
                parts.push(format!("```caiman\nbuiltin fn {}(...) {}\n```", ident, eff_txt));
            }
        }

        if parts.is_empty() {
            if let Some(t) = ty_info.target_expr_type {
                parts.push(format!("```caiman\n{}: {}\n```", ident, t));
            } else {
                return Json::Null;
            }
        }

        jobj(vec![
            (
                "contents",
                jobj(vec![
                    ("kind", Json::Str("markdown".to_string())),
                    ("value", Json::Str(parts.join("\n\n"))),
                ]),
            ),
            ("range", span_to_lsp_range(src, ls, id_span)),
        ])
    }

    fn append_decl_hover(
        &self,
        prog: &Program,
        ident: &str,
        docs: &HashMap<String, String>,
        parts: &mut Vec<String>,
    ) -> bool {
        if let Some(f) = prog.fns.iter().find(|f| f.name == ident) {
            parts.push(format!("```caiman\n{}\n```", format_fn_sig(f)));
            if let Some(d) = docs.get(ident) {
                parts.push(d.clone());
            }
            let ex_count: usize = prog
                .examples
                .iter()
                .filter(|e| e.func == ident)
                .map(|e| e.rows.len())
                .sum();
            if ex_count > 0 {
                parts.push(format!("Examples: {} row(s)", ex_count));
            }
            return true;
        }
        if let Some(s) = prog.structs.iter().find(|s| s.name == ident) {
            let kind = if s.resource {
                "resource type"
            } else if s.unique {
                "unique type"
            } else {
                "struct"
            };
            let fields: Vec<String> = s
                .fields
                .iter()
                .map(|(n, t)| format!("    {}: {}", n, format_type(t)))
                .collect();
            parts.push(format!("```caiman\n{} {} {{\n{}\n}}\n```", kind, s.name, fields.join(",\n")));
            if let Some(d) = docs.get(ident) {
                parts.push(d.clone());
            }
            return true;
        }
        if let Some(e) = prog.enums.iter().find(|e| e.name == ident) {
            let vars: Vec<String> = e
                .variants
                .iter()
                .map(|(vn, ts)| {
                    if ts.is_empty() {
                        format!("    {}", vn)
                    } else {
                        let args: Vec<String> = ts.iter().map(format_type).collect();
                        format!("    {}({})", vn, args.join(", "))
                    }
                })
                .collect();
            parts.push(format!("```caiman\nenum {} {{\n{}\n}}\n```", e.name, vars.join(",\n")));
            if let Some(d) = docs.get(ident) {
                parts.push(d.clone());
            }
            return true;
        }
        if let Some(tr) = prog.traits.iter().find(|t| t.name == ident) {
            let prefix = if tr.sealed { "sealed trait" } else { "trait" };
            parts.push(format!("```caiman\n{} {}\n```", prefix, tr.name));
            if let Some(d) = docs.get(ident) {
                parts.push(d.clone());
            }
            return true;
        }
        false
    }

    fn compute_signature_help(&mut self, path: &Path, src: &str, byte_off: usize) -> Json {
        let Some((callee, active_param)) = find_enclosing_call(src, byte_off) else {
            return Json::Null;
        };
        let parsed = ide_ast::parse_for_ide(src, byte_off);
        let mut target_fn: Option<FnDef> = parsed
            .prog
            .as_ref()
            .and_then(|p| p.fns.iter().find(|f| f.name == callee).cloned());
        if target_fn.is_none() && Self::has_imports_or_manifest(src, path) {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                for dep in &deps.deps {
                    if let Some(f) = dep.prog.as_ref().and_then(|p| p.fns.iter().find(|f| f.name == callee)) {
                        target_fn = Some(f.clone());
                        break;
                    }
                }
            }
        }
        let Some(f) = target_fn else {
            return Json::Null;
        };
        let sig_label = format_fn_sig(&f);
        let params: Vec<Json> = f
            .params
            .iter()
            .map(|p| jobj(vec![("label", Json::Str(format!("{}: {}", p.name, format_type(&p.ty))))]))
            .collect();
        let active_idx = active_param.min(f.params.len().saturating_sub(1));
        jobj(vec![
            (
                "signatures",
                Json::Arr(vec![jobj(vec![
                    ("label", Json::Str(sig_label)),
                    ("parameters", Json::Arr(params)),
                ])]),
            ),
            ("activeSignature", Json::Int(0)),
            ("activeParameter", Json::Int(active_idx as i64)),
        ])
    }

    fn compute_definition(
        &mut self,
        uri: &str,
        path: &Path,
        src: &str,
        ls: &LineStarts,
        byte_off: usize,
    ) -> Json {
        let Some((ident, _)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Json::Arr(Vec::new());
        };
        let mut locs = Vec::new();
        // Local binding inside enclosing function
        let spans = ide_ast::index_ast_spans(src);
        if let Some(encl) = enclosing_fn_span(&spans, byte_off as u32) {
            let fn_slice = &src[encl.span.start_byte as usize..encl.span.end_byte as usize];
            if let Some(local_pos) = find_local_decl_byte(fn_slice, &ident) {
                let abs = encl.span.start_byte + local_pos as u32;
                let (l, c) = ls.byte_to_lsp(src, abs);
                let (el, ec) = ls.byte_to_lsp(src, abs + ident.len() as u32);
                locs.push(jobj(vec![
                    ("uri", Json::Str(uri.to_string())),
                    ("range", lsp_range(l, c, el, ec)),
                ]));
                return Json::Arr(locs);
            }
        }
        // Top-level declaration in active file
        for sp in &spans {
            if matches!(sp.kind, "fn" | "struct" | "enum" | "trait" | "static" | "registry") && sp.name == ident {
                locs.push(jobj(vec![
                    ("uri", Json::Str(uri.to_string())),
                    ("range", span_to_lsp_range(src, ls, sp.span)),
                ]));
            }
        }
        // Imported files in workspace
        if locs.is_empty() && Self::has_imports_or_manifest(src, path) {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                for f in deps.world_template.files.iter().skip(1) {
                    let dep_path = Path::new(&f.path);
                    if !dep_path.starts_with(&self.root_canon) {
                        continue;
                    }
                    let dep_uri = path_to_uri(dep_path);
                    if let Some(dep_cached) = self.cache.dep_files.get(&f.path) {
                        let dep_ls = LineStarts::new(&dep_cached.raw_text);
                        for sp in ide_ast::index_ast_spans(&dep_cached.raw_text) {
                            if matches!(sp.kind, "fn" | "struct" | "enum" | "trait" | "static" | "registry")
                                && sp.name == ident
                            {
                                locs.push(jobj(vec![
                                    ("uri", Json::Str(dep_uri.clone())),
                                    ("range", span_to_lsp_range(&dep_cached.raw_text, &dep_ls, sp.span)),
                                ]));
                            }
                        }
                    }
                }
            }
        }
        Json::Arr(locs)
    }

    fn compute_type_definition(
        &mut self,
        uri: &str,
        path: &Path,
        src: &str,
        ls: &LineStarts,
        byte_off: usize,
        line1: u32,
        col1: u16,
    ) -> Json {
        let Some((ident, _)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Json::Arr(Vec::new());
        };
        let has_deps = Self::has_imports_or_manifest(src, path);
        let ty_info = ide_complete::infer_type_at(src, None, line1, Some(col1));
        let raw_ty = ty_info
            .target_expr_type
            .or_else(|| {
                ty_info
                    .items
                    .iter()
                    .find(|i| i.name == ident)
                    .map(|i| i.ty.clone())
            })
            .unwrap_or(ident);
        let type_name = strip_mode_and_generic(&raw_ty);
        if type_name.is_empty() {
            return Json::Arr(Vec::new());
        }
        let mut locs = Vec::new();
        for sp in ide_ast::index_ast_spans(src) {
            if matches!(sp.kind, "struct" | "enum" | "trait") && sp.name == type_name {
                locs.push(jobj(vec![
                    ("uri", Json::Str(uri.to_string())),
                    ("range", span_to_lsp_range(src, ls, sp.span)),
                ]));
            }
        }
        if locs.is_empty() && has_deps {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                for f in deps.world_template.files.iter().skip(1) {
                    let dep_path = Path::new(&f.path);
                    if !dep_path.starts_with(&self.root_canon) {
                        continue;
                    }
                    let dep_uri = path_to_uri(dep_path);
                    if let Some(dep_cached) = self.cache.dep_files.get(&f.path) {
                        let dep_ls = LineStarts::new(&dep_cached.raw_text);
                        for sp in ide_ast::index_ast_spans(&dep_cached.raw_text) {
                            if matches!(sp.kind, "struct" | "enum" | "trait") && sp.name == type_name {
                                locs.push(jobj(vec![
                                    ("uri", Json::Str(dep_uri.clone())),
                                    ("range", span_to_lsp_range(&dep_cached.raw_text, &dep_ls, sp.span)),
                                ]));
                            }
                        }
                    }
                }
            }
        }
        Json::Arr(locs)
    }

    fn compute_implementation(
        &mut self,
        uri: &str,
        path: &Path,
        src: &str,
        ls: &LineStarts,
        byte_off: usize,
        line1: u32,
        col1: u16,
    ) -> Json {
        let Some((ident, _)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Json::Arr(Vec::new());
        };
        let parsed = ide_ast::parse_for_ide(src, byte_off);
        let ty_info = ide_complete::infer_type_at(src, None, line1, Some(col1));

        let mut trait_name = String::new();
        let mut method_name: Option<String> = None;

        // Check if cursor is on `dyn Trait` or a trait name or a trait method
        if let Some(prog) = &parsed.prog {
            if prog.traits.iter().any(|t| t.name == ident) {
                trait_name = ident.clone();
            } else {
                for t in &prog.traits {
                    if t.methods.iter().any(|m| m.name == ident) {
                        trait_name = t.name.clone();
                        method_name = Some(ident.clone());
                        break;
                    }
                }
            }
        }
        if trait_name.is_empty() {
            if let Some(loc) = ty_info.items.iter().find(|i| i.name == ident) {
                let t = strip_mode_and_generic(&loc.ty);
                if let Some(stripped) = t.strip_prefix("dyn ") {
                    trait_name = stripped.trim().to_string();
                } else {
                    trait_name = t;
                }
            } else if let Some(t) = ty_info.target_expr_type {
                let clean = strip_mode_and_generic(&t);
                trait_name = clean.strip_prefix("dyn ").unwrap_or(&clean).trim().to_string();
            }
        }

        let mut locs = Vec::new();
        let mut collect_from_prog = |file_uri: &str, file_src: &str, file_ls: &LineStarts, prog: &Program, base_offset: usize| {
            for ti in &prog.trait_impls {
                if !trait_name.is_empty() && ti.trait_name != trait_name {
                    continue;
                }
                if trait_name.is_empty() {
                    if !ti.methods.contains(&ident) && ti.trait_name != ident {
                        continue;
                    }
                }
                let line_in_file = ti.line.saturating_sub(base_offset).max(1) as u32;
                if let Some(mname) = &method_name {
                    let impl_fn_name = format!("{}::{}[{}]", ti.trait_name, mname, ti.type_name);
                    if let Some(f) = prog.fns.iter().find(|f| f.name == impl_fn_name) {
                        let fl = f.line.saturating_sub(base_offset).max(1) as u32;
                        let sp = file_ls.line_span(file_src, fl);
                        locs.push(jobj(vec![
                            ("uri", Json::Str(file_uri.to_string())),
                            ("range", span_to_lsp_range(file_src, file_ls, sp)),
                        ]));
                        continue;
                    }
                }
                let sp = file_ls.line_span(file_src, line_in_file);
                locs.push(jobj(vec![
                    ("uri", Json::Str(file_uri.to_string())),
                    ("range", span_to_lsp_range(file_src, file_ls, sp)),
                ]));
            }
        };

        if let Some(prog) = &parsed.prog {
            collect_from_prog(uri, src, ls, prog, 0);
        }
        if Self::has_imports_or_manifest(src, path) {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                for f in deps.world_template.files.iter().skip(1) {
                    let dep_path = Path::new(&f.path);
                    if !dep_path.starts_with(&self.root_canon) {
                        continue;
                    }
                    let dep_uri = path_to_uri(dep_path);
                    if let Some(dep_cached) = self.cache.dep_files.get(&f.path) {
                        if let Some(prog) = &dep_cached.prog {
                            let dep_ls = LineStarts::new(&dep_cached.raw_text);
                            collect_from_prog(&dep_uri, &dep_cached.raw_text, &dep_ls, prog, f.base);
                        }
                    }
                }
            }
        }
        Json::Arr(locs)
    }

    fn compute_references(
        &mut self,
        uri: &str,
        path: &Path,
        src: &str,
        ls: &LineStarts,
        byte_off: usize,
    ) -> Json {
        let Some((ident, _)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Json::Arr(Vec::new());
        };
        let mut locs = Vec::new();
        let spans = ide_ast::index_ast_spans(src);
        let is_local = enclosing_fn_span(&spans, byte_off as u32)
            .and_then(|encl| {
                let fn_slice = &src[encl.span.start_byte as usize..encl.span.end_byte as usize];
                find_local_decl_byte(fn_slice, &ident).map(|_| encl.span)
            });

        if let Some(fn_span) = is_local {
            let slice = &src[fn_span.start_byte as usize..fn_span.end_byte as usize];
            for (rel_s, rel_e) in find_ident_occurrences(slice, &ident) {
                let sp = ls.span_of(src, fn_span.start_byte + rel_s as u32, fn_span.start_byte + rel_e as u32);
                locs.push(jobj(vec![
                    ("uri", Json::Str(uri.to_string())),
                    ("range", span_to_lsp_range(src, ls, sp)),
                ]));
            }
            return Json::Arr(locs);
        }

        for (s, e) in find_ident_occurrences(src, &ident) {
            let sp = ls.span_of(src, s as u32, e as u32);
            locs.push(jobj(vec![
                ("uri", Json::Str(uri.to_string())),
                ("range", span_to_lsp_range(src, ls, sp)),
            ]));
        }
        if Self::has_imports_or_manifest(src, path) {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                for f in deps.world_template.files.iter().skip(1) {
                    let dep_path = Path::new(&f.path);
                    if !dep_path.starts_with(&self.root_canon) {
                        continue;
                    }
                    let dep_uri = path_to_uri(dep_path);
                    let dep_text = self
                        .docs
                        .get(&dep_uri)
                        .cloned()
                        .or_else(|| self.cache.dep_files.get(&f.path).map(|d| d.raw_text.clone()))
                        .unwrap_or_default();
                    let dep_ls = LineStarts::new(&dep_text);
                    for (s, e) in find_ident_occurrences(&dep_text, &ident) {
                        let sp = dep_ls.span_of(&dep_text, s as u32, e as u32);
                        locs.push(jobj(vec![
                            ("uri", Json::Str(dep_uri.clone())),
                            ("range", span_to_lsp_range(&dep_text, &dep_ls, sp)),
                        ]));
                    }
                }
            }
        }
        Json::Arr(locs)
    }

    fn compute_prepare_rename(&self, src: &str, ls: &LineStarts, byte_off: usize) -> Result<Json, (i64, String)> {
        let Some((ident, id_span)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Err((-32602, "no renameable symbol at cursor".to_string()));
        };
        if is_keyword(&ident) || crate::checker::is_builtin_name(&ident) {
            return Err((-32602, format!("cannot rename built-in or keyword `{}`", ident)));
        }
        Ok(jobj(vec![
            ("range", span_to_lsp_range(src, ls, id_span)),
            ("placeholder", Json::Str(ident)),
        ]))
    }

    fn compute_rename(
        &mut self,
        uri: &str,
        path: &Path,
        src: &str,
        ls: &LineStarts,
        byte_off: usize,
        new_name: &str,
    ) -> Result<Json, (i64, String)> {
        let Some((ident, _)) = ide_ast::ident_at_byte(src, byte_off) else {
            return Err((-32602, "no renameable symbol at cursor".to_string()));
        };
        if is_keyword(&ident) || crate::checker::is_builtin_name(&ident) {
            return Err((-32602, format!("cannot rename built-in or keyword `{}`", ident)));
        }

        let mut changes: BTreeMap<String, Json> = BTreeMap::new();
        let spans = ide_ast::index_ast_spans(src);
        let is_local = enclosing_fn_span(&spans, byte_off as u32).and_then(|encl| {
            let fn_slice = &src[encl.span.start_byte as usize..encl.span.end_byte as usize];
            find_local_decl_byte(fn_slice, &ident).map(|_| encl.span)
        });

        if let Some(fn_span) = is_local {
            let slice = &src[fn_span.start_byte as usize..fn_span.end_byte as usize];
            let edits: Vec<Json> = find_ident_occurrences(slice, &ident)
                .into_iter()
                .map(|(rs, re)| {
                    let sp = ls.span_of(src, fn_span.start_byte + rs as u32, fn_span.start_byte + re as u32);
                    jobj(vec![
                        ("range", span_to_lsp_range(src, ls, sp)),
                        ("newText", Json::Str(new_name.to_string())),
                    ])
                })
                .collect();
            changes.insert(uri.to_string(), Json::Arr(edits));
            return Ok(jobj(vec![("changes", Json::Obj(changes))]));
        }

        // Package-safe rename: check whether `ident` is `pub` in the active file.
        let parsed = ide_ast::parse_for_ide(src, byte_off);
        let is_pub_in_active = parsed
            .prog
            .as_ref()
            .and_then(|p| p.fns.iter().find(|f| f.name == ident))
            .is_some_and(|f| f.is_pub);

        let local_edits: Vec<Json> = find_ident_occurrences(src, &ident)
            .into_iter()
            .map(|(s, e)| {
                let sp = ls.span_of(src, s as u32, e as u32);
                jobj(vec![
                    ("range", span_to_lsp_range(src, ls, sp)),
                    ("newText", Json::Str(new_name.to_string())),
                ])
            })
            .collect();
        changes.insert(uri.to_string(), Json::Arr(local_edits));

        if is_pub_in_active && Self::has_imports_or_manifest(src, path) {
            if let Some(deps) = self.ensure_deps_cached(path, src) {
                let active_pkg = deps
                    .world_template
                    .files
                    .first()
                    .map_or("main", |f| f.pkg.as_str())
                    .to_string();
                for f in deps.world_template.files.iter().skip(1) {
                    // Only touch files in the same package (or those importing the active package)
                    if f.pkg != active_pkg {
                        continue;
                    }
                    let dep_path = Path::new(&f.path);
                    if !dep_path.starts_with(&self.root_canon) {
                        continue;
                    }
                    let dep_uri = path_to_uri(dep_path);
                    let dep_text = self
                        .docs
                        .get(&dep_uri)
                        .cloned()
                        .or_else(|| self.cache.dep_files.get(&f.path).map(|d| d.raw_text.clone()))
                        .unwrap_or_default();
                    let dep_ls = LineStarts::new(&dep_text);
                    let edits: Vec<Json> = find_ident_occurrences(&dep_text, &ident)
                        .into_iter()
                        .map(|(s, e)| {
                            let sp = dep_ls.span_of(&dep_text, s as u32, e as u32);
                            jobj(vec![
                                ("range", span_to_lsp_range(&dep_text, &dep_ls, sp)),
                                ("newText", Json::Str(new_name.to_string())),
                            ])
                        })
                        .collect();
                    if !edits.is_empty() {
                        changes.insert(dep_uri, Json::Arr(edits));
                    }
                }
            }
        }

        Ok(jobj(vec![("changes", Json::Obj(changes))]))
    }

    fn compute_code_actions(&self, uri: &str, src: &str, cursor_line1: u32, diags: &[Json]) -> Json {
        let ls = LineStarts::new(src);
        let mut actions: Vec<Json> = Vec::new();
        let mut seen_titles = BTreeSet::new();

        let make_action = |title: &str, edits: Vec<Json>| -> Json {
            let mut changes = BTreeMap::new();
            changes.insert(uri.to_string(), Json::Arr(edits));
            jobj(vec![
                ("title", Json::Str(title.to_string())),
                ("kind", Json::Str("quickfix".to_string())),
                ("edit", jobj(vec![("changes", Json::Obj(changes))])),
            ])
        };

        let mut target_lines = BTreeSet::new();
        target_lines.insert(cursor_line1 as usize);

        for d in diags {
            let code = d.get("code").and_then(Json::as_str).unwrap_or("");
            let msg = d.get("message").and_then(Json::as_str).unwrap_or("");
            let line1 = d
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(Json::as_i64)
                .map_or(cursor_line1 as usize, |l| (l.max(0) + 1) as usize);
            target_lines.insert(line1);

            if code == "E1407" || code == "E0506" || msg.contains("non-exhaustive `match`") {
                if let Ok(patches) = fix_snippets::plan_fill_match(src, Some(line1)) {
                    if !patches.is_empty() && seen_titles.insert("Fill remaining match arms".to_string()) {
                        let edits = patches.iter().map(|p| patch_to_text_edit(src, &ls, p)).collect();
                        actions.push(make_action("Fill remaining match arms", edits));
                    }
                }
            }

            if (code == "E1403" || msg.contains("missing field")) && seen_titles.insert("Fill missing struct fields".to_string()) {
                if let Ok(patches) = fix_snippets::plan_fill_struct(src, Some(line1)) {
                    if !patches.is_empty() {
                        let edits = patches.iter().map(|p| patch_to_text_edit(src, &ls, p)).collect();
                        actions.push(make_action("Fill missing struct fields", edits));
                    }
                }
            }

            if code == "E0301" || msg.contains("undeclared effect") {
                if let Some(patch) = plan_add_missing_effect(src, line1, msg) {
                    let title = format!("Add missing {}", patch.1);
                    if seen_titles.insert(title.clone()) {
                        actions.push(make_action(&title, vec![patch_to_text_edit(src, &ls, &patch.0)]));
                    }
                }
            }

            if code == "E0107" || msg.contains("dropped without being closed") {
                if let Some(patches) = plan_wrap_with_resource_scope(src, line1) {
                    if seen_titles.insert("Wrap in with resource scope".to_string()) {
                        let edits = patches.iter().map(|p| patch_to_text_edit(src, &ls, p)).collect();
                        actions.push(make_action("Wrap in with resource scope", edits));
                    }
                }
            }

            if matches!(code, "E0118" | "E0112" | "E0113")
                || msg.contains("is `let`, not `var`")
                || msg.contains("mutating")
            {
                if let Some(patch) = plan_promote_let_to_var(src, line1, msg) {
                    if seen_titles.insert("Promote let -> var".to_string()) {
                        actions.push(make_action(
                            "Promote let -> var",
                            vec![patch_to_text_edit(src, &ls, &patch)],
                        ));
                    }
                }
            }
        }

        // Also offer structural fills at cursor even if diagnostic wasn't passed in context
        for l in target_lines {
            if !seen_titles.contains("Fill remaining match arms") {
                if let Ok(patches) = fix_snippets::plan_fill_match(src, Some(l)) {
                    if !patches.is_empty() && seen_titles.insert("Fill remaining match arms".to_string()) {
                        let edits = patches.iter().map(|p| patch_to_text_edit(src, &ls, p)).collect();
                        actions.push(make_action("Fill remaining match arms", edits));
                    }
                }
            }
            if !seen_titles.contains("Fill missing struct fields") {
                if let Ok(patches) = fix_snippets::plan_fill_struct(src, Some(l)) {
                    if !patches.is_empty() && seen_titles.insert("Fill missing struct fields".to_string()) {
                        let edits = patches.iter().map(|p| patch_to_text_edit(src, &ls, p)).collect();
                        actions.push(make_action("Fill missing struct fields", edits));
                    }
                }
            }
        }

        Json::Arr(actions)
    }
}

// ---------- Code Action Planners ----------

fn plan_add_missing_effect(src: &str, err_line1: usize, msg: &str) -> Option<(TextEditPatch, String)> {
    // Extract effect name from message, e.g. "effect `Net`" or "uses `Disk`"
    let mut effects: Vec<String> = Vec::new();
    for eff in ["Net", "Disk", "Clock", "Rand", "Suspend", "Spawn"] {
        if msg.contains(&format!("`{}`", eff)) || msg.contains(&format!(" {} ", eff)) {
            effects.push(eff.to_string());
        }
    }
    if let Some(pos) = msg.find("Foreign[") {
        if let Some(end) = msg[pos..].find(']') {
            effects.push(msg[pos..=pos + end].to_string());
        }
    }
    if effects.is_empty() {
        return None;
    }

    let parsed = ide_ast::parse_for_ide(src, src.len());
    let prog = parsed.prog.as_ref()?;
    let fn_def = prog
        .fns
        .iter()
        .filter(|f| f.line <= err_line1)
        .max_by_key(|f| f.line)?;

    let ls = LineStarts::new(src);
    let fn_start_byte = ls.line_col_to_byte(src, fn_def.line as u32, 1) as usize;
    let rest = &src[fn_start_byte..];
    let brace_rel = find_fn_open_brace(rest)?;
    let header = &rest[..brace_rel];
    let eff_joined = effects.join(", ");

    if let Some(with_pos) = find_word_outside_parens(header, "with") {
        let after_with = &header[with_pos + 4..];
        let trimmed_end = header.trim_end().len();
        let needs_comma = !after_with.trim().is_empty() && !header[..trimmed_end].ends_with(',');
        let insert = if needs_comma {
            format!(", {}", eff_joined)
        } else {
            format!(" {}", eff_joined)
        };
        let insert_at = fn_start_byte + trimmed_end;
        Some((
            TextEditPatch {
                start_byte: insert_at,
                end_byte: insert_at,
                new_text: insert,
            },
            format!("with {}", eff_joined),
        ))
    } else {
        let insert_at = fn_start_byte + header.trim_end().len();
        Some((
            TextEditPatch {
                start_byte: insert_at,
                end_byte: insert_at,
                new_text: format!(" with {}", eff_joined),
            },
            format!("with {}", eff_joined),
        ))
    }
}

fn find_fn_open_brace(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' if paren == 0 && bracket == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn find_word_outside_parens(s: &str, word: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let wb = word.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            _ if paren == 0 && bracket == 0 && bytes[i..].starts_with(wb) => {
                let left_ok = i == 0 || !is_id(bytes[i - 1]);
                let right_ok = i + wb.len() == bytes.len() || !is_id(bytes[i + wb.len()]);
                if left_ok && right_ok {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn plan_wrap_with_resource_scope(src: &str, err_line1: usize) -> Option<Vec<TextEditPatch>> {
    let ls = LineStarts::new(src);
    let lines: Vec<&str> = src.lines().collect();
    // Search err_line1 and preceding lines in enclosing fn for `let <name> = <expr>;`
    let search_start = err_line1.min(lines.len());
    let mut target_line1 = None;
    for l1 in (1..=search_start).rev() {
        let trimmed = lines[l1 - 1].trim();
        if trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ") {
            break;
        }
        if trimmed.starts_with("let ") && trimmed.contains('=') && trimmed.ends_with(';') {
            target_line1 = Some(l1);
            break;
        }
    }
    let l1 = target_line1?;
    let line_str = lines[l1 - 1];
    let indent_len = line_str.len() - line_str.trim_start().len();
    let indent = &line_str[..indent_len];
    let trimmed = line_str.trim();
    let after_let = trimmed.strip_prefix("let ")?.trim();
    let (lhs, rhs) = after_let.split_once('=')?;
    let var_name = lhs.split(':').next()?.trim();
    let expr_str = rhs.trim().trim_end_matches(';').trim();

    let line_sp = ls.line_span(src, l1 as u32);
    // Find closing brace of enclosing block starting after line_sp.end_byte
    let close_brace_byte = find_enclosing_close_brace(src, line_sp.end_byte as usize)?;
    let replacement = format!("{}with {} = {} {{", indent, var_name, expr_str);
    Some(vec![
        TextEditPatch {
            start_byte: line_sp.start_byte as usize,
            end_byte: line_sp.end_byte as usize,
            new_text: replacement,
        },
        TextEditPatch {
            start_byte: close_brace_byte,
            end_byte: close_brace_byte,
            new_text: format!("{}}}\n", indent),
        },
    ])
}

fn find_enclosing_close_brace(src: &str, from_byte: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = from_byte;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            if depth == 0 {
                // Insert before indentation of closing brace line if on same line, else at i
                let line_start = src[..i].rfind('\n').map_or(0, |p| p + 1);
                return Some(line_start);
            }
            depth -= 1;
        }
        i += 1;
    }
    None
}

fn plan_promote_let_to_var(src: &str, err_line1: usize, msg: &str) -> Option<TextEditPatch> {
    let ls = LineStarts::new(src);
    let lines: Vec<&str> = src.lines().collect();
    let target_name = msg
        .split('`')
        .nth(1)
        .filter(|s| is_valid_ident(s) && *s != "let" && *s != "var")
        .map(str::to_string);

    let max_l = err_line1.min(lines.len());
    for l1 in (1..=max_l).rev() {
        let line_str = lines[l1 - 1];
        let trimmed = line_str.trim();
        if trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ") {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("let ") {
            let lhs_name = rest
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            if target_name.as_deref().is_none_or(|t| t == lhs_name) {
                let sp = ls.line_span(src, l1 as u32);
                let indent_len = line_str.len() - line_str.trim_start().len();
                let let_byte = sp.start_byte as usize + indent_len;
                return Some(TextEditPatch {
                    start_byte: let_byte,
                    end_byte: let_byte + 3,
                    new_text: "var".to_string(),
                });
            }
        }
    }
    None
}

// ---------- Helpers ----------

fn run_front_end_checks_in_mem(prog: Program, typed: Option<&pkg::TypedCtx>) -> Result<(), Vec<String>> {
    let mut p = prog;
    crate::patlower::run(&mut p)?;
    crate::types::resolve_param_variants(&mut p);
    crate::types::normalise_modes(&mut p)?;
    let each_errs = crate::each::check(&p);
    if !each_errs.is_empty() {
        return Err(each_errs);
    }
    crate::mono::lower_registries(&mut p)?;
    crate::mono::insert_coercions(&mut p);
    let report = crate::checker::check(&p);
    if !report.errors.is_empty() {
        return Err(crate::patlower::explain(report.errors));
    }
    let (type_errs, _lint, _rets, facts) = crate::types::check_infer_facts(&p, &report.inferred);
    if let Some(ctx) = typed.filter(|c| c.active()) {
        let errs = pkg::typed_checks(ctx, &facts);
        if !type_errs.is_empty() {
            let opaque_errs: Vec<String> = errs.into_iter().filter(|e| e.starts_with("error[E0706]")).collect();
            if !opaque_errs.is_empty() {
                return Err(opaque_errs);
            }
            return Err(crate::patlower::explain(type_errs));
        }
        if !errs.is_empty() {
            return Err(errs);
        }
    } else if !type_errs.is_empty() {
        return Err(crate::patlower::explain(type_errs));
    }
    Ok(())
}

fn join_programs(parts: Vec<Program>) -> Program {
    let mut out = Program {
        fns: Vec::new(),
        impls: Vec::new(),
        converts: Vec::new(),
        traits: Vec::new(),
        trait_impls: Vec::new(),
        structs: Vec::new(),
        enums: Vec::new(),
        statics: Vec::new(),
        tests: Vec::new(),
        examples: Vec::new(),
        benches: Vec::new(),
        registries: Vec::new(),
        imported_from: 0,
    };
    for p in parts {
        out.fns.extend(p.fns);
        out.impls.extend(p.impls);
        out.converts.extend(p.converts);
        out.traits.extend(p.traits);
        out.trait_impls.extend(p.trait_impls);
        out.structs.extend(p.structs);
        out.enums.extend(p.enums);
        out.statics.extend(p.statics);
        out.tests.extend(p.tests);
        out.examples.extend(p.examples);
        out.benches.extend(p.benches);
        out.registries.extend(p.registries);
    }
    out
}

fn split_diag_blocks(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in raw.lines() {
        if l.starts_with("error") || l.starts_with("warning") || out.is_empty() {
            out.push(l.to_string());
        } else if let Some(last) = out.last_mut() {
            last.push('\n');
            last.push_str(l);
        }
    }
    out
}

fn extract_position(p: &Json) -> Result<(u32, u32), (i64, String)> {
    let pos = p
        .get("position")
        .ok_or_else(|| (-32602, "missing position".to_string()))?;
    let line = pos
        .get("line")
        .and_then(Json::as_i64)
        .ok_or_else(|| (-32602, "missing position.line".to_string()))?
        .max(0) as u32;
    let ch = pos
        .get("character")
        .and_then(Json::as_i64)
        .ok_or_else(|| (-32602, "missing position.character".to_string()))?
        .max(0) as u32;
    Ok((line, ch))
}

fn complete_item_to_lsp(src: &str, ls: &LineStarts, item: &CompleteItem) -> Json {
    let kind_num = match item.kind {
        CompleteKind::LinearAction | CompleteKind::Method => 2, // Method
        CompleteKind::Variant => 20,                            // EnumMember
        CompleteKind::Field => 5,                               // Field
        CompleteKind::UfcsFunction => 3,                        // Function
        CompleteKind::BatchAction => 15,                        // Snippet
        CompleteKind::Symbol => 6,                              // Variable
    };
    let sort_text = format!("{:05}_{}", item.sort_priority, item.label);
    let mut pairs = vec![
        ("label", Json::Str(item.label.clone())),
        ("kind", Json::Int(kind_num)),
        ("detail", Json::Str(item.detail.clone())),
        ("sortText", Json::Str(sort_text)),
        (
            "insertTextFormat",
            Json::Int(if item.is_snippet { 2 } else { 1 }),
        ),
    ];
    if let Some(doc) = &item.doc {
        pairs.push(("documentation", Json::Str(doc.clone())));
    }
    if let Some((s, e)) = item.replace_span {
        let (sl, sc) = ls.byte_to_lsp(src, s as u32);
        let (el, ec) = ls.byte_to_lsp(src, e as u32);
        pairs.push((
            "textEdit",
            jobj(vec![
                ("range", lsp_range(sl, sc, el, ec)),
                ("newText", Json::Str(item.insert_text.clone())),
            ]),
        ));
    } else {
        pairs.push(("insertText", Json::Str(item.insert_text.clone())));
    }
    if !item.additional_edits.is_empty() {
        let edits: Vec<Json> = item
            .additional_edits
            .iter()
            .map(|p| patch_to_text_edit(src, ls, p))
            .collect();
        pairs.push(("additionalTextEdits", Json::Arr(edits)));
    }
    if !item.badges.is_empty() {
        pairs.push((
            "labelDetails",
            jobj(vec![("description", Json::Str(item.badges.join(" | ")))]),
        ));
    }
    jobj(pairs)
}

fn format_type(t: &Type) -> String {
    if t.args.is_empty() {
        t.name.clone()
    } else if matches!(t.name.as_str(), "borrow" | "unique" | "var") && t.args.len() == 1 {
        format!("{} {}", t.name, format_type(&t.args[0]))
    } else {
        let args: Vec<String> = t.args.iter().map(format_type).collect();
        format!("{}[{}]", t.name, args.join(", "))
    }
}

fn format_fn_sig(f: &FnDef) -> String {
    let pub_kw = if f.is_pub { "pub " } else { "" };
    let params: Vec<String> = f
        .params
        .iter()
        .map(|p| format!("{}: {}", p.name, format_type(&p.ty)))
        .collect();
    let ret = f
        .ret
        .as_ref()
        .map_or_else(String::new, |r| format!(": {}", format_type(r)));
    let eff = match &f.effects {
        Some(es) if !es.is_empty() => format!(" with {}", es.join(", ")),
        _ => String::new(),
    };
    format!("{}fn {}({}){}{}", pub_kw, f.name, params.join(", "), ret, eff)
}

fn strip_mode_and_generic(ty: &str) -> String {
    let mut s = ty.trim();
    loop {
        if let Some(rest) = s
            .strip_prefix("borrow ")
            .or_else(|| s.strip_prefix("unique "))
            .or_else(|| s.strip_prefix("var "))
            .or_else(|| s.strip_prefix("own "))
        {
            s = rest.trim();
        } else {
            break;
        }
    }
    s.split('[').next().unwrap_or(s).split('@').next().unwrap_or(s).trim().to_string()
}

fn snake_binder(ty_name: &str) -> String {
    let mut out = String::new();
    for (i, c) in ty_name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        }
    }
    if out.is_empty() {
        "val".to_string()
    } else {
        out
    }
}

fn find_enclosing_call(src: &str, cursor: usize) -> Option<(String, usize)> {
    let end = cursor.min(src.len());
    let bytes = &src.as_bytes()[..end];
    let mut depth = 0usize;
    let mut commas = 0usize;
    let mut i = bytes.len();
    let mut in_str = false;
    while i > 0 {
        i -= 1;
        let b = bytes[i];
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_str = !in_str;
            continue;
        }
        if in_str {
            continue;
        }
        match b {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    // Read identifier immediately before `(`
                    let mut j = i;
                    while j > 0 && bytes[j - 1].is_ascii_whitespace() {
                        j -= 1;
                    }
                    let ident_end = j;
                    while j > 0 && (bytes[j - 1].is_ascii_alphanumeric() || bytes[j - 1] == b'_') {
                        j -= 1;
                    }
                    if j < ident_end {
                        let name = std::str::from_utf8(&bytes[j..ident_end]).ok()?.to_string();
                        if !is_keyword(&name) {
                            return Some((name, commas));
                        }
                    }
                    return None;
                }
                depth -= 1;
            }
            b',' if depth == 0 => commas += 1,
            b';' | b'{' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

fn enclosing_fn_span(spans: &[ide_ast::AstNodeSpan], byte_off: u32) -> Option<&ide_ast::AstNodeSpan> {
    spans
        .iter()
        .filter(|s| s.kind == "fn" && s.span.start_byte <= byte_off && byte_off <= s.span.end_byte)
        .min_by_key(|s| s.span.end_byte - s.span.start_byte)
}

fn find_local_decl_byte(fn_src: &str, ident: &str) -> Option<usize> {
    for kw in ["let ", "var "] {
        let pat = format!("{}{}", kw, ident);
        let mut i = 0;
        while let Some(pos) = fn_src[i..].find(&pat) {
            let abs = i + pos + kw.len();
            let after = abs + ident.len();
            let ok = fn_src
                .as_bytes()
                .get(after)
                .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
            if ok {
                return Some(abs);
            }
            i = abs;
        }
    }
    // Check function parameter list before `{`
    if let Some(brace) = fn_src.find('{') {
        let hdr = &fn_src[..brace];
        let pat = format!("{}:", ident);
        if let Some(pos) = hdr.find(&pat) {
            let left_ok = pos == 0 || !hdr.as_bytes()[pos - 1].is_ascii_alphanumeric();
            if left_ok {
                return Some(pos);
            }
        }
    }
    None
}

fn find_ident_occurrences(src: &str, ident: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let ib = ident.as_bytes();
    if ib.is_empty() || bytes.len() < ib.len() {
        return out;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(ib) {
            let end = i + ib.len();
            let left_ok = i == 0 || !is_id(bytes[i - 1]);
            let right_ok = end == bytes.len() || !is_id(bytes[end]);
            if left_ok && right_ok {
                out.push((i, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn is_valid_ident(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "fn" | "pub"
            | "with"
            | "let"
            | "return"
            | "if"
            | "else"
            | "true"
            | "false"
            | "spawn"
            | "discard"
            | "impl"
            | "for"
            | "struct"
            | "enum"
            | "resource"
            | "try"
            | "static"
            | "idempotent"
            | "nocancel"
            | "var"
            | "while"
            | "break"
            | "match"
            | "continue"
            | "is"
            | "trait"
            | "sealed"
            | "dyn"
            | "bench"
            | "select"
    )
}

pub fn format_caiman_source(src: &str) -> String {
    if let Ok(formatted) = crate::fmt::format_source(src) {
        return formatted;
    }
    let mut out = String::with_capacity(src.len());
    let mut indent: usize = 0;
    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }
        let leading_closes = trimmed.chars().take_while(|&c| c == '}').count();
        let line_indent = indent.saturating_sub(leading_closes);
        for _ in 0..line_indent {
            out.push_str("    ");
        }
        out.push_str(trimmed);
        out.push('\n');

        let (opens, closes) = count_braces_outside_str_comment(trimmed);
        indent = indent.saturating_add(opens).saturating_sub(closes);
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    if !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

fn count_braces_outside_str_comment(line: &str) -> (usize, usize) {
    let bytes = line.as_bytes();
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut i = 0usize;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        if b == b'{' {
            opens += 1;
        } else if b == b'}' {
            closes += 1;
        }
        i += 1;
    }
    (opens, closes)
}

// ---------- JSON-RPC Framing & Helpers ----------

fn jsonrpc_ok(id: Json, result: Json) -> String {
    jobj(vec![
        ("jsonrpc", Json::Str("2.0".to_string())),
        ("id", id),
        ("result", result),
    ])
    .to_json_string()
}

fn jsonrpc_err(id: Json, code: i64, message: &str) -> String {
    jobj(vec![
        ("jsonrpc", Json::Str("2.0".to_string())),
        ("id", id),
        (
            "error",
            jobj(vec![
                ("code", Json::Int(code)),
                ("message", Json::Str(message.to_string())),
            ]),
        ),
    ])
    .to_json_string()
}

fn publish_diagnostics(uri: &str, diags: Vec<Json>) -> String {
    jobj(vec![
        ("jsonrpc", Json::Str("2.0".to_string())),
        ("method", Json::Str("textDocument/publishDiagnostics".to_string())),
        (
            "params",
            jobj(vec![
                ("uri", Json::Str(uri.to_string())),
                ("diagnostics", Json::Arr(diags)),
            ]),
        ),
    ])
    .to_json_string()
}

fn server_capabilities() -> Json {
    let token_types: Vec<Json> = lsp_audit::SEMANTIC_TOKEN_TYPES
        .iter()
        .map(|s| Json::Str((*s).to_string()))
        .collect();
    let token_mods: Vec<Json> = lsp_audit::SEMANTIC_TOKEN_MODIFIERS
        .iter()
        .map(|s| Json::Str((*s).to_string()))
        .collect();
    jobj(vec![
        (
            "capabilities",
            jobj(vec![
                ("textDocumentSync", Json::Int(1)),
                (
                    "completionProvider",
                    jobj(vec![
                        (
                            "triggerCharacters",
                            Json::Arr(vec![
                                Json::Str(".".to_string()),
                                Json::Str(":".to_string()),
                                Json::Str(",".to_string()),
                            ]),
                        ),
                        ("resolveProvider", Json::Bool(false)),
                    ]),
                ),
                ("hoverProvider", Json::Bool(true)),
                (
                    "signatureHelpProvider",
                    jobj(vec![(
                        "triggerCharacters",
                        Json::Arr(vec![Json::Str("(".to_string()), Json::Str(",".to_string())]),
                    )]),
                ),
                ("definitionProvider", Json::Bool(true)),
                ("typeDefinitionProvider", Json::Bool(true)),
                ("implementationProvider", Json::Bool(true)),
                ("referencesProvider", Json::Bool(true)),
                (
                    "renameProvider",
                    jobj(vec![("prepareProvider", Json::Bool(true))]),
                ),
                ("documentFormattingProvider", Json::Bool(true)),
                (
                    "codeActionProvider",
                    jobj(vec![(
                        "codeActionKinds",
                        Json::Arr(vec![Json::Str("quickfix".to_string())]),
                    )]),
                ),
                ("inlayHintProvider", Json::Bool(true)),
                (
                    "semanticTokensProvider",
                    jobj(vec![
                        (
                            "legend",
                            jobj(vec![
                                ("tokenTypes", Json::Arr(token_types)),
                                ("tokenModifiers", Json::Arr(token_mods)),
                            ]),
                        ),
                        ("full", Json::Bool(true)),
                    ]),
                ),
                (
                    "codeLensProvider",
                    jobj(vec![("resolveProvider", Json::Bool(false))]),
                ),
            ]),
        ),
        (
            "serverInfo",
            jobj(vec![
                ("name", Json::Str("caiman-lsp".to_string())),
                ("version", Json::Str("0.1.0".to_string())),
            ]),
        ),
    ])
}

fn read_lsp_frame<R: BufRead>(reader: &mut R) -> Result<Option<String>, (i64, String)> {
    let mut content_len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| (-32600, format!("read error: {}", e)))?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Content-Length") {
                let len = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| (-32600, "invalid Content-Length".to_string()))?;
                if len > MAX_FRAME_BYTES {
                    return Err((-32600, "frame exceeds 16 MiB limit".to_string()));
                }
                content_len = Some(len);
            }
        }
    }
    let len = content_len.ok_or_else(|| (-32600, "missing Content-Length header".to_string()))?;
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|e| (-32600, format!("truncated frame: {}", e)))?;
    let s = String::from_utf8(buf).map_err(|_| (-32700, "invalid UTF-8 frame".to_string()))?;
    Ok(Some(s))
}

fn write_lsp_frame<W: Write>(writer: &mut W, payload: &str) -> io::Result<()> {
    write!(writer, "Content-Length: {}\r\n\r\n{}", payload.len(), payload)?;
    writer.flush()
}

pub fn main(args: &[String]) -> ExitCode {
    let mut root: Option<PathBuf> = None;
    let mut style_lints = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--stdio" => {}
            "--root" => match it.next() {
                Some(dir) => root = Some(PathBuf::from(dir)),
                None => {
                    eprintln!("error: --root needs a directory");
                    return ExitCode::from(2);
                }
            },
            "--style" => {
                style_lints = true;
            }
            other if other.starts_with("--") => {
                eprintln!("error: unknown option `{}`", other);
                return ExitCode::from(2);
            }
            other => {
                root = Some(PathBuf::from(other));
            }
        }
    }
    let root = root.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut server = LspServer::new(root);
    if style_lints {
        server.set_style_lints(true);
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    loop {
        match read_lsp_frame(&mut reader) {
            Ok(None) => break,
            Ok(Some(body)) => {
                let is_exit = JsonParser::new(&body)
                    .parse()
                    .ok()
                    .and_then(|j| j.get("method").and_then(Json::as_str).map(|m| m == "exit"))
                    .unwrap_or(false);
                for out_msg in server.handle_message(&body) {
                    if write_lsp_frame(&mut writer, &out_msg).is_err() {
                        return ExitCode::from(1);
                    }
                }
                if is_exit {
                    return if server.shutdown_requested {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    };
                }
            }
            Err((code, msg)) => {
                let err_msg = jsonrpc_err(Json::Null, code, &msg);
                let _ = write_lsp_frame(&mut writer, &err_msg);
                break;
            }
        }
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod style_fmt_tests {
    use super::*;

    #[test]
    fn lsp_formatting_delegates_to_fmt_and_handles_select() {
        let src = "fn demo(ch:Channel[Int]) with Suspend{\nselect{\nrecv(ch)=>v=>{print(v);},\n}\n}\n";
        let got = format_caiman_source(src);
        assert!(got.contains("fn demo(ch: Channel[Int]) with Suspend {\n"));
        assert!(got.contains("    select {\n"));
    }

    #[test]
    fn lsp_style_lints_emit_caiman_style_warnings_when_enabled() {
        let root = std::env::temp_dir().join(format!("caiman_lsp_style_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.cm");
        let src = "pub fn BadName(): Int {\n    return 1;\n}\n";
        std::fs::write(&file, src).unwrap();
        let uri = format!("file://{}", file.display());

        let mut srv = LspServer::new(root.clone());
        srv.set_style_lints(true);
        let open_msg = format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didOpen\",\"params\":{{\"textDocument\":{{\"uri\":\"{}\",\"languageId\":\"caiman\",\"version\":1,\"text\":\"pub fn BadName(): Int {{\\n    return 1;\\n}}\\n\"}}}}}}",
            uri
        );
        let outs = srv.handle_message(&open_msg);
        assert_eq!(outs.len(), 1);
        assert!(outs[0].contains("\"source\":\"caiman-style\""), "{}", outs[0]);
        assert!(outs[0].contains("\"code\":\"pub_doc_missing\""), "{}", outs[0]);
        assert!(outs[0].contains("\"code\":\"naming_convention\""), "{}", outs[0]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
