//! Native zero-dependency MCP server (`stdio` JSON-RPC 2.0, `protocolVersion: "2024-11-05"`)
//! exposing the authoring guide, recipe catalog and compiler-backed tools.

use crate::{audit, diag, ide_complete, index, interp, lint_size, loader, parser, proto_gen};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

// The index still defines the draft guide. Keep that dependency compile-time
// only so the server ships and serves just the checked SDK guide.
const _: &str = index::AUTHOR_SKILL_MD;
const AUTHOR_SKILL: &str = include_str!("../../docs/CAIMAN_AUTHOR_SKILL.md");

const USAGE: &str = "usage: caiman mcp [--root <dir>] [--std-root <dir>]";
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub fn main(args: &[String]) -> ExitCode {
    let mut root: Option<PathBuf> = None;
    let mut std_root: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-h" | "--help" => {
                println!("{}", USAGE);
                return ExitCode::SUCCESS;
            }
            "--root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --root needs a directory\n{}", USAGE);
                    return ExitCode::from(2);
                };
                root = Some(PathBuf::from(val));
                i += 1;
            }
            "--std-root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("error: --std-root needs a directory\n{}", USAGE);
                    return ExitCode::from(2);
                };
                std_root = Some(PathBuf::from(val));
                i += 1;
            }
            s => {
                eprintln!("error: unknown option `{}`\n{}", s, USAGE);
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let mut srv = match McpServer::new(root, std_root) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {}", e);
            return ExitCode::from(2);
        }
    };
    srv.run_stdio()
}

// ---------- Minimal Std-Only JSON Parser & Emitter ----------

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

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            Json::Float(f) if f.is_finite() => Some(*f as i64),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Float(f) => Some(*f),
            Json::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    fn as_obj(&self) -> Option<&BTreeMap<String, Json>> {
        match self {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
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
            return Err("JSON nesting exceeds limit".to_string());
        }
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("unexpected end of JSON".to_string());
        };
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
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        match self.bytes.get(self.pos) {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at {}", start)),
        }
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction at {}", self.pos));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at {}", self.pos));
            }
            while matches!(self.bytes.get(self.pos), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "invalid utf8")?;
        if is_float {
            let f: f64 = raw.parse().map_err(|_| "invalid float".to_string())?;
            Ok(Json::Float(f))
        } else {
            let n: i64 = raw.parse().map_err(|_| "invalid integer".to_string())?;
            Ok(Json::Int(n))
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".to_string());
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|_| "invalid utf8")?;
        let val = u16::from_str_radix(s, 16).map_err(|_| "invalid hex".to_string())?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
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
                                return Err("unpaired surrogate".to_string());
                            }
                            self.pos += 2;
                            let u2 = self.parse_hex4()?;
                            if !(0xdc00..=0xdfff).contains(&u2) {
                                return Err("unpaired surrogate".to_string());
                            }
                            let cp = 0x10000 + (((u1 as u32 - 0xd800) << 10) | (u2 as u32 - 0xdc00));
                            let ch = char::from_u32(cp).ok_or_else(|| "invalid scalar".to_string())?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u1 as u32).ok_or_else(|| "invalid scalar".to_string())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err("invalid escape".to_string()),
                }
            } else if b < 0x20 {
                return Err("unescaped control byte".to_string());
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| "invalid utf8")?;
                let ch = rest.chars().next().ok_or_else(|| "unexpected eof".to_string())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated string".to_string())
    }

    fn parse_arr(&mut self, depth: usize) -> Result<Json, String> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.parse_val(depth)?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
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
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Json::Obj(map));
        }
        loop {
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err("expected string key".to_string());
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("expected `:`".to_string());
            }
            self.pos += 1;
            let val = self.parse_val(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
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

/// Check the common JSON-RPC initialize reply from either editor service.
pub(crate) fn initialized(reply: &str) -> bool {
    let Ok(Json::Obj(msg)) = JsonParser::new(reply).parse() else {
        return false;
    };
    matches!(msg.get("id"), Some(Json::Int(1)))
        && msg.get("jsonrpc").and_then(Json::as_str) == Some("2.0")
        && !msg.contains_key("error")
        && msg.get("result").and_then(Json::as_obj)
            .and_then(|result| result.get("capabilities")).and_then(Json::as_obj).is_some()
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_id_raw(v: Option<&Json>) -> String {
    match v {
        Some(Json::Int(n)) => n.to_string(),
        Some(Json::Str(s)) => json_escape(s),
        Some(Json::Float(f)) => f.to_string(),
        _ => "null".to_string(),
    }
}

// ---------- MCP Server ----------

pub struct McpServer {
    root: Option<PathBuf>,
    std_root: Option<PathBuf>,
}

struct RpcErr {
    code: i32,
    message: String,
}

impl RpcErr {
    fn invalid_params(msg: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: msg.into(),
        }
    }
    fn method_not_found(msg: impl Into<String>) -> Self {
        Self {
            code: -32601,
            message: msg.into(),
        }
    }
    fn internal(msg: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: msg.into(),
        }
    }
}

