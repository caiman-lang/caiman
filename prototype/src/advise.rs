//! The pattern advisor spike (lane 389; docs/design/PATTERN_ADVISOR_SPIKE.md, DECISIONS 103.74 (2) and 117.389):
//! `caiman-proto --advise [--all] <file.cm>...` prints hints from three detectors that read the parsed AST with declared
//! types (`parser::parse`, before lower.rs and patlower.rs rewrite literal matches and `|` patterns). It is opt-in, changes
//! no other mode, exits 0 whatever it finds and adds no keyword, error code or warning code.
//!
//! The rules are `manual_try` (S1, P59), `state_never_built` and `state_wildcard` (S2, P64) and `type_code` (S3, P58). The
//! text of each is fixed in the pre-registration block of the design note. The walk covers function bodies only: test,
//! examples, bench and static items are not walked. The directive `// allow-hint: <rule> reason="..."` in the comment lines
//! directly above a function (an enum, a struct) silences that rule for that item.

use crate::parser::{self, Arm, BinOp, Block, Expr, ExprKind, Lit, Pat, Program, Stmt, Type};
use crate::pkg::{self, SrcFile, World};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::process::ExitCode;
use std::rc::Rc;

const RULES: [&str; 4] = ["manual_try", "state_never_built", "state_wildcard", "type_code"];

/// One hint. The derived order is the print order: shown path, line, rule.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Hint {
    path: String,
    line: usize,
    rule: &'static str,
    /// `fn`, `enum` or `struct`: what `name` is.
    kind: &'static str,
    name: String,
    what: String,
    fix: String,
    /// The line of the item (fn, enum, struct) whose comment lines may carry an `// allow-hint:`.
    item_line: usize,
}

impl Hint {
    fn render(&self) -> String {
        format!("{}:{}: hint[{}] in {} {}: {} (fix: {})", self.path, self.line, self.rule, self.kind, self.name, self.what, self.fix)
    }
}

/// A file of a loaded world, parsed once.
struct Unit {
    shown: String,
    pkg: String,
    prog: Option<Rc<Program>>,
    in_scope: bool,
}

/// What the whole run collects; sets, so a file reached from two entries counts once.
#[derive(Default)]
struct Acc {
    hints: BTreeSet<Hint>,
    allowed: BTreeSet<Hint>,
    bad_directives: BTreeSet<(String, usize)>,
    files: BTreeMap<String, usize>,
    not_parsed: BTreeSet<String>,
    silent: BTreeSet<(String, usize, String, usize)>,
    skipped_entries: usize,
}

/// `// allow-hint: <rule> reason="..."` lines of one file: the valid ones by line, the bad lines.
struct Directives {
    valid: HashMap<usize, String>,
    bad: Vec<usize>,
    lines: Vec<String>,
}

const DIRECTIVE: &str = "// allow-hint:";

fn directives(text: &str) -> Directives {
    let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    let mut d = Directives { valid: HashMap::new(), bad: Vec::new(), lines };
    for (i, l) in d.lines.iter().enumerate() {
        let Some(rest) = l.trim_start().strip_prefix(DIRECTIVE) else { continue };
        let rest = rest.trim();
        let rule = rest.split_whitespace().next().unwrap_or("");
        let reason = rest.find("reason=\"").and_then(|at| rest[at + 8..].find('"').map(|e| &rest[at + 8..at + 8 + e]));
        match reason {
            Some(r) if RULES.contains(&rule) && !r.trim().is_empty() => {
                d.valid.insert(i + 1, rule.to_string());
            }
            _ => d.bad.push(i + 1),
        }
    }
    d
}

impl Directives {
    /// A valid directive for `rule` in the run of `//` lines directly above line `item_line`.
    fn allows(&self, item_line: usize, rule: &str) -> bool {
        let mut l = item_line.saturating_sub(1);
        while l >= 1 && self.lines.get(l - 1).is_some_and(|s| s.trim_start().starts_with("//")) {
            if self.valid.get(&l).is_some_and(|r| r == rule) {
                return true;
            }
            l -= 1;
        }
        false
    }
}

