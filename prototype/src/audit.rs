//! `caiman-proto --audit [--json] [--include-std-fns] [--check-peers FILE] <file.cm>` (lane 343, B-985; BANKING_FRAMEWORK 2.2 and
//! 2.4, docs/spec/LANG_AUDIT.md): the compliance evidence listing. It loads the program like `--foreign-audit`, runs the front end
//! (the checker and the type pass; a program that does not compile gets its diagnostics and exit 1), then walks the function
//! bodies the loader produced (skipping `test`, `examples` and `bench` blocks, which do not ship in the built binary) and prints sorted, deterministic rows: effects per function, every call site of a callee that carries Disk, Net,
//! Clock, Rand or a Foreign effect, every network site with its peer and the peer check, the `@foreign` rows (the same function
//! as `--foreign-audit`), the markers, every `discard`, the classified reveals and compares, and the audit channels that drop.
//! It is a listing of program text the compiler accepted, not a proof about a binary. It reads files only and opens no socket.
//! `--audit --classes` prints the table that classifies every Net builtin (tests/audit_343.rs fails when one has no class).

use crate::loader::Loaded;
use crate::parser::*;
use crate::{checker, diag, mono, patlower, pkg, types};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::process::ExitCode;

/// The one table that classifies the Net builtins (D4): `connect`, `listen`, `io`, `setting` or `other`. A Net builtin that is
/// not here is found by the test over `builtin_effects`; a later builtin (UDP, name lookup) adds a row.
const NET_CLASSES: &[(&str, &str)] = &[
    ("tcp_connect_to", "connect"),
    ("tcp_connect", "connect"),
    ("tcp_listen", "listen"),
    ("tcp_listen_at", "listen"),
    ("tcp_accept", "io"),
    ("tcp_read", "io"),
    ("tcp_write", "io"),
    ("tcp_sendfile", "io"),
    ("tcp_peer_ip4", "io"),
    ("tcp_listener_port", "io"),
    ("net_deadline", "setting"),
    ("net_call", "other"),
];

/// The classified reveal functions found by callee name (goal 342): a later reveal function adds a row.
const REVEAL_FNS: &[&str] = &["cls_reveal_str", "cls_reveal_int", "__cls_unwrap"];

/// The prefix of a classified equality, which writes no audit entry.
const COMPARE_PREFIX: &str = "cls_same_";

/// The element type of an audit channel, and the overflow policies that lose messages while `send` still answers Ok.
const AUDIT_ELEM: &str = "RevealEntry";
const DROP_POLICIES: &[&str] = &["DropNewest", "DropOldest"];

/// The effects that make a call site an evidence row.
fn is_evidence_effect(e: &str) -> bool {
    matches!(e, "Disk" | "Net" | "Clock" | "Rand") || e.starts_with("Foreign[")
}

fn net_class(name: &str) -> Option<&'static str> {
    NET_CLASSES.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// The package of a virtual line, and the line in its own file.
fn locate(loaded: &Loaded, line: usize) -> (String, usize) {
    match loaded.map.get(line.saturating_sub(1)) {
        Some((file, n)) => {
            let pkg = loaded.world.files.iter().find(|w| w.shown.as_str() == file.as_ref()).map_or("main", |w| w.pkg.as_str());
            (pkg.to_string(), *n)
        }
        None => ("main".to_string(), line),
    }
}

/// The package of a virtual line (`--foreign-audit` and `--audit` share it).
pub fn package_of(loaded: &Loaded, line: usize) -> String {
    locate(loaded, line).0
}

/// Escapes the control characters of a printed value (D1 of lane 477, B-1236, and B-1733): LF `\n`, CR `\r`, tab `\t`,
/// C0/DEL `< 0x20` or `0x7f` as `\xNN`, and C1 (`U+0080..=U+009F`, including `U+0085` and `U+009B`), Unicode line
/// separators (`U+2028`, `U+2029`), and bidi format controls (`U+061C`, `U+200E..=U+200F`, `U+202A..=U+202E`,
/// `U+2066..=U+2069`) as `\u{NNNN}` (lowercase hex). Everything else, non-ASCII text and spaces included, is written as it is.
/// A backslash is not touched here; `text_field` doubles it first, and a foreign line already has its backslashes doubled.
fn escape_controls(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        let u = c as u32;
        match c {
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            _ if u < 0x20 || u == 0x7f => o.push_str(&format!("\\x{:02x}", u)),
            _ if (0x80..=0x9f).contains(&u)
                || matches!(u, 0x061c | 0x200e | 0x200f | 0x2028 | 0x2029 | 0x202a..=0x202e | 0x2066..=0x2069) =>
            {
                o.push_str(&format!("\\u{{{:04x}}}", u));
            }
            _ => o.push(c),
        }
    }
    o
}

/// A value for the text form of a row: the backslash is doubled and the control characters are escaped, so a string literal in
/// the source cannot start a second line (B-1236). The peer check judges the raw value; only the printed text changes.
fn text_field(s: &str) -> String {
    escape_controls(&s.replace('\\', "\\\\"))
}

/// The rows of `--foreign-audit`, sorted by package then name: `(package, name, text)`, and the count of functions with no
/// stand-in. `--audit` prints the same text after `audit: `, so the two listings cannot drift (D2, D5).
pub fn foreign_rows(loaded: &Loaded) -> (Vec<(String, String, String)>, usize) {
    let (rows, without) = foreign_rows_both(loaded);
    // Lane 477 (B-1236) + B-1732: double backslashes on package/header and escape control characters for text output.
    let out = rows.into_iter().map(|(p, n, _, t)| (p, n, escape_controls(&t))).collect();
    (out, without)
}

/// Builds both the raw foreign line (for `--audit --json`) and the text-mode line with backslash-doubled `package` and `header`
/// (B-1732, for `--audit` text and `--foreign-audit` before `escape_controls`).
fn foreign_rows_both(loaded: &Loaded) -> (Vec<(String, String, String, String)>, usize) {
    let libs = pkg::foreign_libs(&loaded.world);
    let ft = types::ForeignTypes::of(&loaded.prog);
    let escape = |v: Option<&AttrVal>| -> String {
        match v {
            Some(AttrVal::Lit(Lit::Str(r))) => r.replace('\\', "\\\\").replace('"', "\\\""),
            _ => String::new(),
        }
    };
    // A type that names a handle or a `@repr(c)` struct anywhere inside it.
    fn names_ffi_type(t: &Type, ft: &types::ForeignTypes) -> bool {
        ft.handle_in(t).is_some() || ft.repr(&t.name).is_some() || t.args.iter().any(|a| names_ffi_type(a, ft))
    }
    // A `Str` or `Option[Str]` result: the F2 copy-out.
    fn str_result(t: &Type) -> bool {
        t.name == "Str" || (t.name == "Option" && t.args.first().is_some_and(str_result))
    }
    let mut rows: Vec<(String, String, String, String)> = Vec::new();
    let mut without = 0usize;
    for f in loaded.prog.fns.iter().filter(|f| f.foreign_attr().is_some()) {
        let package = package_of(loaded, f.line);
        let pkg_text = package.replace('\\', "\\\\");
        let lib = f.foreign_lib().unwrap_or("?");
        let header = libs.iter().find(|l| l.name == lib).map_or("?", |l| l.header.as_str());
        let hdr_text = header.replace('\\', "\\\\");
        let reason = escape(f.foreign_arg("reason"));
        let stand_in = !f.bodyless;
        if !stand_in {
            without += 1;
        }
        let f2 = f.params.iter().any(|p| names_ffi_type(&p.ty, &ft)) || f.ret.as_ref().is_some_and(|r| names_ffi_type(r, &ft) || str_result(r));
        let kind_fn = if f2 { " kind=fn" } else { "" };
        let sym = f.foreign_symbol().unwrap_or_default();
        let si = if stand_in { "yes" } else { "no" };
        let blocking = if crate::types::is_foreign_blocking(f) {
            let dl = crate::types::foreign_deadline_ms(f).unwrap_or(0);
            format!(" blocking=yes deadline={}", dl)
        } else {
            String::new()
        };
        let raw_line = format!(
            "foreign: {} {}{} lib={} symbol={} header={} stand-in={}{} reason=\"{}\"",
            package, f.name, kind_fn, lib, sym, header, si, blocking, reason
        );
        let text_line = format!(
            "foreign: {} {}{} lib={} symbol={} header={} stand-in={}{} reason=\"{}\"",
            pkg_text, f.name, kind_fn, lib, sym, hdr_text, si, blocking, reason
        );
        rows.push((package, f.name.clone(), raw_line, text_line));
    }
    for s in &loaded.prog.structs {
        let package = package_of(loaded, s.line);
        let pkg_text = package.replace('\\', "\\\\");
        let (raw_line, text_line) = if s.is_handle() {
            let lib = s.foreign_lib().unwrap_or("?");
            let header = libs.iter().find(|l| l.name == lib).map_or("?", |l| l.header.as_str());
            let hdr_text = header.replace('\\', "\\\\");
            let reason = escape(s.attr("foreign").and_then(|a| a.args.iter().find(|a| a.key.as_deref() == Some("reason"))).map(|a| &a.value));
            let closer = s.foreign_closer().unwrap_or("?");
            (
                format!("foreign: {} {} kind=handle lib={} closes={} header={} reason=\"{}\"", package, s.name, lib, closer, header, reason),
                format!("foreign: {} {} kind=handle lib={} closes={} header={} reason=\"{}\"", pkg_text, s.name, lib, closer, hdr_text, reason),
            )
        } else if s.is_repr_c() {
            let ctype = s.repr_ctype().unwrap_or("typedef");
            (
                format!("foreign: {} {} kind=struct ctype={} fields={}", package, s.name, ctype, s.fields.len()),
                format!("foreign: {} {} kind=struct ctype={} fields={}", pkg_text, s.name, ctype, s.fields.len()),
            )
        } else {
            continue;
        };
        rows.push((package, s.name.clone(), raw_line, text_line));
    }
    rows.sort();
    (rows, without)
}

// ---------- rows ----------

/// Order of kinds on one line of one function.
const KINDS: &[&str] = &["fns", "fn", "site", "peer", "marker", "discard", "reveal", "compare", "auditchan", "ctx-detach", "foreign", "classified-fields", "error-meta", "claim-std", "pure", "wire"];

pub struct AuditRow {
    pub kind: &'static str,
    pub package: String,
    pub function: String,
    pub line: usize,
    /// The fields after the name, in print order. `line` and `count` are numbers in JSON.
    pub fields: Vec<(&'static str, String)>,
    /// The whole raw text after `audit: ` for JSON output (`foreign` rows).
    pub raw: Option<String>,
    /// The text-mode form after `audit: ` (with backslashes doubled on `package` and `header`, before `escape_controls`).
    pub raw_text: Option<String>,
}

type Row = AuditRow;

impl AuditRow {
    fn new(kind: &'static str, package: &str, function: &str, line: usize, fields: Vec<(&'static str, String)>) -> Row {
        Row { kind, package: package.to_string(), function: function.to_string(), line, fields, raw: None, raw_text: None }
    }

    pub fn text(&self) -> String {
        if let Some(r) = self.raw_text.as_deref().or(self.raw.as_deref()) {
            return format!("audit: {}", escape_controls(r));
        }
        let mut s = format!("audit: {}", self.kind);
        if !self.package.is_empty() {
            s.push(' ');
            s.push_str(&text_field(&self.package));
        }
        if !self.function.is_empty() {
            s.push(' ');
            s.push_str(&text_field(&self.function));
        }
        for (k, v) in &self.fields {
            s.push_str(&format!(" {}={}", k, text_field(v)));
        }
        s
    }

    fn rank(&self) -> usize {
        KINDS.iter().position(|k| *k == self.kind).unwrap_or(KINDS.len())
    }