// The first line identifies the transport. On a framing error the next
// message boundary is unknown, so report the error and close the stream.
fn read_frame(reader: &mut impl BufRead, framed: &mut bool) -> Result<Option<String>, &'static str> {
    loop {
        let mut line = Vec::new();
        let n = reader.by_ref().take(MAX_FRAME_BYTES as u64 + 2)
            .read_until(b'\n', &mut line).map_err(|_| "cannot read message")?;
        if n == 0 {
            return Ok(None);
        }
        if line.ends_with(b"\n") {
            line.pop();
            if line.ends_with(b"\r") {
                line.pop();
            }
        }
        if line.len() > MAX_FRAME_BYTES {
            return Err("frame exceeds 16 MiB cap");
        }
        let line = String::from_utf8(line).map_err(|_| "invalid UTF-8")?;
        if line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Ok(Some(line));
        };
        if !key.trim().eq_ignore_ascii_case("content-length") {
            return Ok(Some(line));
        }
        *framed = true;
        if !value.trim().bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid Content-Length");
        }
        let len = value.trim().parse::<usize>().map_err(|_| "invalid Content-Length")?;
        if len > MAX_FRAME_BYTES {
            return Err("frame exceeds 16 MiB cap");
        }
        let mut headers = reader.by_ref().take(8192);
        loop {
            let mut header = String::new();
            headers.read_line(&mut header).map_err(|_| "invalid frame header")?;
            if !header.ends_with('\n') {
                return Err("incomplete or oversized frame headers");
            }
            if header.trim().is_empty() {
                break;
            }
            let (name, _) = header.split_once(':').ok_or("invalid frame header")?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                return Err("duplicate Content-Length");
            }
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).map_err(|_| "truncated frame")?;
        return String::from_utf8(body).map(Some).map_err(|_| "invalid UTF-8");
    }
}

impl McpServer {
    pub fn new(root: Option<PathBuf>, std_root: Option<PathBuf>) -> Result<Self, String> {
        let canon_root = match root {
            Some(r) => Some(
                std::fs::canonicalize(&r)
                    .map_err(|e| format!("cannot canonicalize --root `{}`: {}", r.display(), e))?,
            ),
            None => None,
        };
        let canon_std = match std_root {
            Some(s) => Some(
                std::fs::canonicalize(&s)
                    .map_err(|e| format!("cannot canonicalize --std-root `{}`: {}", s.display(), e))?,
            ),
            None => None,
        };
        Ok(Self {
            root: canon_root,
            std_root: canon_std,
        })
    }