/// The repository root of a file, as the loader finds it: the nearest parent that holds `.git`.
fn shown_of(path: &str) -> Option<String> {
    let canon = std::fs::canonicalize(path).ok()?;
    let mut dir = canon.parent();
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return Some(canon.strip_prefix(d).unwrap_or(&canon).to_string_lossy().replace('\\', "/"));
        }
        dir = d.parent();
    }
    Some(canon.to_string_lossy().replace('\\', "/"))
}

/// The name of a type without its mode marker and without a module prefix.
fn type_name(t: &Type) -> &str {
    match t.name.as_str() {
        "borrow" | "unique" | "own" | "var" if t.args.len() == 1 => type_name(&t.args[0]),
        n => short(n),
    }
}

fn short(n: &str) -> &str {
    n.rsplit('.').next().unwrap_or(n)
}

// ---------- the walker (one small recursion inside this module; parser.rs gets none) ----------

/// The facts of one world that the rules share: the declarations, read from every parsed file.
struct Decls<'a> {
    /// enum name -> the files that declare it (an index into the world's units)
    enums: HashMap<&'a str, Vec<usize>>,
    /// struct name -> its definitions; more than one makes the name ambiguous
    structs: HashMap<&'a str, Vec<(usize, &'a parser::StructDef)>>,
    /// function name -> declared return type name, None when the name is declared twice or has no declared type
    rets: HashMap<&'a str, Option<&'a str>>,
    /// the type code field names (`kind`, ...) that some struct declares with the type Int or Str
    code_fields: HashSet<&'a str>,
}

/// What the walk of all function bodies of a world collects for the rules that need the whole world.
#[derive(Default)]
struct Facts {
    hints: Vec<(usize, Hint)>,
    /// (enum, variant) pairs that some function body builds with `Enum::Variant`.
    built: HashSet<(String, String)>,
    /// enums that some match arm or `is` pattern of a function body names.
    inspected: HashSet<String>,
    /// the target types of `decode[T]` calls.
    decode: Vec<Type>,
    /// type_code: the literal compares of a code field whose struct is known, and the compares whose struct is not.
    compares: Vec<Compare>,
    silent: Vec<(String, usize, String)>,
}

/// One compare of a field with a literal: in package `pkg`, the field `field` of the struct `sname` against the literal `lit`.
struct Compare {
    pkg: String,
    sname: String,
    field: String,
    lit: String,
}

struct Walk<'a> {
    decls: &'a Decls<'a>,
    unit: usize,
    pkg: &'a str,
    fn_name: &'a str,
    fn_line: usize,
    shown: &'a str,
    in_try: u32,
    /// The first parameter, when the function has exactly two parameters of declared enum types (state_wildcard).
    first_enum_param: Option<&'a str>,
    env: HashMap<String, Option<String>>,
    facts: &'a mut Facts,
}

impl<'a> Walk<'a> {
    fn block(&mut self, b: &Block) {
        for s in &b.stmts {
            self.stmt(s);
        }
        if let Some(t) = &b.tail {
            self.expr(t);
        }
    }

    fn bind(&mut self, name: &str, ty: Option<String>) {
        self.env.insert(name.to_string(), ty);
    }