    /// The JSON object: keys sorted, numbers for `line` and `count`, no paths.
    pub fn json(&self) -> String {
        let mut m: BTreeMap<&str, String> = BTreeMap::new();
        m.insert("kind", json_str(self.kind));
        if !self.package.is_empty() {
            m.insert("package", json_str(&self.package));
        }
        if !self.function.is_empty() {
            m.insert("function", json_str(&self.function));
        }
        if let Some(r) = &self.raw {
            m.insert("text", json_str(r));
        }
        for (k, v) in &self.fields {
            let numeric = matches!(*k, "line" | "count") && v.chars().all(|c| c.is_ascii_digit());
            // The row's own `kind` is the type of the row, so the peer row's `kind=` (connect, listen, other) is `class` in JSON.
            let key = if *k == "kind" { "class" } else { k };
            m.insert(key, if numeric { v.clone() } else { json_str(v) });
        }
        format!("{{{}}}", m.iter().map(|(k, v)| format!("{}: {}", json_str(k), v)).collect::<Vec<_>>().join(", "))
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

// ---------- the AST walk ----------

enum Node<'a> {
    Stmt(&'a Stmt),
    Expr(&'a Expr),
}

fn walk_block(b: &Block, v: &mut dyn FnMut(Node)) {
    for s in &b.stmts {
        walk_stmt(s, v);
    }
    if let Some(t) = &b.tail {
        walk_expr(t, v);
    }
}

fn walk_stmt(s: &Stmt, v: &mut dyn FnMut(Node)) {
    v(Node::Stmt(s));
    match s {
        Stmt::Let { value, .. }
        | Stmt::Var { value, .. }
        | Stmt::SetVar { value, .. }
        | Stmt::Assign { value, .. }
        | Stmt::LetPair { value, .. }
        | Stmt::LetFields { value, .. } => walk_expr(value, v),
        Stmt::Expr(e) | Stmt::Return(e, _) | Stmt::Discard(e) => walk_expr(e, v),
        Stmt::IndexAssign { index, value, .. } => {
            walk_expr(index, v);
            walk_expr(value, v);
        }
        Stmt::While { cond, body, .. } => {
            walk_expr(cond, v);
            walk_block(body, v);
        }
        Stmt::Break(_) | Stmt::Continue(_) => {}
    }
}

fn walk_expr(e: &Expr, v: &mut dyn FnMut(Node)) {
    v(Node::Expr(e));
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Call { args, .. }
        | ExprKind::Spawn { args, .. }
        | ExprKind::Variant { args, .. }
        | ExprKind::StaticCall { args, .. }
        | ExprKind::VecLit(args) => {
            for a in args {
                walk_expr(a, v);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(lhs, v);
            walk_expr(rhs, v);
        }
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Try(x, _) => walk_expr(x, v),
        ExprKind::Decode { arg, .. } => walk_expr(arg, v),
        ExprKind::Field { base, .. } => walk_expr(base, v),
        ExprKind::If { cond, then, els } => {
            walk_expr(cond, v);
            walk_block(then, v);
            if let Some(b) = els {
                walk_block(b, v);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => walk_block(b, v),
        ExprKind::With { value, body, .. } => {
            walk_expr(value, v);
            walk_block(body, v);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, x) in fields {
                walk_expr(x, v);
            }
        }
        ExprKind::Arena { budget, block, .. } => {
            if let Some(b) = budget {
                walk_expr(b, v);
            }
            walk_block(block, v);
        }
        ExprKind::Method { recv, args, .. } => {
            walk_expr(recv, v);
            for a in args {
                walk_expr(a, v);
            }
        }
        ExprKind::Match { scrut, arms } => {
            walk_expr(scrut, v);
            for a in arms {
                walk_expr(&a.body, v);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms {
                match &a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => walk_expr(chan, v),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        walk_expr(chan, v);
                        walk_expr(val, v);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => walk_expr(ctx, v),
                    crate::parser::SelectArmKind::After(ms) => walk_expr(ms, v),
                    crate::parser::SelectArmKind::Default => {}
                }
                walk_expr(&a.body, v);
            }
        }
        ExprKind::Is { scrut, .. } => walk_expr(scrut, v),
        ExprKind::Index { base, index } => {
            walk_expr(base, v);
            walk_expr(index, v);
        }
    }
}

// ---------- the listing ----------

struct Ctx<'a> {
    loaded: &'a Loaded,
    /// The effect set of every user function by name: declared, or inferred for a private one without a clause.
    effects: HashMap<&'a str, BTreeSet<String>>,
    /// The impl functions of each trait method, keyed `Trait::m`; the functions are named `Trait::m[Type]`.
    trait_impls: HashMap<String, Vec<&'a str>>,
    /// The declared effects of each `registry R: Registry[...]`.
    registries: HashMap<&'a str, &'a [String]>,
    statics: HashMap<&'a str, &'a Lit>,
    /// The names bound inside the function being walked (parameters, `let`, `var`, patterns, `with`): they hide a `static` or `registry`.
    locals: BTreeSet<String>,
    peers: Option<BTreeSet<String>>,
    unresolved: usize,
}

impl Ctx<'_> {
    fn str_arg(&self, e: Option<&Expr>) -> Option<String> {
        match &e?.kind {
            ExprKind::Str(s) => Some(s.clone()),
            ExprKind::Var(n) if !self.locals.contains(n) => match self.statics.get(n.as_str()) {
                Some(Lit::Str(s)) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn int_arg(&self, e: Option<&Expr>) -> Option<i64> {
        match &e?.kind {
            ExprKind::Int(n, _) => Some(*n),
            ExprKind::Var(n) if !self.locals.contains(n) => match self.statics.get(n.as_str()) {
                Some(Lit::Int(n)) => Some(*n),
                _ => None,
            },
            _ => None,
        }
    }

    /// The effects of the function `name` calls: a user function first (it shadows a builtin), else the builtin.
    fn callee_effects(&self, name: &str) -> Vec<String> {
        if let Some(e) = self.effects.get(name) {
            return e.iter().cloned().collect();
        }
        checker::builtin_effects(name).map(|e| e.iter().map(|s| s.to_string()).collect()).unwrap_or_default()
    }

    fn site_rows(&self, rows: &mut Vec<Row>, pkg: &str, func: &str, line: usize, callee: &str, effects: &[String]) {
        for e in effects.iter().filter(|e| is_evidence_effect(e)) {
            rows.push(Row::new("site", pkg, func, line, vec![("line", line.to_string()), ("effect", e.clone()), ("via", callee.to_string())]));
        }
    }

    /// The peer row of a network builtin call, and the check against the peer file.
    fn peer_row(&self, pkg: &str, func: &str, line: usize, name: &str, class: &str, args: &[Expr]) -> Row {
        let lit_host = |s: Option<String>| s.unwrap_or_else(|| "dynamic".to_string());
        let lit_port = |n: Option<i64>| n.map_or_else(|| "dynamic".to_string(), |n| n.to_string());
        let (host, port) = match name {
            "tcp_connect_to" | "tcp_listen_at" => (lit_host(self.str_arg(args.first())), lit_port(self.int_arg(args.get(1)))),
            "tcp_connect" | "tcp_listen" => ("127.0.0.1".to_string(), lit_port(self.int_arg(args.first()))),
            "net_call" => match self.str_arg(args.first()).as_deref().and_then(|a| a.rsplit_once(':')) {
                Some((h, p)) if p.parse::<u16>().is_ok() && !h.is_empty() => (h.to_string(), p.to_string()),
                _ => ("dynamic".to_string(), "dynamic".to_string()),
            },
            _ => ("dynamic".to_string(), "dynamic".to_string()),
        };
        let check = match (&self.peers, class) {
            (None, _) | (_, "listen") => "n/a",
            (Some(set), _) => {
                if host != "dynamic" && port != "dynamic" && set.contains(&format!("{}:{}", host, port)) {
                    "ok"
                } else {
                    "FAIL"
                }
            }
        };
        Row::new("peer", pkg, func, line, vec![("line", line.to_string()), ("kind", class.to_string()), ("host", host), ("port", port), ("peer-check", check.to_string())])
    }

    /// The rows one call expression gives.
    fn call(&mut self, rows: &mut Vec<Row>, pkg: &str, func: &str, e: &Expr) {
        let line = locate(self.loaded, e.line).1;
        match &e.kind {
            ExprKind::Call { name, args, .. } => {
                let effects = self.callee_effects(name);
                self.site_rows(rows, pkg, func, line, name, &effects);
                if !self.effects.contains_key(name.as_str()) && matches!(name.as_str(), "retry" | "race") {
                    for a in args {
                        if let ExprKind::Var(callee) = &a.kind {
                            if self.effects.contains_key(callee.as_str()) {
                                let effects = self.callee_effects(callee);
                                self.site_rows(rows, pkg, func, line, callee, &effects);
                            }
                        }
                    }
                }
                if !self.effects.contains_key(name.as_str()) {
                    if let Some(class) = net_class(name).filter(|c| matches!(*c, "connect" | "listen" | "other")) {
                        rows.push(self.peer_row(pkg, func, line, name, class, args));
                    }
                }
                if REVEAL_FNS.contains(&name.as_str()) {
                    rows.push(Row::new("reveal", pkg, func, line, vec![("line", line.to_string()), ("via", name.clone())]));
                }
                if name.starts_with(COMPARE_PREFIX) {
                    rows.push(Row::new("compare", pkg, func, line, vec![("line", line.to_string()), ("via", name.clone())]));
                }
                if name == "ctx_detach" {
                    let reason = match args.get(1).map(|a| &a.kind) {
                        Some(ExprKind::Str(s)) => s.clone(),
                        _ => String::new(),
                    };
                    let esc_reason = reason.replace('\\', "\\\\").replace('"', "\\\"");
                    let mut r = Row::new(
                        "ctx-detach",
                        pkg,
                        func,
                        line,
                        vec![("line", line.to_string()), ("reason", reason.clone())],
                    );
                    r.raw_text = Some(format!(
                        "sensitive {} {} kind=ctx-detach reason=\"{}\" line={}",
                        text_field(pkg),
                        text_field(func),
                        escape_controls(&esc_reason),
                        line
                    ));
                    rows.push(r);
                }
            }
            ExprKind::Spawn { name, .. } => {
                let effects = self.callee_effects(name);
                self.site_rows(rows, pkg, func, line, name, &effects);
            }
            ExprKind::Method { recv, name, site, .. } => {
                let resolved = site.borrow().clone();
                if name == "call" && resolved.is_none() {
                    if let ExprKind::Var(reg_name) = &recv.kind {
                        if !self.locals.contains(reg_name) {
                            if let Some(reg_effects) = self.registries.get(reg_name.as_str()) {
                                self.site_rows(rows, pkg, func, line, &format!("{}.call", reg_name), reg_effects);
                                return;
                            }
                        }
                    }
                }
                self.trait_site(rows, pkg, func, line, name, resolved.as_deref());
            }
            ExprKind::StaticCall { name, site, .. } => {
                let resolved = site.borrow().clone();
                self.trait_site(rows, pkg, func, line, name, resolved.as_deref());
            }
            _ => {}
        }
    }

    fn trait_site(&mut self, rows: &mut Vec<Row>, pkg: &str, func: &str, line: usize, name: &str, resolved: Option<&str>) {
        if let Some(impl_fn) = resolved.filter(|f| self.effects.contains_key(f)) {
            // The receiver's type is known: the call is a call of that impl function.
            let effects = self.callee_effects(impl_fn);
            self.site_rows(rows, pkg, func, line, impl_fn, &effects);
            return;
        }
        // A `dyn` receiver or a type parameter (the site names no impl function), or no site: any impl of the method may
        // run, so the row carries the union of their effects (an upper bound) and the call is counted as unresolved
        // only when that union carries at least one evidence effect (B-1240).
        let trait_name = resolved.and_then(|s| s.split_once("::")).map(|(t, _)| t.to_string());
        let mut keys: Vec<&String> = self
            .trait_impls
            .keys()
            .filter(|key| key.split_once("::").is_some_and(|(t, m)| m == name && trait_name.as_deref().is_none_or(|tn| tn == t)))
            .collect();
        keys.sort();
        let mut any_evidence = false;
        for key in keys {
            let union: BTreeSet<String> = self.trait_impls[key].iter().flat_map(|i| self.callee_effects(i)).collect();
            let union: Vec<String> = union.into_iter().collect();
            if union.iter().any(|e| is_evidence_effect(e)) {
                any_evidence = true;
            }
            self.site_rows(rows, pkg, func, line, key, &union);
        }
        if any_evidence {
            self.unresolved += 1;
        }
    }
}

/// Every name a function binds: parameters, `let`, `var`, pair and field destructuring, `with`, and the binders of match patterns.
fn local_names(f: &FnDef) -> BTreeSet<String> {
    fn pat(p: &Pat, out: &mut BTreeSet<String>) {
        match p {
            Pat::Bind(n) => {
                out.insert(n.clone());
            }
            Pat::Variant { binds, .. } => out.extend(binds.iter().cloned()),
            Pat::Or(ps) | Pat::Nest { subs: ps, .. } => ps.iter().for_each(|p| pat(p, out)),
            Pat::Wild | Pat::Lit(..) => {}
        }
    }
    let mut out: BTreeSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
    let mut visit = |n: Node| match n {
        Node::Stmt(Stmt::Let { name, .. }) | Node::Stmt(Stmt::Var { name, .. }) => {
            out.insert(name.clone());
        }
        Node::Stmt(Stmt::LetPair { tx, rx, .. }) => {
            out.insert(tx.clone());
            out.insert(rx.clone());
        }
        Node::Stmt(Stmt::LetFields { fields, .. }) => out.extend(fields.iter().cloned()),
        Node::Expr(Expr { kind: ExprKind::With { name, .. }, .. }) => {
            out.insert(name.clone());
        }
        Node::Expr(Expr { kind: ExprKind::Match { arms, .. }, .. }) => arms.iter().for_each(|a| pat(&a.pat, &mut out)),
        Node::Expr(Expr { kind: ExprKind::Select { arms, .. }, .. }) => {
            for a in arms {
                if let crate::parser::SelectArmKind::Recv { bind, .. } | crate::parser::SelectArmKind::CtxDone { bind, .. } = &a.kind {
                    if bind != "_" {
                        out.insert(bind.clone());
                    }
                }
            }
        }
        Node::Expr(Expr { kind: ExprKind::Is { pat: p, .. }, .. }) => pat(p, &mut out),
        _ => {}
    };
    walk_block(&f.body, &mut visit);
    out
}

/// A `channel(n, Policy)` call that drops messages: the policy name.
fn dropping_channel(e: &Expr) -> Option<(&str, usize)> {
    if let ExprKind::Call { name, args, .. } = &e.kind {
        if name == "channel" {
            if let Some(Expr { kind: ExprKind::Var(p), .. }) = args.get(1) {
                if DROP_POLICIES.contains(&p.as_str()) {
                    return Some((p.as_str(), e.line));
                }
            }
        }
    }
    None
}

fn is_audit_elem_ty(t: &MiniTy) -> bool {
    matches!(t, MiniTy::Named(n, args) if n == AUDIT_ELEM && args.is_empty())
}

#[derive(Clone)]
enum MiniTy {
    Var(usize),
    Named(String, Vec<MiniTy>),
}

/// Lightweight per-function type unification to resolve the element type of `channel(n, Drop*)` calls even when no explicit
/// type annotation is written (e.g. `let (tx, rx) = channel(n, DropOldest)`).
struct ChanInfer<'a> {
    fns: &'a HashMap<&'a str, &'a FnDef>,
    structs: &'a HashMap<&'a str, &'a StructDef>,
    enums: &'a HashMap<&'a str, &'a EnumDef>,
    regs: &'a HashMap<&'a str, &'a RegistryDef>,
    links: Vec<Option<MiniTy>>,
    scopes: Vec<HashMap<String, MiniTy>>,
    ret: Option<MiniTy>,
    chans: Vec<(String, usize, MiniTy)>,
    pending_chan: Vec<(MiniTy, MiniTy)>,
    pending_try: Vec<(MiniTy, MiniTy)>,
    pending_field: Vec<(MiniTy, String, MiniTy)>,
}

impl<'a> ChanInfer<'a> {
    fn new(
        prog: &'a Program,
        fns: &'a HashMap<&'a str, &'a FnDef>,
        structs: &'a HashMap<&'a str, &'a StructDef>,
        enums: &'a HashMap<&'a str, &'a EnumDef>,
        regs: &'a HashMap<&'a str, &'a RegistryDef>,
        f: &'a FnDef,
    ) -> Self {
        let mut base = HashMap::new();
        for s in &prog.statics {
            let t = Self::ast_ty(&s.ty, &HashMap::new());
            base.insert(s.name.clone(), t);
        }
        let mut tp = HashMap::new();
        let mut links = Vec::new();
        for p in &f.tparams {
            let id = links.len();
            links.push(None);
            tp.insert(p.name.clone(), MiniTy::Var(id));
        }
        for p in &f.params {
            base.insert(p.name.clone(), Self::ast_ty(&p.ty, &tp));
        }
        let ret = f.ret.as_ref().map(|r| Self::ast_ty(r, &tp));
        ChanInfer {
            fns,
            structs,
            enums,
            regs,
            links,
            scopes: vec![base],
            ret,
            chans: Vec::new(),
            pending_chan: Vec::new(),
            pending_try: Vec::new(),
            pending_field: Vec::new(),
        }
    }

    fn ast_ty(t: &Type, tp: &HashMap<String, MiniTy>) -> MiniTy {
        if matches!(t.name.as_str(), "unique" | "borrow") && t.args.len() == 1 {
            return Self::ast_ty(&t.args[0], tp);
        }
        if t.args.is_empty() {
            if let Some(m) = tp.get(&t.name) {
                return m.clone();
            }
        }
        MiniTy::Named(t.name.clone(), t.args.iter().map(|a| Self::ast_ty(a, tp)).collect())
    }

    fn fresh(&mut self) -> MiniTy {
        let id = self.links.len();
        self.links.push(None);
        MiniTy::Var(id)
    }

    fn resolve(&self, t: &MiniTy) -> MiniTy {
        let mut cur = t.clone();
        let mut steps = 0usize;
        while let MiniTy::Var(id) = cur {
            if steps > self.links.len() {
                break;
            }
            steps += 1;
            match &self.links[id] {
                Some(next) => cur = next.clone(),
                None => break,
            }
        }
        cur
    }

    fn occurs(&self, id: usize, t: &MiniTy, depth: usize) -> bool {
        if depth > self.links.len() {
            return true;
        }
        match self.resolve(t) {
            MiniTy::Var(v) => v == id,
            MiniTy::Named(_, args) => args.iter().any(|a| self.occurs(id, a, depth + 1)),
        }
    }

    fn unify(&mut self, a: &MiniTy, b: &MiniTy) -> bool {
        let a = self.resolve(a);
        let b = self.resolve(b);
        match (a, b) {
            (MiniTy::Var(x), MiniTy::Var(y)) if x == y => false,
            (MiniTy::Var(id), other) | (other, MiniTy::Var(id)) => {
                if !self.occurs(id, &other, 0) {
                    self.links[id] = Some(other);
                    true
                } else {
                    false
                }
            }
            (MiniTy::Named(na, aa), MiniTy::Named(nb, bb)) if na == nb && aa.len() == bb.len() => {
                let mut changed = false;
                for (x, y) in aa.iter().zip(bb.iter()) {
                    changed |= self.unify(x, y);
                }
                changed
            }
            _ => false,
        }
    }

    fn lookup_var(&self, name: &str) -> Option<MiniTy> {
        self.scopes.iter().rev().find_map(|s| s.get(name).cloned())
    }

    fn is_local(&self, name: &str) -> bool {
        self.scopes.iter().skip(1).any(|s| s.contains_key(name))
    }

    fn bind(&mut self, name: String, ty: MiniTy) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, ty);
        }
    }

    fn bind_pat(&mut self, p: &Pat, ty: &MiniTy) {
        match p {
            Pat::Bind(n) => self.bind(n.clone(), ty.clone()),
            Pat::Variant { ty: vty, name: vname, binds } => {
                if vname == "Some" && binds.len() == 1 {
                    let inner = self.fresh();
                    self.unify(ty, &MiniTy::Named("Option".to_string(), vec![inner.clone()]));
                    self.bind(binds[0].clone(), inner);
                } else if vname == "None" {
                    let inner = self.fresh();
                    self.unify(ty, &MiniTy::Named("Option".to_string(), vec![inner]));
                } else if vname == "Ok" && binds.len() == 1 {
                    let err = self.fresh();
                    let ok = self.fresh();
                    self.unify(ty, &MiniTy::Named("Result".to_string(), vec![err, ok.clone()]));
                    self.bind(binds[0].clone(), ok);
                } else if vname == "Err" && binds.len() == 1 {
                    let err = self.fresh();
                    let ok = self.fresh();
                    self.unify(ty, &MiniTy::Named("Result".to_string(), vec![err.clone(), ok]));
                    self.bind(binds[0].clone(), err);
                } else {
                    let full = if vty.is_empty() { vname.clone() } else { format!("{}::{}", vty, vname) };
                    if let Some((ename, fields)) = self.find_variant(&full, vname) {
                        self.unify(ty, &MiniTy::Named(ename.to_string(), vec![]));
                        for (b, fty) in binds.iter().zip(fields.iter()) {
                            let m = Self::ast_ty(fty, &HashMap::new());
                            self.bind(b.clone(), m);
                        }
                    }
                }
            }
            Pat::Nest { ty: vty, name: vname, subs } => {
                if vname == "Some" && subs.len() == 1 {
                    let inner = self.fresh();
                    self.unify(ty, &MiniTy::Named("Option".to_string(), vec![inner.clone()]));
                    self.bind_pat(&subs[0], &inner);
                } else if vname == "Ok" && subs.len() == 1 {
                    let err = self.fresh();
                    let ok = self.fresh();
                    self.unify(ty, &MiniTy::Named("Result".to_string(), vec![err, ok.clone()]));
                    self.bind_pat(&subs[0], &ok);
                } else if vname == "Err" && subs.len() == 1 {
                    let err = self.fresh();
                    let ok = self.fresh();
                    self.unify(ty, &MiniTy::Named("Result".to_string(), vec![err.clone(), ok]));
                    self.bind_pat(&subs[0], &err);
                } else {
                    let full = if vty.is_empty() { vname.clone() } else { format!("{}::{}", vty, vname) };
                    if let Some((ename, fields)) = self.find_variant(&full, vname) {
                        self.unify(ty, &MiniTy::Named(ename.to_string(), vec![]));
                        for (sub, fty) in subs.iter().zip(fields.iter()) {
                            let m = Self::ast_ty(fty, &HashMap::new());
                            self.bind_pat(sub, &m);
                        }
                    }
                }
            }
            Pat::Or(ps) => {
                for sub in ps {
                    self.bind_pat(sub, ty);
                }
            }
            Pat::Wild | Pat::Lit(..) => {}
        }
    }

    fn find_variant(&self, full: &str, vname: &str) -> Option<(&'a str, &'a [Type])> {
        if let Some((ename, v)) = full.split_once("::") {
            if let Some(ed) = self.enums.get(ename) {
                if let Some((_, fields)) = ed.variants.iter().find(|(vn, _)| vn == v) {
                    return Some((ed.name.as_str(), fields.as_slice()));
                }
            }
        }
        let mut found = None;
        for ed in self.enums.values() {
            if let Some((_, fields)) = ed.variants.iter().find(|(vn, _)| vn == vname) {
                if found.is_some() {
                    return None;
                }
                found = Some((ed.name.as_str(), fields.as_slice()));
            }
        }
        found
    }

    fn infer_fn_call(&mut self, name: &str, arg_tys: &[MiniTy]) -> MiniTy {
        if let Some(callee) = self.fns.get(name) {
            let mut tp = HashMap::new();
            for p in &callee.tparams {
                tp.insert(p.name.clone(), self.fresh());
            }
            for (arg, param) in arg_tys.iter().zip(&callee.params) {
                let pty = Self::ast_ty(&param.ty, &tp);
                self.unify(arg, &pty);
            }
            return callee.ret.as_ref().map_or_else(|| MiniTy::Named("Unit".to_string(), vec![]), |r| Self::ast_ty(r, &tp));
        }
        self.fresh()
    }

    fn infer_block(&mut self, b: &Block) -> MiniTy {
        self.scopes.push(HashMap::new());
        for s in &b.stmts {
            self.infer_stmt(s);
        }
        let out = match &b.tail {
            Some(t) => self.infer_expr(t),
            None => MiniTy::Named("Unit".to_string(), vec![]),
        };
        self.scopes.pop();
        out
    }

    fn infer_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                let v = self.infer_expr(value);
                if let Some(t) = ty {
                    let ann = Self::ast_ty(t, &HashMap::new());
                    self.unify(&v, &ann);
                    self.bind(name.clone(), ann);
                } else {
                    self.bind(name.clone(), v);
                }
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                let v = self.infer_expr(value);
                let el = self.fresh();
                self.unify(&v, &MiniTy::Named("Channel".to_string(), vec![el.clone()]));
                self.bind(tx.clone(), MiniTy::Named("Sender".to_string(), vec![el.clone()]));
                self.bind(rx.clone(), MiniTy::Named("Receiver".to_string(), vec![el]));
            }
            Stmt::LetFields { ty, fields, value, .. } => {
                let v = self.infer_expr(value);
                self.unify(&v, &MiniTy::Named(ty.clone(), vec![]));
                if let Some(sd) = self.structs.get(ty.as_str()) {
                    for fname in fields {
                        let fty = sd
                            .fields
                            .iter()
                            .find(|(n, _)| n == fname)
                            .map(|(_, t)| Self::ast_ty(t, &HashMap::new()))
                            .unwrap_or_else(|| self.fresh());
                        self.bind(fname.clone(), fty);
                    }
                }
            }
            Stmt::SetVar { name, value, .. } => {
                let v = self.infer_expr(value);
                if let Some(cur) = self.lookup_var(name) {
                    self.unify(&cur, &v);
                }
            }
            Stmt::Assign { base, path, value, .. } => {
                let v = self.infer_expr(value);
                if let Some(mut cur) = self.lookup_var(base) {
                    for fname in path {
                        let next = self.fresh();
                        self.pending_field.push((cur, fname.clone(), next.clone()));
                        cur = next;
                    }
                    self.unify(&cur, &v);
                }
            }
            Stmt::IndexAssign { index, value, .. } => {
                self.infer_expr(index);
                self.infer_expr(value);
            }
            Stmt::Expr(e) | Stmt::Discard(e) => {
                self.infer_expr(e);
            }
            Stmt::Return(e, _) => {
                let v = self.infer_expr(e);
                if let Some(r) = self.ret.clone() {
                    self.unify(&v, &r);
                }
            }
            Stmt::While { cond, body, .. } => {
                self.infer_expr(cond);
                self.infer_block(body);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }

    fn infer_expr(&mut self, e: &Expr) -> MiniTy {
        match &e.kind {
            ExprKind::Int(..) => MiniTy::Named("Int".to_string(), vec![]),
            ExprKind::Float(_) => MiniTy::Named("Float".to_string(), vec![]),
            ExprKind::Str(_) => MiniTy::Named("Str".to_string(), vec![]),
            ExprKind::Bool(_) => MiniTy::Named("Bool".to_string(), vec![]),
            ExprKind::Var(n) => self.lookup_var(n).unwrap_or_else(|| self.fresh()),
            ExprKind::Call { name, args, .. } => {
                let arg_tys: Vec<MiniTy> = args.iter().map(|a| self.infer_expr(a)).collect();
                if let Some((pol, line)) = dropping_channel(e) {
                    let el = self.fresh();
                    self.chans.push((pol.to_string(), line, el.clone()));
                    return MiniTy::Named("Channel".to_string(), vec![el]);
                }
                match name.as_str() {
                    "send" | "__cls_audit_send" if arg_tys.len() == 2 => {
                        self.pending_chan.push((arg_tys[0].clone(), arg_tys[1].clone()));
                        MiniTy::Named("Result".to_string(), vec![MiniTy::Named("Full".to_string(), vec![]), MiniTy::Named("Unit".to_string(), vec![])])
                    }
                    "recv" if arg_tys.len() == 1 => {
                        let el = self.fresh();
                        self.pending_chan.push((arg_tys[0].clone(), el.clone()));
                        el
                    }
                    "try_recv" if arg_tys.len() == 1 => {
                        let el = self.fresh();
                        self.pending_chan.push((arg_tys[0].clone(), el.clone()));
                        MiniTy::Named("Option".to_string(), vec![el])
                    }
                    "Some" if arg_tys.len() == 1 => MiniTy::Named("Option".to_string(), vec![arg_tys[0].clone()]),
                    "None" => MiniTy::Named("Option".to_string(), vec![self.fresh()]),
                    "Ok" if arg_tys.len() == 1 => MiniTy::Named("Result".to_string(), vec![self.fresh(), arg_tys[0].clone()]),
                    "Err" if arg_tys.len() == 1 => MiniTy::Named("Result".to_string(), vec![arg_tys[0].clone(), self.fresh()]),
                    _ => self.infer_fn_call(name, &arg_tys),
                }
            }
            ExprKind::Spawn { name, args } => {
                let arg_tys: Vec<MiniTy> = args.iter().map(|a| self.infer_expr(a)).collect();
                let res = self.infer_fn_call(name, &arg_tys);
                MiniTy::Named("JoinHandle".to_string(), vec![res])
            }
            ExprKind::Variant { ty: vty, name: variant, args } => {
                let arg_tys: Vec<MiniTy> = args.iter().map(|a| self.infer_expr(a)).collect();
                let full = if vty.is_empty() { variant.clone() } else { format!("{}::{}", vty, variant) };
                if let Some((ename, fields)) = self.find_variant(&full, variant) {
                    for (a, fty) in arg_tys.iter().zip(fields.iter()) {
                        let m = Self::ast_ty(fty, &HashMap::new());
                        self.unify(a, &m);
                    }
                    MiniTy::Named(ename.to_string(), vec![])
                } else {
                    self.fresh()
                }
            }
            ExprKind::Method { recv, name, args, site } => {
                let recv_ty = self.infer_expr(recv);
                let arg_tys: Vec<MiniTy> = args.iter().map(|a| self.infer_expr(a)).collect();
                if name == "clone" && args.is_empty() {
                    return recv_ty;
                }
                if let Some(impl_fn) = site.borrow().as_deref() {
                    if self.fns.contains_key(impl_fn) {
                        let mut all = Vec::with_capacity(1 + arg_tys.len());
                        all.push(recv_ty);
                        all.extend(arg_tys);
                        return self.infer_fn_call(impl_fn, &all);
                    }
                }
                if name == "call" {
                    if let ExprKind::Var(r) = &recv.kind {
                        if !self.is_local(r) {
                            if let Some(reg) = self.regs.get(r.as_str()) {
                                for (a, p) in arg_tys.iter().zip(&reg.params) {
                                    let pt = Self::ast_ty(p, &HashMap::new());
                                    self.unify(a, &pt);
                                }
                                return MiniTy::Named("Option".to_string(), vec![Self::ast_ty(&reg.ret, &HashMap::new())]);
                            }
                        }
                    }
                }
                self.fresh()
            }
            ExprKind::StaticCall { name, args, site, .. } => {
                let arg_tys: Vec<MiniTy> = args.iter().map(|a| self.infer_expr(a)).collect();
                if let Some(impl_fn) = site.borrow().as_deref() {
                    if self.fns.contains_key(impl_fn) {
                        return self.infer_fn_call(impl_fn, &arg_tys);
                    }
                }
                let _ = name;
                self.fresh()
            }
            ExprKind::StructLit { name, fields } | ExprKind::NewIn { ty: name, fields, .. } => {
                let field_tys: Vec<(&str, MiniTy)> = fields.iter().map(|(k, v)| (k.as_str(), self.infer_expr(v))).collect();
                if let Some(sd) = self.structs.get(name.as_str()) {
                    for (fname, fval) in field_tys {
                        if let Some((_, fty)) = sd.fields.iter().find(|(n, _)| n == fname) {
                            let m = Self::ast_ty(fty, &HashMap::new());
                            self.unify(&fval, &m);
                        }
                    }
                }
                MiniTy::Named(name.clone(), vec![])
            }
            ExprKind::Field { base, name } => {
                let bty = self.infer_expr(base);
                let out = self.fresh();
                self.pending_field.push((bty, name.clone(), out.clone()));
                out
            }
            ExprKind::Try(inner, _) => {
                let ity = self.infer_expr(inner);
                let ok = self.fresh();
                self.pending_try.push((ity, ok.clone()));
                ok
            }
            ExprKind::If { cond, then, els } => {
                self.infer_expr(cond);
                let t = self.infer_block(then);
                if let Some(eb) = els {
                    let el = self.infer_block(eb);
                    self.unify(&t, &el);
                }
                t
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => self.infer_block(b),
            ExprKind::With { name, value, body, .. } => {
                let v = self.infer_expr(value);
                self.scopes.push(HashMap::new());
                self.bind(name.clone(), v);
                let out = self.infer_block(body);
                self.scopes.pop();
                out
            }
            ExprKind::Arena { budget, block, .. } => {
                if let Some(b) = budget {
                    self.infer_expr(b);
                }
                self.infer_block(block)
            }
            ExprKind::Match { scrut, arms } => {
                let sty = self.infer_expr(scrut);
                let mut res: Option<MiniTy> = None;
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    self.bind_pat(&arm.pat, &sty);
                    let aty = self.infer_expr(&arm.body);
                    self.scopes.pop();
                    if let Some(r) = &res {
                        self.unify(r, &aty);
                    } else {
                        res = Some(aty);
                    }
                }
                res.unwrap_or_else(|| self.fresh())
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms {
                    match &arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. } => {
                            self.infer_expr(chan);
                        }
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.infer_expr(chan);
                            self.infer_expr(val);
                        }
                        crate::parser::SelectArmKind::CtxDone { ctx, .. } => {
                            self.infer_expr(ctx);
                        }
                        crate::parser::SelectArmKind::After(ms) => {
                            self.infer_expr(ms);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                }
                let mut res: Option<MiniTy> = None;
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    match &arm.kind {
                        crate::parser::SelectArmKind::Recv { bind, chan } if bind != "_" => {
                            let cty = self.infer_expr(chan);
                            let el = self.fresh();
                            self.unify(&cty, &MiniTy::Named("Channel".to_string(), vec![el.clone()]));
                            self.bind(bind.clone(), el);
                        }
                        crate::parser::SelectArmKind::CtxDone { bind, .. } if bind != "_" => {
                            self.bind(bind.clone(), MiniTy::Named("CtxErr".to_string(), vec![]));
                        }
                        _ => {}
                    }
                    let aty = self.infer_expr(&arm.body);
                    self.scopes.pop();
                    if let Some(r) = &res {
                        self.unify(r, &aty);
                    } else {
                        res = Some(aty);
                    }
                }
                res.unwrap_or_else(|| self.fresh())
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.infer_expr(lhs);
                self.infer_expr(rhs);
                self.fresh()
            }
            ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) => {
                self.infer_expr(x);
                MiniTy::Named("Int".to_string(), vec![])
            }
            ExprKind::Not(x) => {
                self.infer_expr(x);
                MiniTy::Named("Bool".to_string(), vec![])
            }
            ExprKind::Is { scrut, .. } => {
                self.infer_expr(scrut);
                MiniTy::Named("Bool".to_string(), vec![])
            }
            ExprKind::Decode { target, arg } => {
                self.infer_expr(arg);
                Self::ast_ty(target, &HashMap::new())
            }
            ExprKind::VecLit(elems) => {
                let el = self.fresh();
                for x in elems {
                    let xt = self.infer_expr(x);
                    self.unify(&el, &xt);
                }
                MiniTy::Named("Vec".to_string(), vec![el])
            }
            ExprKind::Index { base, index } => {
                let bty = self.infer_expr(base);
                self.infer_expr(index);
                let el = self.fresh();
                self.unify(&bty, &MiniTy::Named("Vec".to_string(), vec![el.clone()]));
                el
            }
        }
    }

    fn solve(mut self, f: &FnDef) -> Vec<(String, usize)> {
        let tail_ty = self.infer_block(&f.body);
        if let Some(r) = self.ret.clone() {
            self.unify(&tail_ty, &r);
        }
        for _ in 0..16 {
            let mut progress = false;
            let pending_chan = self.pending_chan.clone();
            for (ch, el) in pending_chan {
                if let MiniTy::Named(n, args) = self.resolve(&ch) {
                    if matches!(n.as_str(), "Channel" | "Sender" | "Receiver") && args.len() == 1 {
                        progress |= self.unify(&args[0], &el);
                    }
                }
            }
            let pending_try = self.pending_try.clone();
            for (inner, ok) in pending_try {
                match self.resolve(&inner) {
                    MiniTy::Named(n, args) if n == "Result" && args.len() == 2 => {
                        progress |= self.unify(&args[1], &ok);
                    }
                    MiniTy::Named(n, args) if n == "Option" && args.len() == 1 => {
                        progress |= self.unify(&args[0], &ok);
                    }
                    _ => {}
                }
            }
            let pending_field = self.pending_field.clone();
            for (base, fname, res) in pending_field {
                if let MiniTy::Named(sname, _) = self.resolve(&base) {
                    if let Some(sd) = self.structs.get(sname.as_str()) {
                        if let Some((_, fty)) = sd.fields.iter().find(|(n, _)| n == &fname) {
                            let m = Self::ast_ty(fty, &HashMap::new());
                            progress |= self.unify(&m, &res);
                        }
                    }
                }
            }
            if !progress {
                break;
            }
        }
        self.chans
            .clone()
            .into_iter()
            .filter_map(|(pol, line, el)| {
                let resolved = self.resolve(&el);
                is_audit_elem_ty(&resolved).then_some((pol, line))
            })
            .collect()
    }
}