    pub fn run_stdio(&mut self) -> ExitCode {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut reader = std::io::BufReader::new(stdin.lock());
        let mut writer = std::io::BufWriter::new(stdout.lock());

        loop {
            let mut framed = false;
            let message = read_frame(&mut reader, &mut framed);
            let response = match &message {
                Ok(None) => return ExitCode::SUCCESS,
                Ok(Some(raw)) => self.handle_message(raw),
                Err(reason) => Some(format!(
                    r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":-32600,"message":{}}}}}"#,
                    json_escape(reason)
                )),
            };
            if let Some(resp) = response {
                let written = if framed {
                    write!(writer, "Content-Length: {}\r\n\r\n{}", resp.len(), resp)
                } else {
                    writeln!(writer, "{}", resp)
                };
                if written.and_then(|_| writer.flush()).is_err() || message.is_err() {
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    pub fn handle_message(&mut self, raw: &str) -> Option<String> {
        let parsed = match JsonParser::new(raw).parse() {
            Ok(v) => v,
            Err(e) => {
                return Some(format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32700,\"message\":{}}}}}",
                    json_escape(&format!("parse error: {}", e))
                ));
            }
        };
        let Some(obj) = parsed.as_obj() else {
            return Some("{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"invalid request\"}}".to_string());
        };
        let id = obj.get("id");
        let Some(method) = obj.get("method").and_then(Json::as_str) else {
            return id.map(|idv| {
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":-32600,\"message\":\"missing method\"}}}}",
                    json_id_raw(Some(idv))
                )
            });
        };

        // Notifications without an id produce no response.
        if id.is_none() && (method.starts_with("notifications/") || method == "initialized") {
            return None;
        }

        let params = obj.get("params");
        let res = self.dispatch(method, params);
        let id_str = json_id_raw(id);
        match res {
            Ok(result_json) => Some(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{}}}",
                id_str, result_json
            )),
            Err(err) => Some(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{},\"message\":{}}}}}",
                id_str,
                err.code,
                json_escape(&err.message)
            )),
        }
    }

    fn dispatch(&mut self, method: &str, params: Option<&Json>) -> Result<String, RpcErr> {
        match method {
            "initialize" => Ok(
                "{\"protocolVersion\":\"2024-11-05\",\"serverInfo\":{\"name\":\"caiman\",\"version\":\"0.1.0-proto\"},\"capabilities\":{\"tools\":{\"listChanged\":false},\"resources\":{\"subscribe\":false,\"listChanged\":false}}}"
                    .to_string(),
            ),
            "notifications/initialized" | "initialized" | "ping" => Ok("{}".to_string()),
            "resources/list" => Ok(
                r#"{"resources":[{"uri":"caiman://skill/author","name":"Caiman Authoring Skill","mimeType":"text/markdown","description":"Caiman ownership, effects, diagnostics and SDK workflows."},{"uri":"caiman://recipes/index","name":"Caiman Recipes","mimeType":"application/json","description":"Offline programs, diagnostics and fixes."}]}"#
                    .to_string(),
            ),
            "resources/read" => {
                let uri = params
                    .and_then(Json::as_obj)
                    .and_then(|m| m.get("uri"))
                    .and_then(Json::as_str)
                    .ok_or_else(|| RpcErr::invalid_params("resources/read requires string `uri`"))?;
                if uri == "caiman://skill/author" {
                    Ok(format!(
                        "{{\"contents\":[{{\"uri\":\"caiman://skill/author\",\"mimeType\":\"text/markdown\",\"text\":{}}}]}}",
                        json_escape(AUTHOR_SKILL)
                    ))
                } else if uri == "caiman://recipes/index" {
                    let index = crate::recipes_cli::catalog_json(None).map_err(RpcErr::internal)?;
                    Ok(format!(
                        r#"{{"contents":[{{"uri":"caiman://recipes/index","mimeType":"application/json","text":{}}}]}}"#,
                        json_escape(&index)
                    ))
                } else {
                    Err(RpcErr::invalid_params(format!("unknown resource uri `{}`", uri)))
                }
            }
            "tools/list" => Ok(tools_list_json()),
            "tools/call" => self.call_tool(params),
            _ => Err(RpcErr::method_not_found(format!("unknown method `{}`", method))),
        }
    }

    fn resolve_sandboxed_path(&self, raw_path: &str) -> Result<PathBuf, RpcErr> {
        let p = Path::new(raw_path);
        if let Some(root) = &self.root {
            let joined = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
            let canon = std::fs::canonicalize(&joined).map_err(|e| {
                // If the file doesn't exist yet, check its parent directory to prevent traversal
                if let Some(parent) = joined.parent() {
                    if let Ok(cp) = std::fs::canonicalize(parent) {
                        if !cp.starts_with(root) {
                            return RpcErr::invalid_params("path escapes workspace --root");
                        }
                    }
                }
                RpcErr::invalid_params(format!("cannot resolve path `{}`: {}", raw_path, e))
            })?;
            if !canon.starts_with(root) {
                return Err(RpcErr::invalid_params(format!(
                    "path `{}` escapes workspace --root",
                    raw_path
                )));
            }
            Ok(canon)
        } else {
            Ok(p.to_path_buf())
        }
    }

    fn call_tool(&self, params: Option<&Json>) -> Result<String, RpcErr> {
        let pmap = params
            .and_then(Json::as_obj)
            .ok_or_else(|| RpcErr::invalid_params("tools/call requires params object"))?;
        let name = pmap
            .get("name")
            .and_then(Json::as_str)
            .ok_or_else(|| RpcErr::invalid_params("tools/call requires `name`"))?;
        let empty = BTreeMap::new();
        let args = pmap
            .get("arguments")
            .and_then(Json::as_obj)
            .unwrap_or(&empty);

        let payload = match name {
            "caiman_check" => self.tool_check(args)?,
            "caiman_explain_error" | "caiman_explain" => self.tool_explain(args)?,
            "caiman_search_std" | "caiman_search" => self.tool_search(args)?,
            "caiman_search_recipes" => {
                let query = args.get("query").and_then(Json::as_str)
                    .filter(|q| !q.trim().is_empty() && args.len() == 1)
                    .ok_or_else(|| RpcErr::invalid_params("expected one non-empty string `query`"))?;
                crate::recipes_cli::catalog_json(Some(query)).map_err(RpcErr::internal)?
            }
            "caiman_complete_at" => self.tool_complete_at(args)?,
            "caiman_type_at" => self.tool_type_at(args)?,
            "caiman_audit" | "caiman_audit_diff" => self.tool_audit(args)?,
            "caiman_proto_preview" => self.tool_proto_preview(args)?,
            "caiman_test_sim" => self.tool_test_sim(args)?,
            _ => return Err(RpcErr::method_not_found(format!("unknown tool `{}`", name))),
        };

        Ok(format!(
            "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"structuredContent\":{},\"isError\":false}}",
            json_escape(&payload),
            payload
        ))
    }

    fn load_input_path_or_source(
        &self,
        args: &BTreeMap<String, Json>,
        path_key: &str,
        src_key: &str,
    ) -> Result<(PathBuf, Option<TempDirGuard>, String), RpcErr> {
        let path_arg = args.get(path_key).and_then(Json::as_str);
        let src_arg = args.get(src_key).and_then(Json::as_str);
        match (path_arg, src_arg) {
            (Some(p), Some(s)) => {
                let resolved = self.resolve_sandboxed_path(p)?;
                Ok((resolved, None, s.to_string()))
            }
            (Some(p), None) => {
                let resolved = self.resolve_sandboxed_path(p)?;
                let text = std::fs::read_to_string(&resolved)
                    .map_err(|e| RpcErr::invalid_params(format!("cannot read `{}`: {}", p, e)))?;
                Ok((resolved, None, text))
            }
            (None, Some(s)) => {
                let guard = TempDirGuard::new("mcp_src")?;
                let file = guard.dir.join("inline.cm");
                std::fs::write(&file, s)
                    .map_err(|e| RpcErr::internal(format!("cannot write temp source: {}", e)))?;
                Ok((file, Some(guard), s.to_string()))
            }
            (None, None) => Err(RpcErr::invalid_params(format!(
                "requires `{}` or `{}`",
                path_key, src_key
            ))),
        }
    }

    fn tool_check(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let lint_deny = args.get("lint_deny").and_then(Json::as_bool).unwrap_or(false);
        let want_advise = args.get("advise").and_then(Json::as_bool).unwrap_or(false);
        let (path, _guard, src_text) = self.load_input_path_or_source(args, "path", "source")?;
        let display_name = args
            .get("path")
            .and_then(Json::as_str)
            .unwrap_or("inline.cm")
            .to_string();

        diag::set_source_text(&display_name, &src_text);
        if let Some(p_str) = path.to_str() {
            diag::set_source_text(p_str, &src_text);
        }

        let prev_deny = lint_size::force_deny();
        lint_size::set_force_deny(lint_deny);

        let result = if args.get("source").is_some() && args.get("path").is_none() {
            if src_text.lines().any(|l| l.trim_start().starts_with("import ")) {
                let p_str = path.to_string_lossy().to_string();
                check_loaded_file(&p_str, &display_name)
            } else {
                check_inline_source(&src_text, &display_name)
            }
        } else {
            let p_str = path.to_string_lossy().to_string();
            check_loaded_file(&p_str, &display_name)
        };

        lint_size::set_force_deny(prev_deny);

        let (ok, diags_array, advise_hints) = match result {
            Ok((prog_opt, diags_json)) => {
                let hints = if want_advise {
                    prog_opt.map_or_else(Vec::new, |p| collect_simple_advise(&p))
                } else {
                    Vec::new()
                };
                (true, diags_json, hints)
            }
            Err(diags_json) => (false, diags_json, Vec::new()),
        };

        Ok(format!(
            "{{\"ok\":{},\"schema\":1,\"diagnostics\":{},\"advise_hints\":[{}]}}",
            ok,
            diags_array,
            advise_hints.join(",")
        ))
    }

    fn tool_explain(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let code = args
            .get("code")
            .and_then(Json::as_str)
            .ok_or_else(|| RpcErr::invalid_params("`code` string is required"))?;
        let (_, json) = index::explain_query(code);
        Ok(json)
    }

    fn tool_search(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let query = args
            .get("query")
            .and_then(Json::as_str)
            .ok_or_else(|| RpcErr::invalid_params("`query` string is required"))?;
        let effects: Vec<String> = args
            .get("effects")
            .and_then(Json::as_arr)
            .map(|arr| {
                arr.iter()
                    .filter_map(Json::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let module = args.get("module").and_then(Json::as_str);
        let kind = args.get("kind").and_then(Json::as_str);
        let layer = args.get("layer").and_then(Json::as_i64);
        let include_internal = args
            .get("include_internal")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let limit = args
            .get("limit")
            .and_then(Json::as_i64)
            .unwrap_or(15)
            .clamp(1, 50) as usize;
        Ok(index::search_query(
            query,
            &effects,
            module,
            kind,
            layer,
            include_internal,
            limit,
            self.std_root.as_deref(),
        ))
    }

    fn tool_complete_at(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let line = args
            .get("line")
            .and_then(Json::as_i64)
            .ok_or_else(|| RpcErr::invalid_params("`line` integer (>= 1) is required"))?;
        if line < 1 {
            return Err(RpcErr::invalid_params("`line` must be >= 1"));
        }
        let col = args
            .get("column")
            .or_else(|| args.get("col"))
            .and_then(Json::as_i64)
            .unwrap_or(1)
            .max(1) as u16;
        let (path, _guard, src_text) = self.load_input_path_or_source(args, "path", "source")?;
        let path_str = path.to_str();
        let res = ide_complete::complete_at(&src_text, path_str, line as u32, col);
        let items_json: Vec<String> = res
            .items
            .iter()
            .map(|it| {
                let kind_str = match it.kind {
                    ide_complete::CompleteKind::LinearAction => "linear_action",
                    ide_complete::CompleteKind::Variant => "variant",
                    ide_complete::CompleteKind::Field => "field",
                    ide_complete::CompleteKind::Method => "method",
                    ide_complete::CompleteKind::UfcsFunction => "ufcs_function",
                    ide_complete::CompleteKind::BatchAction => "batch_action",
                    ide_complete::CompleteKind::Symbol => "symbol",
                };
                let badges: Vec<String> = it.badges.iter().map(|b| json_escape(b)).collect();
                format!(
                    "{{\"label\":{},\"kind\":{},\"detail\":{},\"doc\":{},\"insert_text\":{},\"is_snippet\":{},\"sort_priority\":{},\"badges\":[{}]}}",
                    json_escape(&it.label),
                    json_escape(kind_str),
                    json_escape(&it.detail),
                    it.doc.as_deref().map_or("null".to_string(), json_escape),
                    json_escape(&it.insert_text),
                    it.is_snippet,
                    it.sort_priority,
                    badges.join(",")
                )
            })
            .collect();
        Ok(format!(
            "{{\"context_summary\":{},\"items\":[{}]}}",
            json_escape(&res.context_summary),
            items_json.join(",")
        ))
    }

    fn tool_type_at(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let line = args
            .get("line")
            .and_then(Json::as_i64)
            .ok_or_else(|| RpcErr::invalid_params("`line` integer (>= 1) is required"))?;
        if line < 1 {
            return Err(RpcErr::invalid_params("`line` must be >= 1"));
        }
        let col = args
            .get("column")
            .or_else(|| args.get("col"))
            .and_then(Json::as_i64)
            .map(|c| c.max(1) as u16);
        let (path, _guard, src_text) = self.load_input_path_or_source(args, "path", "source")?;
        let path_str = path.to_str();
        let res = ide_complete::infer_type_at(&src_text, path_str, line as u32, col);

        let fn_json = match &res.fn_name {
            Some(fname) => {
                let decl: Vec<String> = res.declared_effects.iter().map(|e| json_escape(e)).collect();
                let inf: Vec<String> = res.inferred_effects.iter().map(|e| json_escape(e)).collect();
                format!(
                    "{{\"name\":{},\"declared_effects\":[{}],\"inferred_effects\":[{}]}}",
                    json_escape(fname),
                    decl.join(","),
                    inf.join(",")
                )
            }
            None => "null".to_string(),
        };
        let items_json: Vec<String> = res
            .items
            .iter()
            .map(|it| {
                let effs: Vec<String> = it.effects.iter().map(|e| json_escape(e)).collect();
                format!(
                    "{{\"name\":{},\"kind\":{},\"type\":{},\"mode\":{},\"region\":{},\"effects\":[{}],\"is_classified\":{},\"is_resource\":{},\"is_mutable_var\":{},\"line\":{}}}",
                    json_escape(&it.name),
                    json_escape(it.kind),
                    json_escape(&it.ty),
                    it.mode.as_deref().map_or("null".to_string(), json_escape),
                    it.region.as_deref().map_or("null".to_string(), json_escape),
                    effs.join(","),
                    it.is_classified,
                    it.is_resource,
                    it.is_mutable_var,
                    it.line
                )
            })
            .collect();
        Ok(format!(
            "{{\"found\":{},\"function\":{},\"items\":[{}]}}",
            res.found,
            fn_json,
            items_json.join(",")
        ))
    }

    fn tool_audit(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let include_std_fns = args
            .get("include_std_fns")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let peers = match args.get("check_peers_file").and_then(Json::as_str) {
            Some(p) => {
                let rp = self.resolve_sandboxed_path(p)?;
                let content = std::fs::read_to_string(&rp)
                    .map_err(|e| RpcErr::invalid_params(format!("cannot read peers file `{}`: {}", p, e)))?;
                let set: BTreeSet<String> = content
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .map(str::to_string)
                    .collect();
                Some(set)
            }
            None => None,
        };

        // Diff mode when base_path & head_path are provided
        if let (Some(base_p), Some(head_p)) = (
            args.get("base_path").and_then(Json::as_str),
            args.get("head_path").and_then(Json::as_str),
        ) {
            let base_resolved = self.resolve_sandboxed_path(base_p)?;
            let head_resolved = self.resolve_sandboxed_path(head_p)?;
            let base_loaded = load_and_check_for_audit(&base_resolved)?;
            let head_loaded = load_and_check_for_audit(&head_resolved)?;
            let (base_rows, base_unresolved, _) =
                audit::collect_program_audit(&base_loaded, peers.clone(), include_std_fns);
            let base_json = audit_model_json(&base_rows, base_unresolved);
            return audit::diff_audit_json(&base_json, &head_loaded, peers, include_std_fns)
                .map_err(RpcErr::internal);
        }

        let (path, _guard, _src) = self.load_input_path_or_source(args, "path", "source")?;
        let loaded = load_and_check_for_audit(&path)?;
        let (rows, unresolved, peer_failed) =
            audit::collect_program_audit(&loaded, peers, include_std_fns);
        let summary = audit::summary_of(&rows, unresolved);
        let summary_json: Vec<String> = summary
            .iter()
            .map(|(k, v)| format!("{}:{}", json_escape(k), v))
            .collect();
        let rows_json: Vec<String> = rows.iter().map(audit_row_json).collect();
        Ok(format!(
            "{{\"schema\":\"caiman-audit/1\",\"unresolved\":{},\"peer_check_failed\":{},\"summary\":{{{}}},\"rows\":[{}]}}",
            unresolved,
            peer_failed,
            summary_json.join(","),
            rows_json.join(",")
        ))
    }

    fn tool_proto_preview(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let pkg = args.get("pkg").and_then(Json::as_str);
        let out_guard = TempDirGuard::new("mcp_proto_out")?;
        let mut src_guard: Option<TempDirGuard> = None;

        let proto_path = match (
            args.get("path").and_then(Json::as_str),
            args.get("source").and_then(Json::as_str),
        ) {
            (Some(p), None) => self.resolve_sandboxed_path(p)?,
            (None, Some(s)) => {
                let g = TempDirGuard::new("mcp_proto_src")?;
                let pf = g.dir.join("preview.proto");
                std::fs::write(&pf, s)
                    .map_err(|e| RpcErr::internal(format!("cannot write temp proto: {}", e)))?;
                src_guard = Some(g);
                pf
            }
            (Some(p), Some(_)) => self.resolve_sandboxed_path(p)?,
            (None, None) => {
                return Err(RpcErr::invalid_params("requires `path` or `source`"));
            }
        };

        let mut cli_args = vec![
            "generate".to_string(),
            proto_path.to_string_lossy().to_string(),
            "--out".to_string(),
            out_guard.dir.to_string_lossy().to_string(),
        ];
        if let Some(p) = pkg {
            cli_args.push("--pkg".to_string());
            cli_args.push(p.to_string());
        }

        let code = proto_gen::main(&cli_args);
        let _ = src_guard;
        if code != ExitCode::SUCCESS {
            return Ok("{\"ok\":false,\"files\":[],\"error\":\"proto validation/generation failed\"}".to_string());
        }

        let mut files_json = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&out_guard.dir) {
            let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            paths.sort();
            for p in paths {
                if p.is_file() {
                    let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    let content = std::fs::read_to_string(&p).unwrap_or_default();
                    let line_count = content.lines().count();
                    files_json.push(format!(
                        "{{\"name\":{},\"lines\":{},\"preview\":{}}}",
                        json_escape(fname),
                        line_count,
                        json_escape(&content)
                    ));
                }
            }
        }
        Ok(format!("{{\"ok\":true,\"files\":[{}]}}", files_json.join(",")))
    }

    fn tool_test_sim(&self, args: &BTreeMap<String, Json>) -> Result<String, RpcErr> {
        let seed = args.get("seed").and_then(Json::as_i64).unwrap_or(1).max(0) as u64;
        let loss = args.get("loss").and_then(Json::as_f64).unwrap_or(0.0).clamp(0.0, 1.0);
        let max_delay = args.get("max_delay").and_then(Json::as_i64).unwrap_or(0).max(0) as u64;
        let max_skew = args.get("max_skew").and_then(Json::as_i64).unwrap_or(0).max(0);
        let torn = args.get("torn").and_then(Json::as_bool).unwrap_or(false);
        let max_steps = args
            .get("max_steps")
            .and_then(Json::as_i64)
            .unwrap_or(100_000)
            .clamp(1, 1_000_000) as u64;
        let prog_args: Vec<String> = args
            .get("args")
            .and_then(Json::as_arr)
            .map(|arr| {
                arr.iter()
                    .filter_map(Json::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let (path, _guard, src_text) = self.load_input_path_or_source(args, "path", "source")?;
        let display_name = args
            .get("path")
            .and_then(Json::as_str)
            .unwrap_or("inline.cm")
            .to_string();

        let prog = if args.get("source").is_some() && args.get("path").is_none()
            && !src_text.lines().any(|l| l.trim_start().starts_with("import "))
        {
            let parsed = match parser::parse(&src_text) {
                Ok(p) => p,
                Err(e) => {
                    let diag_json = diag::to_json(&[e], &display_name, "compile");
                    return Ok(format!(
                        "{{\"ok\":false,\"seed\":{},\"trace_hash\":\"0000000000000000\",\"exit_status\":null,\"ops\":0,\"stdout\":[],\"trace\":[],\"failures\":[],\"diagnostics\":{}}}",
                        seed,
                        extract_diags_array(&diag_json)
                    ));
                }
            };
            match crate::front_end_typed(parsed, None) {
                Ok((p, _, _)) => p,
                Err(errs) => {
                    let diag_json = diag::to_json(&errs, &display_name, "compile");
                    return Ok(format!(
                        "{{\"ok\":false,\"seed\":{},\"trace_hash\":\"0000000000000000\",\"exit_status\":null,\"ops\":0,\"stdout\":[],\"trace\":[],\"failures\":[],\"diagnostics\":{}}}",
                        seed,
                        extract_diags_array(&diag_json)
                    ));
                }
            }
        } else {
            let loaded = match loader::load_program(&path.to_string_lossy()) {
                Ok(l) => l,
                Err(e) => {
                    let errs = match e {
                        loader::LoadError::Fatal(m) => vec![m],
                        loader::LoadError::Diags(d) => d,
                    };
                    let diag_json = diag::to_json(&errs, &display_name, "compile");
                    return Ok(format!(
                        "{{\"ok\":false,\"seed\":{},\"trace_hash\":\"0000000000000000\",\"exit_status\":null,\"ops\":0,\"stdout\":[],\"trace\":[],\"failures\":[],\"diagnostics\":{}}}",
                        seed,
                        extract_diags_array(&diag_json)
                    ));
                }
            };
            match crate::front_end_loaded(loaded.prog, &loaded.typed) {
                Ok((p, _)) => p,
                Err(errs) => {
                    let diag_json = diag::to_json(&errs, &display_name, "compile");
                    return Ok(format!(
                        "{{\"ok\":false,\"seed\":{},\"trace_hash\":\"0000000000000000\",\"exit_status\":null,\"ops\":0,\"stdout\":[],\"trace\":[],\"failures\":[],\"diagnostics\":{}}}",
                        seed,
                        extract_diags_array(&diag_json)
                    ));
                }
            }
        };

        let sim = interp::SimConfig {
            seed,
            loss_permille: (loss * 1000.0).round() as u64,
            max_delay,
            max_skew,
            torn,
        };
        let deadline = Some(Instant::now() + Duration::from_millis((max_steps / 200).clamp(50, 5000)));
        let out = interp::run_unit_until(&prog, Some(sim), prog_args, deadline);
        let hash = crate::trace_hash(&out.trace);

        let mut stdout_lines = Vec::new();
        for line in &out.trace {
            if let Some(rest) = line.strip_prefix("step ") {
                if let Some((_, after)) = rest.split_once(": riverflow ") {
                    if let Some((_, printed)) = after.split_once(" prints: ") {
                        stdout_lines.push(json_escape(printed));
                    }
                }
            } else if !line.starts_with(interp::EPRINT_MARK) {
                stdout_lines.push(json_escape(line));
            }
        }
        let trace_lines: Vec<String> = out.trace.iter().map(|l| json_escape(l)).collect();
        let mut failures: Vec<String> = out.failures.iter().map(|f| json_escape(f)).collect();
        if let Some(e) = &out.error {
            failures.push(json_escape(e));
        }
        let ok = out.error.is_none() && out.failures.is_empty() && !out.timed_out;
        let exit_status = out
            .exit_status
            .map_or_else(|| "null".to_string(), |c| c.to_string());

        Ok(format!(
            "{{\"ok\":{},\"seed\":{},\"trace_hash\":\"{:016x}\",\"exit_status\":{},\"ops\":{},\"stdout\":[{}],\"trace\":[{}],\"failures\":[{}],\"diagnostics\":[]}}",
            ok,
            seed,
            hash,
            exit_status,
            out.ops,
            stdout_lines.join(","),
            trace_lines.join(","),
            failures.join(",")
        ))
    }
}

struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Result<Self, RpcErr> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("caiman_{}_{}_{}", tag, std::process::id(), nanos));
        std::fs::create_dir_all(&dir)
            .map_err(|e| RpcErr::internal(format!("cannot create temp dir: {}", e)))?;
        Ok(Self { dir })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn extract_diags_array(doc_json: &str) -> String {
    if let Some(pos) = doc_json.find("\"diagnostics\": ") {
        let rest = &doc_json[pos + 15..];
        if let Some(trimmed) = rest.strip_suffix('}') {
            return trimmed.trim().to_string();
        }
    }
    "[]".to_string()
}

fn check_inline_source(src: &str, display_name: &str) -> Result<(Option<parser::Program>, String), String> {
    let prog = match parser::parse(src) {
        Ok(p) => p,
        Err(e) => {
            let doc = diag::to_json(&[e], display_name, "compile");
            return Err(extract_diags_array(&doc));
        }
    };
    match crate::front_end_typed(prog.clone(), None) {
        Ok((checked, _, _)) => Ok((Some(checked), "[]".to_string())),
        Err(errs) => {
            let doc = diag::to_json(&errs, display_name, "compile");
            Err(extract_diags_array(&doc))
        }
    }
}

fn check_loaded_file(path: &str, display_name: &str) -> Result<(Option<parser::Program>, String), String> {
    let loaded = match loader::load_program(path) {
        Ok(l) => l,
        Err(e) => {
            let errs = match e {
                loader::LoadError::Fatal(m) => vec![m],
                loader::LoadError::Diags(d) => d,
            };
            let doc = diag::to_json(&errs, display_name, "compile");
            return Err(extract_diags_array(&doc));
        }
    };
    for f in &loaded.world.files {
        let raw = std::fs::read_to_string(&f.path).unwrap_or_else(|_| f.text.clone());
        diag::set_source_text(&f.shown, &raw);
        diag::set_source_text(&f.path, &raw);
    }
    match crate::front_end_loaded(loaded.prog, &loaded.typed) {
        Ok((checked, _)) => Ok((Some(checked), "[]".to_string())),
        Err(errs) => {
            let doc = diag::to_json(&errs, display_name, "compile");
            Err(extract_diags_array(&doc))
        }
    }
}

fn load_and_check_for_audit(path: &Path) -> Result<loader::Loaded, RpcErr> {
    let loaded = loader::load_program(&path.to_string_lossy())
        .map_err(|e| RpcErr::invalid_params(format!("audit load failed: {}", e.message())))?;
    let mut check_prog = loaded.prog.clone();
    check_prog.tests.clear();
    check_prog.examples.clear();
    check_prog.benches.clear();
    crate::front_end_loaded(check_prog, &loaded.typed)
        .map_err(|errs| RpcErr::invalid_params(format!("audit check failed: {}", errs.join("; "))))?;
    Ok(loaded)
}

fn audit_row_json(r: &audit::AuditRow) -> String {
    let mut m: BTreeMap<&str, String> = BTreeMap::new();
    m.insert("kind", json_escape(r.kind));
    if !r.package.is_empty() {
        m.insert("package", json_escape(&r.package));
    }
    if !r.function.is_empty() {
        m.insert("function", json_escape(&r.function));
    }
    if let Some(raw) = &r.raw {
        m.insert("text", json_escape(raw));
    }
    for (k, v) in &r.fields {
        let numeric = matches!(*k, "line" | "count") && v.chars().all(|c| c.is_ascii_digit());
        let key = if *k == "kind" { "class" } else { *k };
        m.insert(key, if numeric { v.clone() } else { json_escape(v) });
    }
    let body: Vec<String> = m
        .iter()
        .map(|(k, v)| format!("{}:{}", json_escape(k), v))
        .collect();
    format!("{{{}}}", body.join(","))
}

fn audit_model_json(rows: &[audit::AuditRow], unresolved: usize) -> String {
    let summary = audit::summary_of(rows, unresolved);
    let summary_json: Vec<String> = summary
        .iter()
        .map(|(k, v)| format!("{}:{}", json_escape(k), v))
        .collect();
    let rows_json: Vec<String> = rows.iter().map(audit_row_json).collect();
    format!(
        "{{\"schema\":\"caiman-audit/1\",\"rows\":[{}],\"summary\":{{{}}}}}",
        rows_json.join(","),
        summary_json.join(",")
    )
}

fn collect_simple_advise(prog: &parser::Program) -> Vec<String> {
    let mut hints = Vec::new();
    for f in &prog.fns {
        collect_block_advise(&f.name, &f.body, &mut hints);
    }
    hints
}

fn collect_block_advise(fn_name: &str, blk: &parser::Block, out: &mut Vec<String>) {
    for s in &blk.stmts {
        match s {
            parser::Stmt::Expr(e) | parser::Stmt::Return(e, _) | parser::Stmt::Let { value: e, .. } | parser::Stmt::Var { value: e, .. } => {
                collect_expr_advise(fn_name, e, out);
            }
            parser::Stmt::While { cond, body, .. } => {
                collect_expr_advise(fn_name, cond, out);
                collect_block_advise(fn_name, body, out);
            }
            _ => {}
        }
    }
    if let Some(t) = &blk.tail {
        collect_expr_advise(fn_name, t, out);
    }
}

fn collect_expr_advise(fn_name: &str, expr: &parser::Expr, out: &mut Vec<String>) {
    if let parser::ExprKind::Match { scrut, arms } = &expr.kind {
        collect_expr_advise(fn_name, scrut, out);
        if arms.len() == 2 {
            let has_ok = arms.iter().any(|a| matches!(&a.pat, parser::Pat::Variant { name, .. } if name == "Ok"));
            let has_err_ret = arms.iter().any(|a| {
                matches!(&a.pat, parser::Pat::Variant { name, .. } if name == "Err")
                    && matches!(&a.body.kind, parser::ExprKind::Block(b) if b.stmts.iter().any(|s| matches!(s, parser::Stmt::Return(_, _))))
            });
            if has_ok && has_err_ret {
                out.push(format!(
                    "{{\"rule\":\"manual_try\",\"line\":{},\"kind\":\"fn\",\"name\":{},\"what\":\"this match yields the Ok value and returns the Err unchanged\",\"fix\":\"write the scrutinee followed by `?` instead of the match\"}}",
                    expr.line,
                    json_escape(fn_name)
                ));
            }
        }
        for a in arms {
            collect_expr_advise(fn_name, &a.body, out);
        }
    }
}

fn tools_list_json() -> String {
    "{\"tools\":[\
{\"name\":\"caiman_check\",\"description\":\"Parse, resolve packages, and type/effect/ownership check a .cm file or inline source.\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"},\"source\":{\"type\":\"string\"},\"lint_deny\":{\"type\":\"boolean\",\"default\":false},\"advise\":{\"type\":\"boolean\",\"default\":false}},\"additionalProperties\":false}},\
{\"name\":\"caiman_explain_error\",\"description\":\"Explain an E####/W####/H#### diagnostic code, R-* rule, or --advise rule from the embedded catalog.\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"code\"],\"properties\":{\"code\":{\"type\":\"string\"}},\"additionalProperties\":false}},\
{\"name\":\"caiman_search_std\",\"description\":\"Search stdlib symbols by Hoogle-style signature, name, keyword, module, kind, or effect tag.\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"query\"],\"properties\":{\"query\":{\"type\":\"string\"},\"effects\":{\"type\":\"array\",\"items\":{\"type\":\"string\"}},\"module\":{\"type\":\"string\"},\"kind\":{\"type\":\"string\"},\"layer\":{\"type\":\"integer\"},\"include_internal\":{\"type\":\"boolean\",\"default\":false},\"limit\":{\"type\":\"integer\",\"default\":15}},\"additionalProperties\":false}},\
{\"name\":\"caiman_search_recipes\",\"description\":\"Find offline recipes by id, subject or symbol. Includes working programs, wrong attempts and fixes.\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"query\"],\"properties\":{\"query\":{\"type\":\"string\",\"minLength\":1}},\"additionalProperties\":false}},\
{\"name\":\"caiman_complete_at\",\"description\":\"Compute type-directed IDE completions (next enum variant, dot members, UFCS, struct fields) at a cursor position.\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"line\"],\"properties\":{\"path\":{\"type\":\"string\"},\"source\":{\"type\":\"string\"},\"line\":{\"type\":\"integer\",\"minimum\":1},\"column\":{\"type\":\"integer\",\"minimum\":1}},\"additionalProperties\":false}},\
{\"name\":\"caiman_type_at\",\"description\":\"Inspect inferred/declared types, ownership modes, regions, and effects at a source location.\",\"inputSchema\":{\"type\":\"object\",\"required\":[\"line\"],\"properties\":{\"path\":{\"type\":\"string\"},\"source\":{\"type\":\"string\"},\"line\":{\"type\":\"integer\",\"minimum\":1},\"column\":{\"type\":\"integer\",\"minimum\":1}},\"additionalProperties\":false}},\
{\"name\":\"caiman_audit\",\"description\":\"Run compliance audit (or semantic audit diff between base_path and head_path).\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"},\"source\":{\"type\":\"string\"},\"base_path\":{\"type\":\"string\"},\"head_path\":{\"type\":\"string\"},\"include_std_fns\":{\"type\":\"boolean\",\"default\":false},\"check_peers_file\":{\"type\":\"string\"}},\"additionalProperties\":false}},\
{\"name\":\"caiman_proto_preview\",\"description\":\"Validate a proto3 schema and preview generated pure-Caiman DTO/codec modules without external protoc.\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"},\"source\":{\"type\":\"string\"},\"pkg\":{\"type\":\"string\"}},\"additionalProperties\":false}},\
{\"name\":\"caiman_test_sim\",\"description\":\"Run deterministic seeded simulation in the in-process interpreter with optional fault injection.\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"},\"source\":{\"type\":\"string\"},\"seed\":{\"type\":\"integer\",\"default\":1},\"loss\":{\"type\":\"number\",\"default\":0.0},\"max_delay\":{\"type\":\"integer\",\"default\":0},\"max_skew\":{\"type\":\"integer\",\"default\":0},\"torn\":{\"type\":\"boolean\",\"default\":false},\"max_steps\":{\"type\":\"integer\",\"default\":100000},\"args\":{\"type\":\"array\",\"items\":{\"type\":\"string\"}}},\"additionalProperties\":false}}\
]}".to_string()
}