    /// The struct or enum type name an expression has, when its declarations say so.
    fn type_of(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Var(v) => self.env.get(v).cloned().flatten(),
            ExprKind::StructLit { name, .. } => Some(short(name).to_string()),
            ExprKind::Call { name, .. } => self.decls.rets.get(short(name)).copied().flatten().map(|s| s.to_string()),
            ExprKind::Field { base, name } => {
                let bt = self.type_of(base)?;
                let defs = self.decls.structs.get(bt.as_str())?;
                if defs.len() != 1 {
                    return None;
                }
                let (_, def) = defs[0];
                def.fields.iter().find(|(n, _)| n == name).map(|(_, t)| type_name(t).to_string())
            }
            _ => None,
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                self.expr(value);
                let t = ty.as_ref().map(|t| type_name(t).to_string()).or_else(|| self.type_of(value));
                self.bind(name, t);
            }
            Stmt::Expr(e) | Stmt::Return(e, _) | Stmt::Discard(e) => self.expr(e),
            Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } => self.expr(value),
            Stmt::IndexAssign { index, value, .. } => {
                self.expr(index);
                self.expr(value);
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                self.expr(value);
                self.bind(tx, None);
                self.bind(rx, None);
            }
            Stmt::LetFields { fields, value, .. } => {
                self.expr(value);
                for f in fields {
                    self.bind(f, None);
                }
            }
            Stmt::While { cond, body, .. } => {
                self.expr(cond);
                self.block(body);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }

    fn exprs(&mut self, es: &[Expr]) {
        for e in es {
            self.expr(e);
        }
    }

    fn expr(&mut self, e: &Expr) {
        self.on_expr(e);
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
            ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => self.exprs(args),
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Try(x, _) => self.expr(x),
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                self.block(then);
                if let Some(b) = els {
                    self.block(b);
                }
            }
            ExprKind::Block(b) => self.block(b),
            ExprKind::TryBlock(b) => {
                self.in_try += 1;
                self.block(b);
                self.in_try -= 1;
            }
            ExprKind::With { name, value, body, .. } => {
                self.expr(value);
                self.bind(name, None);
                self.block(body);
            }
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                for (_, f) in fields {
                    self.expr(f);
                }
            }
            ExprKind::Field { base, .. } => self.expr(base),
            ExprKind::Arena { name, budget, block } => {
                if let Some(b) = budget {
                    self.expr(b);
                }
                self.bind(name, None);
                self.block(block);
            }
            ExprKind::Decode { arg, .. } => self.expr(arg),
            ExprKind::Method { recv, args, .. } => {
                self.expr(recv);
                self.exprs(args);
            }
            ExprKind::Match { scrut, arms } => {
                self.expr(scrut);
                for a in arms {
                    self.pat_binds(&a.pat);
                    self.expr(&a.body);
                }
            }
            ExprKind::Select { arms, .. } => {
                for a in arms {
                    match &a.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. } => self.expr(chan),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.expr(chan);
                            self.expr(val);
                        }
                        crate::parser::SelectArmKind::CtxDone { ctx, .. } => self.expr(ctx),
                        crate::parser::SelectArmKind::After(ms) => self.expr(ms),
                        crate::parser::SelectArmKind::Default => {}
                    }
                }
                for a in arms {
                    if let crate::parser::SelectArmKind::Recv { bind, .. }
                    | crate::parser::SelectArmKind::CtxDone { bind, .. } = &a.kind
                    {
                        self.bind(bind, None);
                    }
                    self.expr(&a.body);
                }
            }
            ExprKind::Is { scrut, pat, .. } => {
                self.expr(scrut);
                self.pat_binds(pat);
            }
            ExprKind::VecLit(es) => self.exprs(es),
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
        }
    }

    /// The names a pattern binds hide any outer name of the same spelling, whose type is then not known.
    fn pat_binds(&mut self, p: &Pat) {
        match p {
            Pat::Bind(n) => self.bind(n, None),
            Pat::Variant { binds, .. } => {
                for b in binds {
                    self.bind(b, None);
                }
            }
            Pat::Or(ps) => ps.iter().for_each(|q| self.pat_binds(q)),
            Pat::Nest { subs, .. } => subs.iter().for_each(|q| self.pat_binds(q)),
            Pat::Wild | Pat::Lit(..) => {}
        }
    }

    /// The hook of the rules, called on every expression before its children.
    fn on_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Match { arms, .. } => {
                if self.in_try == 0 && is_manual_try(arms) {
                    self.hint(e.line, "manual_try", "this match yields the Ok value and returns the Err unchanged".to_string(), "write the scrutinee followed by `?` instead of the match");
                }
                if let ExprKind::Match { scrut, .. } = &e.kind {
                    let lits: Vec<String> = arms.iter().flat_map(|a| pat_literals(&a.pat)).collect();
                    if !lits.is_empty() {
                        self.code_compare(scrut, lits, e.line);
                    }
                }
                for a in arms {
                    note_inspected(&a.pat, &mut self.facts.inspected);
                    if let (Some(first), Pat::Wild, ExprKind::Var(v)) = (self.first_enum_param, &a.pat, &a.body.kind) {
                        if first == v {
                            let what = format!("the `_` arm returns the first parameter `{}`, so every pair the other arms do not name is silently ignored", first);
                            self.hint(a.line, "state_wildcard", what, "list the remaining pairs as explicit arms, so a new variant is a compile error (E1407)");
                        }
                    }
                }
            }
            ExprKind::Is { pat, .. } => note_inspected(pat, &mut self.facts.inspected),
            ExprKind::Binary { op: BinOp::Eq | BinOp::NotEq, lhs, rhs, .. } => {
                if let Some(l) = literal_key(rhs) {
                    self.code_compare(lhs, vec![l], e.line);
                } else if let Some(l) = literal_key(lhs) {
                    self.code_compare(rhs, vec![l], e.line);
                }
            }
            ExprKind::Variant { ty, name, .. } => {
                self.facts.built.insert((short(ty).to_string(), name.clone()));
            }
            ExprKind::Decode { target, .. } => self.facts.decode.push(target.clone()),
            _ => {}
        }
    }

    /// type_code: `field_expr` is read as `base.kind` (or another code word) and compared with the literals `lits`.
    fn code_compare(&mut self, field_expr: &Expr, lits: Vec<String>, line: usize) {
        let ExprKind::Field { base, name } = &field_expr.kind else { return };
        if !CODE_WORDS.contains(&name.as_str()) {
            return;
        }
        let known = self.type_of(base).and_then(|s| {
            let defs = self.decls.structs.get(s.as_str())?;
            let [(_, def)] = defs.as_slice() else { return None };
            Some(def.fields.iter().find(|(n, _)| n == name).map(|(_, t)| is_code_type(t)))
        });
        match known {
            Some(Some(true)) => {
                let sname = self.type_of(base).unwrap_or_default();
                for lit in lits {
                    self.facts.compares.push(Compare { pkg: self.pkg.to_string(), sname: sname.clone(), field: name.clone(), lit });
                }
            }
            Some(_) => {} // a struct that is known and a field that is no Int or Str code: nothing to say
            None if self.decls.code_fields.contains(name.as_str()) => self.facts.silent.push((self.shown.to_string(), line, name.clone())),
            None => {}
        }
    }

    fn hint(&mut self, line: usize, rule: &'static str, what: String, fix: &str) {
        let h = Hint { path: self.shown.to_string(), line, rule, kind: "fn", name: self.fn_name.to_string(), what, fix: fix.to_string(), item_line: self.fn_line };
        self.facts.hints.push((self.unit, h));
    }
}