/// What a `discard` drops, by name: a call, a method, or `expression`.
fn discard_callee(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Call { name, .. } | ExprKind::Method { name, .. } | ExprKind::StaticCall { name, .. } => name.clone(),
        ExprKind::Try(inner, _) => discard_callee(inner),
        _ => "expression".to_string(),
    }
}

struct Options {
    json: bool,
    include_std_fns: bool,
    check_peers: Option<String>,
    diff: Option<String>,
    fail_on_widening: bool,
    classes: bool,
    path: Option<String>,
}

const USAGE: &str = "usage: caiman-proto --audit [--json] [--include-std-fns] [--check-peers FILE] <file.cm>\n       caiman-proto --audit --diff <base.json> [--json] [--fail-on-widening] [--check-peers FILE] <file.cm>\n       caiman-proto --audit --classes";

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        json: false,
        include_std_fns: false,
        check_peers: None,
        diff: None,
        fail_on_widening: false,
        classes: false,
        path: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => o.json = true,
            "--include-std-fns" => o.include_std_fns = true,
            "--classes" => o.classes = true,
            "--fail-on-widening" => o.fail_on_widening = true,
            "--check-peers" => o.check_peers = Some(it.next().ok_or("--check-peers needs a file")?.clone()),
            "--diff" => o.diff = Some(it.next().ok_or("--diff needs a baseline JSON file")?.clone()),
            s if s.starts_with("--") => return Err(format!("unknown option `{}`", s)),
            _ => {
                if o.path.replace(a.clone()).is_some() {
                    return Err("more than one program file".to_string());
                }
            }
        }
    }
    if o.fail_on_widening && o.diff.is_none() {
        return Err("--fail-on-widening requires --diff".to_string());
    }
    if o.classes && o.diff.is_some() {
        return Err("--classes cannot be combined with --diff".to_string());
    }
    Ok(o)
}

/// The peers file: one `host:port` per line, `#` starts a comment, blank lines are ignored. `Err` names the line.
fn read_peers(path: &str) -> Result<BTreeSet<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("error: cannot read peers file {}: {}", text_field(path), e))?;
    let mut set = BTreeSet::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        match line.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && !h.contains(char::is_whitespace) && !h.contains(':') && p.parse::<u16>().is_ok() => {
                set.insert(format!("{}:{}", h, p.parse::<u16>().unwrap_or(0)));
            }
            _ => return Err(format!("error: {}:{}: not a `host:port` line: `{}`", text_field(path), i + 1, text_field(line))),
        }
    }
    Ok(set)
}

/// Each manifest outside the repository's `std/` folder whose package is named `std` (probe p21: any manifest can say it), as a
/// path relative to the repository root. The root is the path of a file minus the `shown` path the line map gives it.
fn claim_std(loaded: &Loaded) -> BTreeSet<String> {
    let mut claims = BTreeSet::new();
    for f in loaded.world.files.iter().filter(|f| f.pkg == "std") {
        if f.shown == "std" || f.shown.starts_with("std/") {
            continue;
        }
        let (Some(dir), true) = (&f.dir, !f.shown.is_empty()) else { continue };
        let root = f.path.strip_suffix(f.shown.as_str()).unwrap_or("");
        let rel = dir.strip_prefix(root).unwrap_or(dir).trim_matches('/');
        if rel == "std" || rel.starts_with("std/") {
            continue;
        }
        claims.insert(if rel.is_empty() { "caiman.toml".to_string() } else { format!("{}/caiman.toml", rel) });
    }
    claims
}

fn infer_audit_effects(prog: &Program) -> BTreeMap<String, Vec<String>> {
    // The inferred effects of the private functions, from the checker's report on the program as the front end sees it.
    let mut checked = prog.clone();
    if patlower::run(&mut checked).is_ok() {
        types::resolve_param_variants(&mut checked);
        if types::normalise_modes(&mut checked).is_ok() && mono::lower_registries(&mut checked).is_ok() {
            mono::insert_coercions(&mut checked);
            return checker::check(&checked).inferred;
        }
    }
    BTreeMap::new()
}

pub fn main(args: &[String]) -> ExitCode {
    let opts = match parse_options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {}\n{}", e, USAGE);
            return ExitCode::from(2);
        }
    };
    if opts.classes {
        for (n, c) in NET_CLASSES {
            println!("class: {} {}", n, c);
        }
        return ExitCode::SUCCESS;
    }
    let Some(path) = opts.path.clone() else {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    };
    let base_model = match opts.diff.as_deref() {
        Some(base_path) => match read_baseline_json(base_path) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("{}", e);
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    let peers = match opts.check_peers.as_deref().map(read_peers) {
        Some(Err(e)) => {
            eprintln!("{}", e);
            return ExitCode::from(2);
        }
        Some(Ok(set)) => Some(set),
        None => None,
    };
    let loaded = match crate::load_or_exit(&path) {
        Ok(l) => l,
        Err(code) => return code,
    };
    // The audit of a program that does not compile is meaningless: the checks of a run decide first, the package rules that
    // need the types (E1501, E1502, E1407) included (lane 499).
    if let Err(diags) = crate::front_end_loaded(loaded.prog.clone(), &loaded.typed) {
        diag::emit(&diags, &path);
        return ExitCode::from(1);
    }
    let inferred = infer_audit_effects(&loaded.prog);
    let (rows, unresolved, failed) = collect(&loaded, &inferred, peers, opts.include_std_fns);
    let mut diff_widened = false;
    if let Some(base) = &base_model {
        let curr = AuditModel::from_rows(&rows);
        let exposed = manifest_exposed_fns(&loaded);
        let report = diff_models(base, &curr, &exposed);
        diff_widened = report.widened() > 0;
        print_diff(&report, opts.json);
    } else {
        print_listing(&rows, unresolved, opts.json);
    }
    // B-1238 (D2 of lane 477): the peer check judges literal peers only, so say once that C code behind `@foreign` is not covered.
    if opts.check_peers.is_some() {
        let foreign = rows.iter().filter(|r| r.kind == "foreign").count();
        if foreign > 0 {
            eprintln!("audit: note: --check-peers does not cover {} @foreign item(s): a connection made in C code is not a peer row (docs/spec/LANG_AUDIT.md section 3)", foreign);
        }
    }
    let exit_fail = failed || (opts.fail_on_widening && diff_widened);
    ExitCode::from(if exit_fail { 1 } else { 0 })
}

/// All rows (sorted), the count of unresolved trait-method calls, and whether a peer check failed.
fn collect(loaded: &Loaded, inferred: &BTreeMap<String, Vec<String>>, peers: Option<BTreeSet<String>>, include_std_fns: bool) -> (Vec<Row>, usize, bool) {
    let prog = &loaded.prog;
    let mut effects: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for f in &prog.fns {
        let set: BTreeSet<String> = match (&f.effects, f.is_pub, inferred.get(&f.name)) {
            (None, false, Some(inf)) => inf.iter().cloned().collect(),
            (decl, _, _) => decl.iter().flatten().cloned().collect(),
        };
        effects.insert(f.name.as_str(), set);
    }
    let mut trait_impls: HashMap<String, Vec<&str>> = HashMap::new();
    for t in &prog.traits {
        for m in &t.methods {
            for i in prog.trait_impls.iter().filter(|i| i.trait_name == t.name) {
                let name = format!("{}::{}[{}]", t.name, m.name, i.type_name);
                if let Some(f) = prog.fns.iter().find(|f| f.name == name) {
                    trait_impls.entry(format!("{}::{}", t.name, m.name)).or_default().push(f.name.as_str());
                }
            }
        }
    }
    let statics = prog.statics.iter().map(|s| (s.name.as_str(), &s.value)).collect();
    let registries = prog.registries.iter().map(|r| (r.name.as_str(), r.effects.as_slice())).collect();
    let fn_map: HashMap<&str, &FnDef> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();
    let struct_map: HashMap<&str, &StructDef> = prog.structs.iter().map(|s| (s.name.as_str(), s)).collect();
    let enum_map: HashMap<&str, &EnumDef> = prog.enums.iter().map(|e| (e.name.as_str(), e)).collect();
    let reg_map: HashMap<&str, &RegistryDef> = prog.registries.iter().map(|r| (r.name.as_str(), r)).collect();
    let mut cx = Ctx { loaded, effects, trait_impls, registries, statics, locals: BTreeSet::new(), peers, unresolved: 0 };
    let mut rows: Vec<Row> = Vec::new();
    if let Ok(graph) = crate::wirelower::evidence(prog.fns.iter()) {
        for r in graph {
            let (pkg,line) = locate(loaded,r.line);
            rows.push(Row::new("wire",&pkg,&r.provider,line,vec![
                ("root",r.root),("lifetime",r.lifetime),("lazy",r.lazy.to_string()),
                ("bind",r.bind.unwrap_or_default()),("dependencies",r.dependencies.join(",")),
            ]));
        }
    }
    let mut std_fns = 0usize;
    for f in &prog.fns {
        let (pkg, line) = locate(loaded, f.line);
        for a in &f.attrs {
            let source = match a.name.as_str() {
                "pure" => "@pure",
                "#pure_domain" => "pure_domain",
                _ => continue,
            };
            rows.push(Row::new("pure", &pkg, &f.name, line, vec![("source", source.into())]));
        }
        // A function in the foreign shim has a row like any other.
        let set = &cx.effects[f.name.as_str()];
        let source = if f.effects.is_none() && !f.is_pub && inferred.contains_key(&f.name) { "inferred" } else { "declared" };
        let eff = if set.is_empty() { "none".to_string() } else { set.iter().cloned().collect::<Vec<_>>().join(",") };
        let _ = set;
        if pkg == "std" && !include_std_fns {
            std_fns += 1;
        } else {
            rows.push(Row::new("fn", &pkg, &f.name, line, vec![("pub", yes_no(f.is_pub)), ("effects", eff), ("source", source.to_string())]));
        }
        if f.idempotent || f.nocancel {
            rows.push(Row::new("marker", &pkg, &f.name, line, vec![("idempotent", yes_no(f.idempotent)), ("nocancel", yes_no(f.nocancel))]));
        }
        cx.locals = local_names(f);
        {
            let mut visit = |n: Node| match n {
                Node::Expr(e) => cx.call(&mut rows, &pkg, &f.name, e),
                Node::Stmt(Stmt::Discard(e)) => {
                    let l = locate(loaded, e.line).1;
                    rows.push(Row::new("discard", &pkg, &f.name, l, vec![("line", l.to_string()), ("callee", discard_callee(e))]));
                }
                Node::Stmt(_) => {}
            };
            if f.bodyless {
                // The generated stop body of a `@foreign` function with no stand-in has no program text.
            } else {
                walk_block(&f.body, &mut visit);
            }
        }
        if !f.bodyless {
            let chans = ChanInfer::new(prog, &fn_map, &struct_map, &enum_map, &reg_map, f).solve(f);
            for (p, l) in chans {
                let l = locate(loaded, l).1;
                rows.push(Row::new("auditchan", &pkg, &f.name, l, vec![("line", l.to_string()), ("policy", p)]));
            }
        }
    }
    if std_fns > 0 {
        rows.push(Row::new("fns", "std", "", 0, vec![("count", std_fns.to_string())]));
    }
    let (frows, _) = foreign_rows_both(loaded);
    for (pkg, name, raw_text, text_line) in frows {
        let mut r = Row::new("foreign", &pkg, &name, usize::MAX, vec![]);
        r.raw = Some(raw_text);
        r.raw_text = Some(text_line);
        rows.push(r);
    }
    let mut reg_pkgs: BTreeSet<String> = loaded.world.files.iter().map(|f| f.pkg.clone()).collect();
    for m in &loaded.world.manifests {
        reg_pkgs.insert(m.name.clone());
    }
    for pkg in reg_pkgs {
        let fields = loaded
            .world
            .manifests
            .iter()
            .find(|m| m.name == pkg)
            .map(|m| m.classified_fields.clone())
            .unwrap_or_default();
        let fields_str = if fields.is_empty() { "none".to_string() } else { fields.join(",") };
        rows.push(Row::new("classified-fields", &pkg, "", 0, vec![("fields", fields_str)]));
    }
    for imp in &prog.impls {
        let (pkg, line) = locate(loaded, imp.line);
        let meta = crate::types::resolve_error_impl_meta(imp);
        let defaulted = match (meta.defaulted_retryable, meta.defaulted_personal) {
            (true, true) => "retryable,personal",
            (true, false) => "retryable",
            (false, true) => "personal",
            (false, false) => "none",
        };
        rows.push(Row::new(
            "error-meta",
            &pkg,
            "",
            line,
            vec![
                ("type", imp.type_name.clone()),
                ("code", meta.code),
                ("retryable", meta.retryable.to_string()),
                ("personal", meta.personal.to_string()),
                ("defaulted", defaulted.to_string()),
            ],
        ));
    }
    rows.sort_by(|a, b| (&a.package, &a.function, a.line, a.rank(), a.text()).cmp(&(&b.package, &b.function, b.line, b.rank(), b.text())));
    for c in claim_std(loaded) {
        let mut r = Row::new("claim-std", "", "", 0, vec![("manifest", c)]);
        r.package = String::new();
        rows.push(r);
    }
    let failed = rows.iter().any(|r| r.kind == "peer" && r.fields.iter().any(|(k, v)| *k == "peer-check" && v == "FAIL"));
    (rows, cx.unresolved, failed)
}