// ---------- S1 manual_try (P59) ----------

/// `Ok(x) => x` and `Err(e) => { return Err(e); }`, in either order. An Err arm that does anything else with the error (a call
/// around it, a log, a `convert`) or an Ok arm that does anything else with the value is not the shape.
fn is_manual_try(arms: &[Arm]) -> bool {
    if arms.len() != 2 {
        return false;
    }
    let ok = |a: &Arm| matches!((&a.pat, &a.body.kind), (Pat::Variant { name, binds, ty }, ExprKind::Var(v)) if name == "Ok" && (ty.is_empty() || ty == "Result") && binds.len() == 1 && binds[0] == *v);
    let err = |a: &Arm| {
        let Pat::Variant { name, binds, ty } = &a.pat else { return false };
        if name != "Err" || !(ty.is_empty() || ty == "Result") || binds.len() != 1 {
            return false;
        }
        let ExprKind::Block(b) = &a.body.kind else { return false };
        let [Stmt::Return(r, _)] = b.stmts.as_slice() else { return false };
        b.tail.is_none() && matches!(&r.kind, ExprKind::Call { name, args, .. } if name == "Err" && matches!(args.as_slice(), [Expr { kind: ExprKind::Var(v), .. }] if *v == binds[0]))
    };
    (ok(&arms[0]) && err(&arms[1])) || (err(&arms[0]) && ok(&arms[1]))
}

// ---------- S2 state_machine (P64): state_never_built and state_wildcard ----------

/// Records the enums a pattern names (`Enum::V`, also inside `|` and nested patterns).
fn note_inspected(p: &Pat, into: &mut HashSet<String>) {
    match p {
        Pat::Variant { ty, .. } if !ty.is_empty() => {
            into.insert(short(ty).to_string());
        }
        Pat::Nest { ty, subs, .. } => {
            if !ty.is_empty() {
                into.insert(short(ty).to_string());
            }
            subs.iter().for_each(|q| note_inspected(q, into));
        }
        Pat::Or(ps) => ps.iter().for_each(|q| note_inspected(q, into)),
        _ => {}
    }
}

/// The type itself, without the mode markers `borrow`, `unique`, `own` and `var`.
fn base_type(t: &Type) -> &Type {
    match t.name.as_str() {
        "borrow" | "unique" | "own" | "var" if t.args.len() == 1 => base_type(&t.args[0]),
        _ => t,
    }
}

/// The names reachable from the target types of `decode[T]`: the targets, and transitively the field types of a struct and the
/// payload types of an enum among them. The data of a decoded value is built by the decoder, not by a function body.
fn decode_reach(units: &[Unit], targets: &[Type]) -> HashSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut work: Vec<&Type> = targets.iter().collect();
    while let Some(t) = work.pop() {
        work.extend(t.args.iter());
        let n = short(&t.name);
        if !seen.insert(n.to_string()) {
            continue;
        }
        for u in units {
            let Some(p) = &u.prog else { continue };
            for st in p.structs.iter().filter(|s| short(&s.name) == n) {
                work.extend(st.fields.iter().map(|(_, ft)| ft));
            }
            for en in p.enums.iter().filter(|e| short(&e.name) == n) {
                work.extend(en.variants.iter().flat_map(|(_, ts)| ts.iter()));
            }
        }
    }
    seen
}

/// `state_never_built`: an enum that some match or `is` inspects has a variant that no function body builds. Exempt: an enum
/// reached by a `decode[T]` target, and an enum that the manifest of its package exposes.
fn never_built(world: &World, units: &[Unit], facts: &mut Facts) {
    let reach = decode_reach(units, &facts.decode);
    let mut found: Vec<(usize, Hint)> = Vec::new();
    for (i, u) in units.iter().enumerate() {
        let Some(p) = &u.prog else { continue };
        let exposed = |n: &str| world.manifests.iter().any(|m| m.name == u.pkg && m.exposes.iter().any(|x| x == "*" || x == n));
        for en in &p.enums {
            let n = short(&en.name);
            if !facts.inspected.contains(n) || reach.contains(n) || exposed(n) {
                continue;
            }
            for (v, _) in &en.variants {
                if !facts.built.contains(&(n.to_string(), v.clone())) {
                    let what = format!("variant `{}` is matched but no function builds it", v);
                    let fix = "build it where it is meant to be reached, or delete the variant and its arm";
                    found.push((i, Hint { path: u.shown.clone(), line: en.line, rule: "state_never_built", kind: "enum", name: n.to_string(), what, fix: fix.to_string(), item_line: en.line }));
                }
            }
        }
    }
    facts.hints.extend(found);
}

// ---------- S3 type_code (P58) ----------

const CODE_WORDS: [&str; 5] = ["kind", "type", "tag", "variant", "op"];

fn is_code_type(t: &Type) -> bool {
    t.args.is_empty() && (t.name == "Int" || t.name == "Str")
}

/// An `Int` or `Str` literal as a key, `i:7` or `s:text`.
fn literal_key(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Int(n, _) => Some(format!("i:{}", n)),
        ExprKind::Str(s) => Some(format!("s:{}", s)),
        ExprKind::Neg(x, _) => match &x.kind {
            ExprKind::Int(n, _) => Some(format!("i:-{}", n)),
            _ => None,
        },
        _ => None,
    }
}

/// The `Int` and `Str` literals of a match pattern (also inside `|`).
fn pat_literals(p: &Pat) -> Vec<String> {
    match p {
        Pat::Lit(Lit::Int(n), _) => vec![format!("i:{}", n)],
        Pat::Lit(Lit::Str(s), _) => vec![format!("s:{}", s)],
        Pat::Or(ps) => ps.iter().flat_map(pat_literals).collect(),
        _ => Vec::new(),
    }
}