fn yes_no(b: bool) -> String {
    if b { "yes" } else { "no" }.to_string()
}

fn summary(rows: &[Row], unresolved: usize) -> Vec<(&'static str, usize)> {
    let n = |k: &str| rows.iter().filter(|r| r.kind == k).count();
    let folded: usize = rows.iter().filter(|r| r.kind == "fns").map(|r| r.fields[0].1.parse::<usize>().unwrap_or(0)).sum();
    vec![
        ("functions", n("fn") + folded),
        ("sites", n("site")),
        ("peers", n("peer")),
        ("foreign", n("foreign")),
        ("markers", n("marker")),
        ("discards", n("discard")),
        ("reveals", n("reveal")),
        ("compares", n("compare")),
        ("auditchans", n("auditchan")),
        ("claim-std", n("claim-std")),
        ("classified-fields", n("classified-fields")),
        ("unresolved-calls", unresolved),
    ]
}

/// Shared read-only audit collection helper (`P-LSP-2` single source of truth for `lsp_audit.rs` & `mcp.rs`).
pub fn collect_program_audit(
    loaded: &Loaded,
    peers: Option<BTreeSet<String>>,
    include_std_fns: bool,
) -> (Vec<AuditRow>, usize, bool) {
    let inferred = infer_audit_effects(&loaded.prog);
    collect(loaded, &inferred, peers, include_std_fns)
}

/// Shared summary counters for collected `AuditRow`s.
pub fn summary_of(rows: &[AuditRow], unresolved: usize) -> Vec<(&'static str, usize)> {
    summary(rows, unresolved)
}

/// Shared `caiman-audit-diff/1` JSON diff helper for `mcp.rs`.
pub fn diff_audit_json(
    base_json: &str,
    loaded: &Loaded,
    peers: Option<BTreeSet<String>>,
    include_std_fns: bool,
) -> Result<String, String> {
    let base = AuditModel::from_json_str(base_json)?;
    let (rows, _, _) = collect_program_audit(loaded, peers, include_std_fns);
    let curr = AuditModel::from_rows(&rows);
    let exposed = manifest_exposed_fns(loaded);
    let report = diff_models(&base, &curr, &exposed);
    Ok(format_diff_json(&report))
}

fn print_listing(rows: &[Row], unresolved: usize, json: bool) {
    let sum = summary(rows, unresolved);
    if json {
        let body: Vec<String> = rows.iter().map(|r| format!("  {}", r.json())).collect();
        let sorted: BTreeMap<&str, usize> = sum.iter().cloned().collect();
        let s = sorted.iter().map(|(k, v)| format!("{}: {}", json_str(k), v)).collect::<Vec<_>>().join(", ");
        println!("{{\"rows\": [{}{}], \"schema\": \"caiman-audit/1\", \"summary\": {{{}}}}}", if body.is_empty() { "" } else { "\n" }, body.join(",\n") + if body.is_empty() { "" } else { "\n" }, s);
    } else {
        for r in rows {
            println!("{}", r.text());
        }
        println!("audit: summary {}", sum.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(" "));
    }
}

// ---------- PV-3A: --audit --diff <base.json> (B-2289) ----------

enum JsonVal {
    Null,
    Bool,
    Num,
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        JsonParser { bytes: s.as_bytes(), pos: 0 }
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

    fn parse(&mut self) -> Result<JsonVal, String> {
        let v = self.parse_val(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("unexpected trailing content at byte {}", self.pos));
        }
        Ok(v)
    }

    fn parse_val(&mut self, depth: usize) -> Result<JsonVal, String> {
        if depth > 128 {
            return Err("JSON nesting exceeds limit".to_string());
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| "unexpected end of JSON".to_string())?;
        match b {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(JsonVal::Str),
            b't' => self.expect_lit(b"true", JsonVal::Bool),
            b'f' => self.expect_lit(b"false", JsonVal::Bool),
            b'n' => self.expect_lit(b"null", JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num(),
            _ => Err(format!("unexpected byte `{}` at byte {}", b as char, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid JSON literal at byte {}", self.pos))
        }
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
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
            _ => return Err(format!("invalid number at byte {}", start)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fraction at byte {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at byte {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(JsonVal::Num)
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err(format!("truncated \\u escape at byte {}", self.pos));
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|_| "invalid UTF-8 in \\u escape".to_string())?;
        let val = u16::from_str_radix(s, 16).map_err(|_| format!("invalid hex in \\u{}", s))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err("unterminated JSON string".to_string());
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
                                return Err("unpaired high surrogate in JSON string".to_string());
                            }
                            self.pos += 2;
                            let u2 = self.parse_hex4()?;
                            if !(0xdc00..=0xdfff).contains(&u2) {
                                return Err("invalid low surrogate in JSON string".to_string());
                            }
                            let cp = 0x10000 + (((u1 as u32 - 0xd800) << 10) | (u2 as u32 - 0xdc00));
                            let ch = char::from_u32(cp).ok_or_else(|| "invalid Unicode scalar".to_string())?;
                            out.push(ch);
                        } else if (0xdc00..=0xdfff).contains(&u1) {
                            return Err("unpaired low surrogate in JSON string".to_string());
                        } else {
                            let ch = char::from_u32(u1 as u32).ok_or_else(|| "invalid Unicode scalar".to_string())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err(format!("invalid JSON escape `\\{}`", esc as char)),
                }
            } else if b < 0x20 {
                return Err(format!("unescaped control byte 0x{:02x} in JSON string", b));
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                let ch = rest.chars().next().ok_or_else(|| "unexpected end of JSON string".to_string())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
    }

    fn parse_arr(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("expected `,` or `]` in array at byte {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected string key at byte {}", self.pos));
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected `:` after key `{}` at byte {}", key, self.pos));
            }
            self.pos += 1;
            let val = self.parse_val(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                _ => return Err(format!("expected `,` or `}}` in object at byte {}", self.pos)),
            }
        }
    }
}

#[derive(Default, Clone)]
struct FnAudit {
    is_pub: bool,
    effects: BTreeSet<String>,
}

#[derive(Default)]
struct AuditModel {
    fns: BTreeMap<(String, String), FnAudit>,
    foreign: BTreeMap<(String, String), String>,
    peers: BTreeMap<(String, String, String), Vec<(String, String)>>,
    markers: BTreeMap<(String, String), bool>,
    sensitive: BTreeMap<(&'static str, String, String), usize>,
    ctx_detaches: BTreeMap<(String, String, String), usize>,
    claim_std: BTreeMap<String, usize>,
}

fn parse_effects_field(s: &str) -> BTreeSet<String> {
    if s.is_empty() || s == "none" {
        BTreeSet::new()
    } else {
        s.split(',').filter(|e| !e.is_empty()).map(str::to_string).collect()
    }
}

fn req_str<'a>(obj: &'a BTreeMap<String, JsonVal>, key: &str) -> Result<&'a str, String> {
    match obj.get(key) {
        Some(JsonVal::Str(s)) => Ok(s.as_str()),
        _ => Err(format!("missing or non-string field `{}`", key)),
    }
}

impl AuditModel {
    fn from_rows(rows: &[Row]) -> Self {
        let mut m = AuditModel::default();
        for r in rows {
            let field = |k: &str| r.fields.iter().find(|(fk, _)| *fk == k).map(|(_, v)| v.as_str());
            match r.kind {
                "fn" => {
                    let is_pub = field("pub") == Some("yes");
                    let effects = parse_effects_field(field("effects").unwrap_or("none"));
                    m.fns.insert((r.package.clone(), r.function.clone()), FnAudit { is_pub, effects });
                }
                "foreign" => {
                    if let Some(t) = &r.raw {
                        m.foreign.insert((r.package.clone(), r.function.clone()), t.clone());
                    }
                }
                "peer" => {
                    let class = field("kind").unwrap_or("").to_string();
                    let host = field("host").unwrap_or("").to_string();
                    let port = field("port").unwrap_or("").to_string();
                    m.peers.entry((r.package.clone(), r.function.clone(), class)).or_default().push((host, port));
                }
                "marker" => {
                    let idem = field("idempotent") == Some("yes");
                    m.markers.insert((r.package.clone(), r.function.clone()), idem);
                }
                "discard" | "reveal" | "compare" | "auditchan" => {
                    *m.sensitive.entry((r.kind, r.package.clone(), r.function.clone())).or_insert(0) += 1;
                }
                "ctx-detach" => {
                    let reason = field("reason").unwrap_or("").to_string();
                    *m.ctx_detaches.entry((r.package.clone(), r.function.clone(), reason)).or_insert(0) += 1;
                }
                "claim-std" => {
                    if let Some(man) = field("manifest") {
                        *m.claim_std.entry(man.to_string()).or_insert(0) += 1;
                    }
                }
                _ => {}
            }
        }
        for v in m.peers.values_mut() {
            v.sort();
        }
        m
    }