fn show_literal(k: &str) -> String {
    match k.split_once(':') {
        Some(("s", t)) => format!("{:?}", t),
        Some((_, t)) => t.to_string(),
        None => k.to_string(),
    }
}

/// `type_code`: a code field of a struct compared with two or more distinct literals inside one package; one hint per
/// (package, struct, field), at the struct. The sites whose struct could not be read were counted as silent in the walk.
fn type_codes(units: &[Unit], decls: &Decls, facts: &mut Facts) {
    let mut groups: BTreeMap<(&str, &str, &str), BTreeSet<&str>> = BTreeMap::new();
    for c in &facts.compares {
        groups.entry((c.pkg.as_str(), c.sname.as_str(), c.field.as_str())).or_default().insert(c.lit.as_str());
    }
    let mut found: Vec<(usize, Hint)> = Vec::new();
    for ((pkg, sname, field), lits) in groups {
        if lits.len() < 2 {
            continue;
        }
        let Some([(i, def)]) = decls.structs.get(sname).map(|v| v.as_slice()) else { continue };
        let shown: Vec<String> = lits.iter().take(6).map(|l| show_literal(l)).collect();
        let what = format!("the field `{}` is compared with {} distinct literals ({}{}) in package `{}`", field, lits.len(), shown.join(", "), if lits.len() > 6 { ", ..." } else { "" }, pkg);
        let fix = "replace the field by an enum with payloads and one exhaustive match";
        found.push((*i, Hint { path: units[*i].shown.clone(), line: def.line, rule: "type_code", kind: "struct", name: sname.to_string(), what, fix: fix.to_string(), item_line: def.line }));
    }
    facts.hints.extend(found);
}

// ---------- the driver ----------

fn collect_decls<'a>(units: &'a [Unit]) -> Decls<'a> {
    let mut d = Decls { enums: HashMap::new(), structs: HashMap::new(), rets: HashMap::new(), code_fields: HashSet::new() };
    for (i, u) in units.iter().enumerate() {
        let Some(p) = &u.prog else { continue };
        for e in &p.enums {
            d.enums.entry(short(&e.name)).or_default().push(i);
        }
        for s in &p.structs {
            d.structs.entry(short(&s.name)).or_default().push((i, s));
            for (fname, ft) in &s.fields {
                if CODE_WORDS.contains(&fname.as_str()) && is_code_type(ft) {
                    d.code_fields.insert(CODE_WORDS.iter().find(|w| **w == fname.as_str()).copied().unwrap_or(""));
                }
            }
        }
        for f in &p.fns {
            let ret = f.ret.as_ref().map(type_name);
            match d.rets.get(short(&f.name)) {
                None => {
                    d.rets.insert(short(&f.name), ret);
                }
                Some(_) => {
                    d.rets.insert(short(&f.name), None);
                }
            }
        }
    }
    d
}

fn analyse_world(world: &World, all: bool, cache: &mut HashMap<String, (Option<Rc<Program>>, usize)>, acc: &mut Acc) {
    let mut units: Vec<Unit> = Vec::new();
    for f in &world.files {
        let SrcFile { path, shown, pkg, text, .. } = f;
        // The line count is that of the file on disk (the loader's text can add a final newline).
        let (prog, lines) = cache.entry(path.clone()).or_insert_with(|| (parser::parse(text).ok().map(Rc::new), std::fs::read(path).map_or_else(|_| text.matches('\n').count(), |b| b.iter().filter(|c| **c == b'\n').count()))).clone();
        let in_scope = all || world.manifests.iter().any(|m| &m.name == pkg);
        if in_scope {
            acc.files.insert(shown.clone(), lines);
            if prog.is_none() {
                acc.not_parsed.insert(shown.clone());
            }
        }
        units.push(Unit { shown: shown.clone(), pkg: pkg.clone(), prog, in_scope });
    }
    let decls = collect_decls(&units);
    let mut facts = Facts::default();
    for (i, u) in units.iter().enumerate() {
        let Some(p) = &u.prog else { continue };
        for f in &p.fns {
            let enum_param = |t: &Type| {
                let t = base_type(t);
                t.args.is_empty() && decls.enums.contains_key(short(&t.name))
            };
            let first_enum_param = match f.params.as_slice() {
                [a, b] if enum_param(&a.ty) && enum_param(&b.ty) => Some(a.name.as_str()),
                _ => None,
            };
            let mut w = Walk { decls: &decls, unit: i, pkg: &u.pkg, fn_name: &f.name, fn_line: f.line, shown: &u.shown, in_try: 0, first_enum_param, env: HashMap::new(), facts: &mut facts };
            for prm in &f.params {
                w.bind(&prm.name, Some(type_name(&prm.ty).to_string()));
            }
            w.block(&f.body);
        }
    }
    never_built(world, &units, &mut facts);
    type_codes(&units, &decls, &mut facts);
    let mut ordinal: HashMap<(String, usize, String), usize> = HashMap::new();
    for site in std::mem::take(&mut facts.silent) {
        let n = ordinal.entry(site.clone()).or_insert(0);
        *n += 1;
        if units.iter().any(|u| u.shown == site.0 && u.in_scope) {
            acc.silent.insert((site.0, site.1, site.2, *n));
        }
    }
    let texts: Vec<Directives> = world.files.iter().map(|f| directives(&f.text)).collect();
    for (i, d) in texts.iter().enumerate() {
        if units[i].in_scope {
            for l in &d.bad {
                acc.bad_directives.insert((units[i].shown.clone(), *l));
            }
        }
    }
    for (i, h) in facts.hints {
        if !units[i].in_scope {
            continue;
        }
        if texts[i].allows(h.item_line, h.rule) {
            acc.allowed.insert(h);
        } else {
            acc.hints.insert(h);
        }
    }
}

const USAGE: &str = "usage: caiman-proto --advise [--all] <file.cm>...";

/// `caiman-proto --advise [--all] <file.cm>...`: one line per hint, then one summary line. Exit 0 whatever the hints, 2 on usage.
pub fn advise_cli(args: &[String]) -> ExitCode {
    let all = args.iter().any(|a| a == "--all");
    let paths: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if paths.is_empty() || args.iter().any(|a| a.starts_with("--") && a != "--all") {
        eprintln!("{}", USAGE);
        return ExitCode::from(2);
    }
    let mut acc = Acc::default();
    let mut cache: HashMap<String, (Option<Rc<Program>>, usize)> = HashMap::new();
    for p in paths {
        match pkg::load(p) {
            Ok((world, _)) => {
                // The scope of the hints is the manifest packages. A named file whose own package has no manifest adds nothing
                // to the counts, so the summary alone would read as a clean run: say so on stderr (lane 563, B-1339).
                if !all && !world.files.first().is_some_and(|f| world.manifests.iter().any(|m| m.name == f.pkg)) {
                    eprintln!("advise: NOTE {} is in no manifest package, so no hint is checked for it (use --all to include it)", p);
                }
                analyse_world(&world, all, &mut cache, &mut acc)
            }
            Err(_) => {
                acc.skipped_entries += 1;
                if all {
                    if let (Some(shown), Ok(text)) = (shown_of(p), std::fs::read_to_string(p)) {
                        acc.files.insert(shown, text.matches('\n').count());
                    }
                }
            }
        }
    }
    let mut out = String::new();
    for h in &acc.hints {
        out.push_str(&h.render());
        out.push('\n');
    }
    for (p, l) in &acc.bad_directives {
        out.push_str(&format!("advise: bad directive at {}:{}\n", p, l));
    }
    let per_rule: Vec<String> = RULES.iter().map(|r| format!("{} {}", r, acc.hints.iter().filter(|h| h.rule == *r).count())).collect();
    out.push_str(&format!(
        "advise: {} files, {} lines, {} hints ({}), {} allowed, {} silent, {} skipped\n",
        acc.files.len(),
        acc.files.values().sum::<usize>(),
        acc.hints.len(),
        per_rule.join(", "),
        acc.allowed.len(),
        acc.silent.len(),
        acc.skipped_entries + acc.not_parsed.len()
    ));
    print!("{}", out);
    ExitCode::SUCCESS
}