    fn from_json_str(input: &str) -> Result<Self, String> {
        let root = JsonParser::new(input).parse()?;
        let JsonVal::Obj(map) = root else {
            return Err("baseline JSON must be an object".to_string());
        };
        match map.get("schema") {
            Some(JsonVal::Str(s)) if s == "caiman-audit/1" => {}
            Some(JsonVal::Str(s)) => return Err(format!("unsupported baseline schema `{}` (expected `caiman-audit/1`)", s)),
            _ => return Err("baseline JSON missing string `schema`".to_string()),
        }
        let Some(JsonVal::Arr(rows)) = map.get("rows") else {
            return Err("baseline JSON missing array `rows`".to_string());
        };
        let mut m = AuditModel::default();
        for (idx, item) in rows.iter().enumerate() {
            let JsonVal::Obj(obj) = item else {
                return Err(format!("baseline row {} is not an object", idx));
            };
            let kind = req_str(obj, "kind").map_err(|e| format!("baseline row {}: {}", idx, e))?;
            match kind {
                "fn" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let is_pub = req_str(obj, "pub").map_err(|e| format!("baseline row {}: {}", idx, e))? == "yes";
                    let effs = parse_effects_field(req_str(obj, "effects").map_err(|e| format!("baseline row {}: {}", idx, e))?);
                    m.fns.insert((pkg.to_string(), func.to_string()), FnAudit { is_pub, effects: effs });
                }
                "fns" | "site" | "classified-fields" | "error-meta" => {}
                "foreign" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let txt = req_str(obj, "text").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    m.foreign.insert((pkg.to_string(), func.to_string()), txt.to_string());
                }
                "peer" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let class = req_str(obj, "class").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let host = req_str(obj, "host").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let port = req_str(obj, "port").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    m.peers.entry((pkg.to_string(), func.to_string(), class.to_string())).or_default().push((host.to_string(), port.to_string()));
                }
                "marker" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let idem = req_str(obj, "idempotent").map_err(|e| format!("baseline row {}: {}", idx, e))? == "yes";
                    m.markers.insert((pkg.to_string(), func.to_string()), idem);
                }
                "discard" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    *m.sensitive.entry(("discard", pkg.to_string(), func.to_string())).or_insert(0) += 1;
                }
                "reveal" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    *m.sensitive.entry(("reveal", pkg.to_string(), func.to_string())).or_insert(0) += 1;
                }
                "compare" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    *m.sensitive.entry(("compare", pkg.to_string(), func.to_string())).or_insert(0) += 1;
                }
                "auditchan" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    *m.sensitive.entry(("auditchan", pkg.to_string(), func.to_string())).or_insert(0) += 1;
                }
                "ctx-detach" => {
                    let pkg = req_str(obj, "package").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let func = req_str(obj, "function").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    let reason = req_str(obj, "reason").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    *m.ctx_detaches.entry((pkg.to_string(), func.to_string(), reason.to_string())).or_insert(0) += 1;
                }
                "claim-std" => {
                    let man = req_str(obj, "manifest").map_err(|e| format!("baseline row {}: {}", idx, e))?;
                    *m.claim_std.entry(man.to_string()).or_insert(0) += 1;
                }
                other => return Err(format!("baseline row {}: unknown kind `{}`", idx, other)),
            }
        }
        for v in m.peers.values_mut() {
            v.sort();
        }
        Ok(m)
    }
}

fn read_baseline_json(path: &str) -> Result<AuditModel, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("error: cannot read baseline JSON {}: {}", text_field(path), e))?;
    AuditModel::from_json_str(&text).map_err(|e| format!("error: {}: {}", text_field(path), e))
}

fn manifest_exposed_fns(loaded: &Loaded) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for m in &loaded.world.manifests {
        for item in &m.exposes {
            if item != "*" {
                out.insert((m.name.clone(), item.clone()));
            }
        }
    }
    out
}

struct DiffItem {
    text: String,
    json: BTreeMap<&'static str, String>,
}

impl DiffItem {
    fn json_obj(&self) -> String {
        format!(
            "{{{}}}",
            self.json.iter().map(|(k, v)| format!("{}: {}", json_str(k), json_str(v))).collect::<Vec<_>>().join(", ")
        )
    }
}

struct DiffReport {
    added_or_widened: Vec<DiffItem>,
    narrowed: Vec<DiffItem>,
}

impl DiffReport {
    fn widened(&self) -> usize {
        self.added_or_widened.len()
    }

    fn narrowed_count(&self) -> usize {
        self.narrowed.len()
    }

    fn status(&self) -> &'static str {
        if !self.added_or_widened.is_empty() {
            "WIDENED"
        } else if !self.narrowed.is_empty() {
            "NARROWED"
        } else {
            "UNCHANGED"
        }
    }
}

fn join_set_or_none(s: &BTreeSet<String>) -> String {
    if s.is_empty() {
        "none".to_string()
    } else {
        s.iter().cloned().collect::<Vec<_>>().join(",")
    }
}

fn diff_models(base: &AuditModel, curr: &AuditModel, manifest_exposed: &BTreeSet<(String, String)>) -> DiffReport {
    let mut added_or_widened = Vec::new();
    let mut narrowed = Vec::new();

    // 1. Exposed fn effects
    let fn_keys: BTreeSet<&(String, String)> = base.fns.keys().chain(curr.fns.keys()).collect();
    for key in fn_keys {
        let (pkg, func) = key;
        let b = base.fns.get(key);
        let c = curr.fns.get(key);
        let b_exp = b.is_some_and(|x| x.is_pub) || manifest_exposed.contains(key);
        let c_exp = c.is_some_and(|x| x.is_pub) || manifest_exposed.contains(key);
        if !b_exp && !c_exp {
            continue;
        }
        let empty = BTreeSet::new();
        let b_effs = b.map_or(&empty, |x| &x.effects);
        let c_effs = c.map_or(&empty, |x| &x.effects);
        let (added, removed): (BTreeSet<String>, BTreeSet<String>) = match (b_exp, c_exp) {
            (false, true) => (c_effs.clone(), BTreeSet::new()),
            (true, false) => (BTreeSet::new(), b_effs.clone()),
            _ => (c_effs.difference(b_effs).cloned().collect(), b_effs.difference(c_effs).cloned().collect()),
        };
        if added.is_empty() && removed.is_empty() {
            continue;
        }
        let added_s = join_set_or_none(&added);
        let removed_s = join_set_or_none(&removed);
        let c_pub = c.is_some_and(|x| x.is_pub);
        let pub_s = yes_no(c_pub);
        let text = format!(
            "audit-diff: fn-effects {} {} pub={} added={} removed={}",
            text_field(pkg),
            text_field(func),
            pub_s,
            text_field(&added_s),
            text_field(&removed_s)
        );
        let mut json = BTreeMap::new();
        json.insert("added", added_s);
        json.insert("function", func.clone());
        json.insert("kind", "fn-effects".to_string());
        json.insert("package", pkg.clone());
        json.insert("pub", pub_s);
        json.insert("removed", removed_s);
        let item = DiffItem { text, json };
        if !added.is_empty() {
            added_or_widened.push(item);
        } else {
            narrowed.push(item);
        }
    }

    // 2. @foreign items
    let foreign_keys: BTreeSet<&(String, String)> = base.foreign.keys().chain(curr.foreign.keys()).collect();
    for key in foreign_keys {
        let (pkg, func) = key;
        match (base.foreign.get(key), curr.foreign.get(key)) {
            (None, Some(ct)) => {
                let text = format!("audit-diff: foreign added {} {}", text_field(pkg), text_field(ct));
                let mut json = BTreeMap::new();
                json.insert("change", "added".to_string());
                json.insert("function", func.clone());
                json.insert("kind", "foreign".to_string());
                json.insert("package", pkg.clone());
                json.insert("text", ct.clone());
                added_or_widened.push(DiffItem { text, json });
            }
            (Some(bt), None) => {
                let text = format!("audit-diff: foreign removed {} {}", text_field(pkg), text_field(bt));
                let mut json = BTreeMap::new();
                json.insert("change", "removed".to_string());
                json.insert("function", func.clone());
                json.insert("kind", "foreign".to_string());
                json.insert("package", pkg.clone());
                json.insert("text", bt.clone());
                narrowed.push(DiffItem { text, json });
            }
            (Some(bt), Some(ct)) if bt != ct => {
                let text = format!("audit-diff: foreign changed {} {}", text_field(pkg), text_field(ct));
                let mut json = BTreeMap::new();
                json.insert("change", "changed".to_string());
                json.insert("function", func.clone());
                json.insert("kind", "foreign".to_string());
                json.insert("package", pkg.clone());
                json.insert("text", ct.clone());
                added_or_widened.push(DiffItem { text, json });
            }
            _ => {}
        }
    }

    // 3. Network peers (multiset diff per (pkg, fn, class), pairing literal -> dynamic as `widened`)
    let peer_keys: BTreeSet<&(String, String, String)> = base.peers.keys().chain(curr.peers.keys()).collect();
    for key in peer_keys {
        let (pkg, func, class) = key;
        let b_list = base.peers.get(key).map_or(&[][..], Vec::as_slice);
        let c_list = curr.peers.get(key).map_or(&[][..], Vec::as_slice);
        let mut rem_base: Vec<(String, String)> = Vec::new();
        let mut rem_curr: Vec<(String, String)> = Vec::new();
        let (mut bi, mut ci) = (0usize, 0usize);
        while bi < b_list.len() && ci < c_list.len() {
            match b_list[bi].cmp(&c_list[ci]) {
                std::cmp::Ordering::Equal => {
                    bi += 1;
                    ci += 1;
                }
                std::cmp::Ordering::Less => {
                    rem_base.push(b_list[bi].clone());
                    bi += 1;
                }
                std::cmp::Ordering::Greater => {
                    rem_curr.push(c_list[ci].clone());
                    ci += 1;
                }
            }
        }
        rem_base.extend(b_list[bi..].iter().cloned());
        rem_curr.extend(c_list[ci..].iter().cloned());

        let is_lit = |hp: &(String, String)| hp.0 != "dynamic" && hp.1 != "dynamic";
        let mut used_base = vec![false; rem_base.len()];
        let mut used_curr = vec![false; rem_curr.len()];
        // Literal -> dynamic is widening.
        for (ci_idx, cp) in rem_curr.iter().enumerate() {
            if !is_lit(cp) {
                if let Some(bi_idx) = rem_base.iter().enumerate().position(|(i, bp)| !used_base[i] && is_lit(bp)) {
                    used_base[bi_idx] = true;
                    used_curr[ci_idx] = true;
                    let text = format!(
                        "audit-diff: peer widened {} {} kind={} host={} port={}",
                        text_field(pkg),
                        text_field(func),
                        text_field(class),
                        text_field(&cp.0),
                        text_field(&cp.1)
                    );
                    let mut json = BTreeMap::new();
                    json.insert("change", "widened".to_string());
                    json.insert("class", class.clone());
                    json.insert("function", func.clone());
                    json.insert("host", cp.0.clone());
                    json.insert("kind", "peer".to_string());
                    json.insert("package", pkg.clone());
                    json.insert("port", cp.1.clone());
                    added_or_widened.push(DiffItem { text, json });
                }
            }
        }
        // Dynamic -> literal is narrowing (the dynamic capability was removed in favor of a fixed peer).
        for (bi_idx, bp) in rem_base.iter().enumerate() {
            if !used_base[bi_idx] && !is_lit(bp) {
                if let Some(ci_idx) = rem_curr.iter().enumerate().position(|(i, cp)| !used_curr[i] && is_lit(cp)) {
                    used_base[bi_idx] = true;
                    used_curr[ci_idx] = true;
                    let text = format!(
                        "audit-diff: peer removed {} {} kind={} host={} port={}",
                        text_field(pkg),
                        text_field(func),
                        text_field(class),
                        text_field(&bp.0),
                        text_field(&bp.1)
                    );
                    let mut json = BTreeMap::new();
                    json.insert("change", "removed".to_string());
                    json.insert("class", class.clone());
                    json.insert("function", func.clone());
                    json.insert("host", bp.0.clone());
                    json.insert("kind", "peer".to_string());
                    json.insert("package", pkg.clone());
                    json.insert("port", bp.1.clone());
                    narrowed.push(DiffItem { text, json });
                }
            }
        }
        for (i, cp) in rem_curr.into_iter().enumerate() {
            if used_curr[i] {
                continue;
            }
            let text = format!(
                "audit-diff: peer added {} {} kind={} host={} port={}",
                text_field(pkg),
                text_field(func),
                text_field(class),
                text_field(&cp.0),
                text_field(&cp.1)
            );
            let mut json = BTreeMap::new();
            json.insert("change", "added".to_string());
            json.insert("class", class.clone());
            json.insert("function", func.clone());
            json.insert("host", cp.0);
            json.insert("kind", "peer".to_string());
            json.insert("package", pkg.clone());
            json.insert("port", cp.1);
            added_or_widened.push(DiffItem { text, json });
        }
        for (i, bp) in rem_base.into_iter().enumerate() {
            if used_base[i] {
                continue;
            }
            let text = format!(
                "audit-diff: peer removed {} {} kind={} host={} port={}",
                text_field(pkg),
                text_field(func),
                text_field(class),
                text_field(&bp.0),
                text_field(&bp.1)
            );
            let mut json = BTreeMap::new();
            json.insert("change", "removed".to_string());
            json.insert("class", class.clone());
            json.insert("function", func.clone());
            json.insert("host", bp.0);
            json.insert("kind", "peer".to_string());
            json.insert("package", pkg.clone());
            json.insert("port", bp.1);
            narrowed.push(DiffItem { text, json });
        }
    }

    // 4. Idempotent markers
    let marker_keys: BTreeSet<&(String, String)> = base.markers.keys().chain(curr.markers.keys()).collect();
    for key in marker_keys {
        let (pkg, func) = key;
        let b_idem = base.markers.get(key).copied().unwrap_or(false);
        let c_idem = curr.markers.get(key).copied().unwrap_or(false);
        if !b_idem && c_idem {
            let text = format!("audit-diff: marker added {} {} idempotent=yes", text_field(pkg), text_field(func));
            let mut json = BTreeMap::new();
            json.insert("change", "added".to_string());
            json.insert("function", func.clone());
            json.insert("idempotent", "yes".to_string());
            json.insert("kind", "marker".to_string());
            json.insert("package", pkg.clone());
            added_or_widened.push(DiffItem { text, json });
        } else if b_idem && !c_idem {
            let text = format!("audit-diff: marker removed {} {} idempotent=yes", text_field(pkg), text_field(func));
            let mut json = BTreeMap::new();
            json.insert("change", "removed".to_string());
            json.insert("function", func.clone());
            json.insert("idempotent", "yes".to_string());
            json.insert("kind", "marker".to_string());
            json.insert("package", pkg.clone());
            narrowed.push(DiffItem { text, json });
        }
    }

    // 5. Sensitive operations (discard, reveal, compare, auditchan)
    let sens_keys: BTreeSet<&(&'static str, String, String)> = base.sensitive.keys().chain(curr.sensitive.keys()).collect();
    for key in sens_keys {
        let (skind, pkg, func) = key;
        let bc = base.sensitive.get(key).copied().unwrap_or(0);
        let cc = curr.sensitive.get(key).copied().unwrap_or(0);
        for _ in bc..cc {
            let text = format!("audit-diff: sensitive added kind={} {} {}", skind, text_field(pkg), text_field(func));
            let mut json = BTreeMap::new();
            json.insert("change", "added".to_string());
            json.insert("function", func.clone());
            json.insert("kind", "sensitive".to_string());
            json.insert("package", pkg.clone());
            json.insert("sensitive_kind", (*skind).to_string());
            added_or_widened.push(DiffItem { text, json });
        }
        for _ in cc..bc {
            let text = format!("audit-diff: sensitive removed kind={} {} {}", skind, text_field(pkg), text_field(func));
            let mut json = BTreeMap::new();
            json.insert("change", "removed".to_string());
            json.insert("function", func.clone());
            json.insert("kind", "sensitive".to_string());
            json.insert("package", pkg.clone());
            json.insert("sensitive_kind", (*skind).to_string());
            narrowed.push(DiffItem { text, json });
        }
    }

    // 5b. ctx-detach sites
    let detach_keys: BTreeSet<&(String, String, String)> = base.ctx_detaches.keys().chain(curr.ctx_detaches.keys()).collect();
    for key in detach_keys {
        let (pkg, func, reason) = key;
        let bc = base.ctx_detaches.get(key).copied().unwrap_or(0);
        let cc = curr.ctx_detaches.get(key).copied().unwrap_or(0);
        let esc_reason = reason.replace('\\', "\\\\").replace('"', "\\\"");
        for _ in bc..cc {
            let text = format!(
                "audit-diff: sensitive added kind=ctx-detach {} {} reason=\"{}\"",
                text_field(pkg),
                text_field(func),
                escape_controls(&esc_reason)
            );
            let mut json = BTreeMap::new();
            json.insert("change", "added".to_string());
            json.insert("function", func.clone());
            json.insert("kind", "sensitive".to_string());
            json.insert("package", pkg.clone());
            json.insert("reason", reason.clone());
            json.insert("sensitive_kind", "ctx-detach".to_string());
            added_or_widened.push(DiffItem { text, json });
        }
        for _ in cc..bc {
            let text = format!(
                "audit-diff: sensitive removed kind=ctx-detach {} {} reason=\"{}\"",
                text_field(pkg),
                text_field(func),
                escape_controls(&esc_reason)
            );
            let mut json = BTreeMap::new();
            json.insert("change", "removed".to_string());
            json.insert("function", func.clone());
            json.insert("kind", "sensitive".to_string());
            json.insert("package", pkg.clone());
            json.insert("reason", reason.clone());
            json.insert("sensitive_kind", "ctx-detach".to_string());
            narrowed.push(DiffItem { text, json });
        }
    }

    // 6. claim-std manifests
    let claim_keys: BTreeSet<&String> = base.claim_std.keys().chain(curr.claim_std.keys()).collect();
    for man in claim_keys {
        let bc = base.claim_std.get(man).copied().unwrap_or(0);
        let cc = curr.claim_std.get(man).copied().unwrap_or(0);
        for _ in bc..cc {
            let text = format!("audit-diff: sensitive added kind=claim-std {}", text_field(man));
            let mut json = BTreeMap::new();
            json.insert("change", "added".to_string());
            json.insert("kind", "sensitive".to_string());
            json.insert("manifest", man.clone());
            json.insert("sensitive_kind", "claim-std".to_string());
            added_or_widened.push(DiffItem { text, json });
        }
        for _ in cc..bc {
            let text = format!("audit-diff: sensitive removed kind=claim-std {}", text_field(man));
            let mut json = BTreeMap::new();
            json.insert("change", "removed".to_string());
            json.insert("kind", "sensitive".to_string());
            json.insert("manifest", man.clone());
            json.insert("sensitive_kind", "claim-std".to_string());
            narrowed.push(DiffItem { text, json });
        }
    }

    added_or_widened.sort_by(|a, b| a.text.cmp(&b.text));
    narrowed.sort_by(|a, b| a.text.cmp(&b.text));
    DiffReport { added_or_widened, narrowed }
}

fn format_diff_json(report: &DiffReport) -> String {
    let widened = report.widened();
    let narrowed = report.narrowed_count();
    let status = report.status();
    let format_arr = |items: &[DiffItem]| -> String {
        if items.is_empty() {
            "[]".to_string()
        } else {
            let body: Vec<String> = items.iter().map(|i| format!("  {}", i.json_obj())).collect();
            format!("[\n{}\n]", body.join(",\n"))
        }
    };
    let a_json = format_arr(&report.added_or_widened);
    let n_json = format_arr(&report.narrowed);
    format!(
        "{{\"added_or_widened\": {}, \"narrowed\": {}, \"schema\": \"caiman-audit-diff/1\", \"status\": {}, \"summary\": {{\"narrowed\": {}, \"status\": {}, \"widened\": {}}}}}",
        a_json,
        n_json,
        json_str(status),
        narrowed,
        json_str(status),
        widened
    )
}

fn print_diff(report: &DiffReport, json: bool) {
    let widened = report.widened();
    let narrowed = report.narrowed_count();
    let status = report.status();
    if json {
        println!("{}", format_diff_json(report));
    } else {
        let mut lines: Vec<&str> = report.added_or_widened.iter().chain(&report.narrowed).map(|i| i.text.as_str()).collect();
        lines.sort();
        for l in lines {
            println!("{}", l);
        }
        println!("audit-diff: summary widened={} narrowed={} status={}", widened, narrowed, status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parser_rejects_malformed_and_parses_escapes() {
        assert!(AuditModel::from_json_str("").is_err());
        assert!(AuditModel::from_json_str("{bad").is_err());
        assert!(AuditModel::from_json_str("{\"schema\":\"other/1\",\"rows\":[]}").is_err());
        assert!(AuditModel::from_json_str("{\"schema\":\"caiman-audit/1\"}").is_err());
        assert!(AuditModel::from_json_str("{\"schema\":\"caiman-audit/1\",\"rows\":[1]}").is_err());
        let ok = "{\"rows\":[{\"effects\":\"Disk\",\"function\":\"f\\u0041\",\"kind\":\"fn\",\"package\":\"main\",\"pub\":\"yes\",\"source\":\"declared\"}],\"schema\":\"caiman-audit/1\",\"summary\":{}}";
        let m = AuditModel::from_json_str(ok).expect("valid caiman-audit/1");
        assert!(m.fns.contains_key(&("main".to_string(), "fA".to_string())));
    }

    #[test]
    fn diff_models_handles_claim_std_and_manifest_exposed() {
        let base = AuditModel::from_json_str("{\"rows\":[],\"schema\":\"caiman-audit/1\",\"summary\":{}}").unwrap();
        let curr_json = "{\"rows\":[{\"effects\":\"Disk\",\"function\":\"helper\",\"kind\":\"fn\",\"package\":\"app\",\"pub\":\"no\",\"source\":\"inferred\"},{\"kind\":\"claim-std\",\"manifest\":\"evil/caiman.toml\"}],\"schema\":\"caiman-audit/1\",\"summary\":{}}";
        let curr = AuditModel::from_json_str(curr_json).unwrap();
        let mut exposed = BTreeSet::new();
        exposed.insert(("app".to_string(), "helper".to_string()));
        let report = diff_models(&base, &curr, &exposed);
        assert_eq!(report.widened(), 2);
        assert_eq!(report.narrowed_count(), 0);
        assert_eq!(report.status(), "WIDENED");
        assert_eq!(report.added_or_widened[0].text, "audit-diff: fn-effects app helper pub=no added=Disk removed=none");
        assert_eq!(report.added_or_widened[1].text, "audit-diff: sensitive added kind=claim-std evil/caiman.toml");
    }

    #[test]
    fn b1361_audit_runs_resolve_param_variants_before_effect_check() {
        let src = r#"
enum Tag { Hit(Int) }
fn wrap[Tag](x: Int): Tag {
    let t = now();
    Tag::Hit(x + t)
}
pub fn main() with Clock {
    let _ = wrap[Tag](1);
}
"#;
        let prog = crate::parser::parse(src).expect("parse");
        // Verify `resolve_param_variants` converts `Tag::Hit(...)` from StaticCall to Variant in `audit` path.
        let mut checked = prog.clone();
        patlower::run(&mut checked).expect("patlower");
        assert!(matches!(
            checked.fns[0].body.tail.as_deref().map(|e| &e.kind),
            Some(ExprKind::StaticCall { ty, name, .. }) if ty == "Tag" && name == "Hit"
        ));
        types::resolve_param_variants(&mut checked);
        assert!(matches!(
            checked.fns[0].body.tail.as_deref().map(|e| &e.kind),
            Some(ExprKind::Variant { ty, name, .. }) if ty == "Tag" && name == "Hit"
        ));
        let inferred = infer_audit_effects(&prog);
        assert!(inferred.get("wrap").is_some_and(|e| e.iter().any(|x| x == "Clock")), "inferred={inferred:?}");
    }
}
