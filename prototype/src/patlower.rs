//! Or-patterns and nested patterns, desugared before the checks (lane 153; DECISIONS 117.153 P1, P2).
//!
//! The parser accepts `E::A | E::B =>`, `Err(Why::NoUnit)` and `Outer::W(Bad)`; this pass runs first in the front end
//! and rewrites them to the flat forms the checker, the interpreter, the MIR and the C emitter already know, so none of
//! them sees `Pat::Or` or `Pat::Nest`. The checker then checks the flat form: a nested match that misses a variant is
//! E1407 on the inner `match`, an unknown nested name is E1413 or E1412, as at the top level (R-MAT-2, R-MAT-5).
//!
//! - A `match` with a rich arm becomes nested flat matches by column specialisation: the arms that start with the same
//!   variant share one flat arm whose payload slots are fresh names (`p#N`), and a row that is a catch-all in that column
//!   is copied into every group in source order. A binder inside a nested slot is `let n = p#N;` at the start of the arm
//!   body. A row whose body is reached by no path is E1408 (R-MAT-4). An arm body is copied once per alternative of an
//!   or-pattern and once per variant group a catch-all row reaches.
//! - `x is P` with a nested `P` becomes the chain `x is Err(p#1) && p#1 is Why::NoUnit`: the binders of an `is` flow to
//!   the right through `&&` (R-MAT-7), so the checker and `lower.rs` need nothing new. `x is not P` is `!(chain)` and
//!   takes no binder. An or-pattern after `is` is E1406: write `x is A || x is B`.
//! - Alternatives of one or-pattern bind the same names, else E1406. Their types are compared only where a declaration
//!   gives them: two alternatives that are qualified variants of one user enum and bind one name to slots of different
//!   declared types are E1406 (B-936). Every other case (an unqualified variant, `Ok(x) | Err(x)`) is not compared here;
//!   the checker then types the body once per alternative, so a program whose body needs one type for `x` still fails.

use crate::parser::{Arm, BinOp, Block, Expr, ExprKind, Lit, Pat, Program, Stmt, Type};
use crate::testlower::{walk_block, walk_expr, Visit};
use std::collections::{BTreeMap, BTreeSet};

/// The most arm-body copies one `match` may make.
const MAX_COPIES: usize = 256;

thread_local! {
    /// The `let binder = column;` copies that a catch-all row made inside a variant group: (line, binder, column variable).
    static CATCHALL_LETS: std::cell::RefCell<Vec<(usize, String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A catch-all binder after a nested row on an owned value (B-938): the pass copies the row as `let rest = o;` into the
/// variant group, after the group's arm took `o` apart, and the checker reports that as E0102 about a name the user
/// never moved. The shape is refused, with its own message (the code is the checker's; no code is added).
///
/// The synthetic copy is recognised structurally (second fix round, B3-a): its variable carries a reserved line number,
/// `SYNTH_LINE + id`, which no source line can have and which indexes `CATCHALL_LETS`. An error is rewritten only when it
/// is the E0102 for that column whose own trailing line is a reserved number; any other error keeps the checker's text
/// (a reserved number inside it, as in `(moved at line N)`, is turned back to the row's real line). `unmark` does the same
/// to the program once the checks pass, so no later stage sees a reserved line.
///
/// Order and repeats (lane 434, B-946; DECISIONS 117.434): the checker sorted its diagnostics before this runs, when a
/// copy's diagnostic still carried its reserved line, so every rewritten message sat after all the others, and each copy
/// of a row made its own. When this function changed at least one message, it (1) drops a changed message that is
/// identical to an earlier one (a message it did not change is never dropped: two genuine messages with one text come
/// from one source line, and the copies of a duplicated arm body make them on purpose) and (2) puts the list in a stable
/// order by the trailing line of each message, read as the checker's `line_of` reads it; a message with no trailing line
/// follows the message before it. When it changed nothing, the list is returned as it came.
pub fn explain(errs: Vec<String>) -> Vec<String> {
    CATCHALL_LETS.with(|c| {
        let c = c.borrow();
        // One diagnostic after the rewrite, and whether the rewrite changed it.
        let rewrite = |e: &str| -> (String, bool) {
            let first = e.lines().next().unwrap_or("");
            if let Some(id) = trailing_line(first).and_then(|n| n.checked_sub(SYNTH_LINE)) {
                if let Some((line, binder, col)) = c.get(id) {
                    if first.starts_with(&format!("error[E0102]: `{}` is used after it was moved", col)) {
                        let shown = if col.contains('#') { "the matched value".to_string() } else { format!("`{}`", col) };
                        let text = format!(
                            "error[E0102]: the catch-all `{}` needs the whole of {}, but the nested rows above it took it apart and its payload cannot be moved twice (R-MAT-3) at line {}\nhelp: name the remaining variants instead of the catch-all `{}`, or match the inner value in a nested `match`",
                            binder, shown, line, binder
                        );
                        return (text, true);
                    }
                }
            }
            let text = restore_lines(e, &c);
            let changed = text != e;
            (text, changed)
        };
        let mut kept: Vec<String> = Vec::with_capacity(errs.len());
        let mut changed_any = false;
        for e in errs {
            let (text, changed) = rewrite(&e);
            if changed {
                changed_any = true;
                if kept.contains(&text) {
                    continue;
                }
            }
            kept.push(text);
        }
        if changed_any {
            // A message with no trailing line takes the key of the message before it (0 at the start).
            let mut key = 0usize;
            let mut keyed: Vec<(usize, String)> = kept
                .into_iter()
                .map(|m| {
                    key = trailing_line(m.lines().next().unwrap_or("")).unwrap_or(key);
                    (key, m)
                })
                .collect();
            keyed.sort_by_key(|k| k.0);
            kept = keyed.into_iter().map(|k| k.1).collect();
        }
        kept
    })
}

/// The reserved line numbers start here; a source file never has a billion lines.
const SYNTH_LINE: usize = 1_000_000_000;

/// The number after the last ` at line ` of a diagnostic's first line, when that is how the line ends.
fn trailing_line(first: &str) -> Option<usize> {
    let (_, n) = first.rsplit_once(" at line ")?;
    n.parse().ok()
}

/// Every `line N` in `text` with a reserved N becomes the real line of the catch-all row it stands for.
fn restore_lines(text: &str, c: &[(usize, String, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("line ") {
        let (head, tail) = rest.split_at(i + 5);
        out.push_str(head);
        let digits = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
        match tail[..digits].parse::<usize>() {
            Ok(n) if n >= SYNTH_LINE => out.push_str(&c.get(n - SYNTH_LINE).map_or(n, |t| t.0).to_string()),
            _ => out.push_str(&tail[..digits]),
        }
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

/// After the checks pass: the reserved lines of the synthetic copies go back to the catch-all rows' real lines.
pub fn unmark(prog: &mut Program) {
    let table = CATCHALL_LETS.with(|c| c.borrow().iter().map(|t| t.0).collect::<Vec<usize>>());
    if table.is_empty() {
        return;
    }
    struct Fix(Vec<usize>);
    impl Visit for Fix {
        fn expr(&mut self, e: &mut Expr) {
            if e.line >= SYNTH_LINE {
                e.line = self.0.get(e.line - SYNTH_LINE).copied().unwrap_or(0);
            }
        }
    }
    let mut fix = Fix(table);
    for f in &mut prog.fns {
        walk_block(&mut f.body, &mut fix);
    }
    for t in &mut prog.tests {
        walk_block(&mut t.body, &mut fix);
    }
}

/// The largest line carried by any function, statement, arm or expression of the program.
fn largest_line(prog: &mut Program) -> usize {
    struct Max(usize);
    impl Visit for Max {
        fn expr(&mut self, e: &mut Expr) {
            self.0 = self.0.max(e.line);
            if let ExprKind::Match { arms, .. } = &e.kind {
                self.0 = arms.iter().map(|a| a.line).fold(self.0, usize::max);
            }
        }
        fn block(&mut self, b: &mut Block) {
            for s in &b.stmts {
                let line = match s {
                    Stmt::Let { line, .. }
                    | Stmt::Assign { line, .. }
                    | Stmt::IndexAssign { line, .. }
                    | Stmt::LetPair { line, .. }
                    | Stmt::LetFields { line, .. }
                    | Stmt::Var { line, .. }
                    | Stmt::SetVar { line, .. }
                    | Stmt::While { line, .. }
                    | Stmt::Return(_, line)
                    | Stmt::Break(line)
                    | Stmt::Continue(line) => *line,
                    Stmt::Expr(e) | Stmt::Discard(e) => e.line,
                };
                self.0 = self.0.max(line);
            }
        }
    }
    let mut max = Max(0);
    for f in &mut prog.fns {
        max.0 = max.0.max(f.line);
        walk_block(&mut f.body, &mut max);
    }
    for t in &mut prog.tests {
        max.0 = max.0.max(t.line);
        walk_block(&mut t.body, &mut max);
    }
    max.0
}

/// B-948: the loader numbers the lines of all files of a program from one counter, so a real line can be in the
/// reserved range `SYNTH_LINE..` only when some line reaches it. A program whose largest line does is refused.
fn refuse_reserved_lines(prog: &mut Program) -> Result<(), Vec<String>> {
    let top = largest_line(prog);
    if top >= SYNTH_LINE {
        return Err(vec![format!(
            "error: parse error at line {}: a program has at most {} lines in all its files, because the lines from {} up are reserved for the copies of a catch-all row (B-948)",
            top,
            SYNTH_LINE - 1,
            SYNTH_LINE
        )]);
    }
    Ok(())
}

pub fn run(prog: &mut Program) -> Result<(), Vec<String>> {
    crate::mono::specialize_data(prog)?;
    CATCHALL_LETS.with(|c| c.borrow_mut().clear());
    refuse_reserved_lines(prog)?;
    // The first declaration of a name is the one the checker reads, and the prelude `Result` and `Option` are compared by
    // the scrutinee's type, not by a declaration (D2).
    let mut enums = Enums::new();
    for e in prog.enums.iter().filter(|e| e.name != "Result" && e.name != "Option") {
        enums.entry(e.name.clone()).or_insert_with(|| e.variants.clone());
    }
    let mut pass = Pass { errs: Vec::new(), next: 0, enums };
    for f in &mut prog.fns {
        walk_block(&mut f.body, &mut pass);
    }
    for t in &mut prog.tests {
        walk_block(&mut t.body, &mut pass);
    }
    if pass.errs.is_empty() {
        Ok(())
    } else {
        Err(pass.errs)
    }
}

fn rich(p: &Pat) -> bool {
    match p {
        Pat::Or(_) | Pat::Nest { .. } => true,
        Pat::Wild | Pat::Bind(_) | Pat::Lit(..) | Pat::Variant { .. } => false,
    }
}

struct Pass {
    errs: Vec<String>,
    next: usize,
    /// The user enums of the program: name to its variants and the declared payload types (B-936).
    enums: Enums,
}

/// The variants of a user enum with the payload types as declared.
type Enums = BTreeMap<String, Vec<(String, Vec<Type>)>>;

impl Visit for Pass {
    fn expr(&mut self, e: &mut Expr) {
        let line = e.line;
        match &mut e.kind {
            ExprKind::Match { scrut, arms } if arms.iter().any(|a| rich(&a.pat)) => {
                // The bodies first, so a copy of a body is already flat.
                walk_expr(scrut, self);
                for a in arms.iter_mut() {
                    walk_expr(&mut a.body, self);
                }
                let scrut = std::mem::replace(scrut, Box::new(Expr { line, kind: ExprKind::Bool(false) }));
                let arms = std::mem::take(arms);
                match self.match_expr(*scrut, arms, line) {
                    Ok(m) => *e = m,
                    Err(msg) => self.errs.push(msg),
                }
            }
            ExprKind::Is { pat, .. } if rich(pat) || matches!(pat, Pat::Lit(..)) => {
                let ExprKind::Is { scrut, pat, negated } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) else { unreachable!("matched an is") };
                match self.is_expr(*scrut, &pat, negated, line) {
                    Ok(c) => *e = c,
                    Err(msg) => self.errs.push(msg),
                }
            }
            _ => {}
        }
    }
}

fn diag(code: &str, msg: &str, line: usize) -> String {
    format!("error[{}]: {} at line {}", code, msg, line)
}

fn var(name: &str, line: usize) -> Expr {
    Expr { line, kind: ExprKind::Var(name.to_string()) }
}

fn names(p: &Pat, out: &mut BTreeSet<String>) {
    match p {
        Pat::Wild | Pat::Lit(..) => {}
        Pat::Bind(n) => {
            out.insert(n.clone());
        }
        Pat::Variant { binds, .. } => out.extend(binds.iter().filter(|b| *b != "_").cloned()),
        Pat::Nest { subs, .. } => subs.iter().for_each(|s| names(s, out)),
        Pat::Or(alts) => {
            if let Some(a) = alts.first() {
                names(a, out);
            }
        }
    }
}

/// E1403 when one binder name appears more than once along a single match path of a pattern (B-1689, B-1840, R-TYP-4).
fn check_dup_binds(p: &Pat, seen: &mut BTreeSet<String>, line: usize) -> Result<(), String> {
    match p {
        Pat::Wild | Pat::Lit(..) => Ok(()),
        Pat::Bind(n) => {
            if n != "_" && !seen.insert(n.clone()) {
                return Err(diag("E1403", &format!("binder `{}` is bound more than once in this pattern (R-TYP-4)", n), line));
            }
            Ok(())
        }
        Pat::Variant { binds, .. } => {
            for b in binds {
                if b != "_" && !seen.insert(b.clone()) {
                    return Err(diag("E1403", &format!("binder `{}` is bound more than once in this pattern (R-TYP-4)", b), line));
                }
            }
            Ok(())
        }
        Pat::Nest { subs, .. } => subs.iter().try_for_each(|s| check_dup_binds(s, seen, line)),
        Pat::Or(alts) => alts.iter().try_for_each(|a| {
            let mut branch = seen.clone();
            check_dup_binds(a, &mut branch, line)
        }),
    }
}

/// E1406 when the alternatives of an or-pattern (at any depth) bind different names (P1), or bind one name to slots of
/// different declared types where the alternatives are qualified variants of one user enum (B-936, lane 457 D2, B-1689).
fn check_or(p: &Pat, line: usize, enums: &Enums) -> Result<(), String> {
    match p {
        Pat::Nest { subs, .. } => subs.iter().try_for_each(|s| check_or(s, line, enums)),
        Pat::Or(alts) => {
            let sets: Vec<BTreeSet<String>> = alts
                .iter()
                .map(|a| {
                    let mut s = BTreeSet::new();
                    names(a, &mut s);
                    s
                })
                .collect();
            if let Some(bad) = sets.iter().find(|s| **s != sets[0]) {
                let show = |s: &BTreeSet<String>| if s.is_empty() { "nothing".to_string() } else { s.iter().map(|n| format!("`{}`", n)).collect::<Vec<_>>().join(", ") };
                return Err(diag("E1406", &format!("the alternatives of an or-pattern must bind the same names, but one binds {} and another binds {} (R-MAT-1)", show(&sets[0]), show(bad)), line));
            }
            for n in &sets[0] {
                check_slot_types(alts, n, line, enums)?;
            }
            alts.iter().try_for_each(|a| check_or(a, line, enums))
        }
        _ => Ok(()),
    }
}

/// A declared type as written, without a leading mode word (`unique`, `own`, `borrow`), and with `String` read as `Str`.
fn declared(t: &Type) -> String {
    if matches!(t.name.as_str(), "unique" | "own" | "borrow") && t.args.len() == 1 {
        return declared(&t.args[0]);
    }
    // The checker reads `String` as `Str` (types.rs `conv`), so one type has two spellings.
    let name = if t.name == "String" { "Str" } else { t.name.as_str() };
    if t.args.is_empty() {
        name.to_string()
    } else {
        format!("{}[{}]", name, t.args.iter().map(declared).collect::<Vec<_>>().join(", "))
    }
}

/// All `(enum, variant, declared_type)` pairs for every slot where `alt` (at any nesting depth) binds `n` in a qualified
/// variant of a user enum.
fn slot_types_in<'a>(alt: &'a Pat, n: &str, enums: &Enums, out: &mut Vec<(&'a str, &'a str, String)>) {
    match alt {
        Pat::Variant { ty, name, binds } => {
            if let Some(payload) = enums.get(ty.as_str()).and_then(|vs| vs.iter().find(|(v, _)| v == name)).map(|(_, ps)| ps) {
                if payload.len() == binds.len() {
                    for (b, pt) in binds.iter().zip(payload.iter()) {
                        if b == n {
                            out.push((ty, name, declared(pt)));
                        }
                    }
                }
            }
        }
        Pat::Nest { ty, name, subs } => {
            if let Some(payload) = enums.get(ty.as_str()).and_then(|vs| vs.iter().find(|(v, _)| v == name)).map(|(_, ps)| ps) {
                if payload.len() == subs.len() {
                    for (sub, pt) in subs.iter().zip(payload.iter()) {
                        if matches!(sub, Pat::Bind(b) if b == n) {
                            out.push((ty, name, declared(pt)));
                        }
                    }
                }
            }
            for sub in subs {
                slot_types_in(sub, n, enums, out);
            }
        }
        Pat::Or(alts) => {
            for a in alts {
                slot_types_in(a, n, enums, out);
            }
        }
        Pat::Wild | Pat::Lit(..) | Pat::Bind(_) => {}
    }
}

/// B-936 / B-1689: two alternatives whose variants belong to one user enum bind `n` to slots of one declared type (at any depth).
fn check_slot_types(alts: &[Pat], n: &str, line: usize, enums: &Enums) -> Result<(), String> {
    let mut known: Vec<(&str, &str, String)> = Vec::new();
    for a in alts {
        slot_types_in(a, n, enums, &mut known);
    }
    for (i, b) in known.iter().enumerate() {
        if let Some(a) = known[..i].iter().find(|a| a.0 == b.0) {
            if a.2 != b.2 {
                let msg = format!(
                    "the alternatives of an or-pattern must bind `{}` with one type, but `{}::{}` holds `{}` and `{}::{}` holds `{}` (R-MAT-1)",
                    n, a.0, a.1, a.2, b.0, b.1, b.2
                );
                return Err(diag("E1406", &msg, line));
            }
        }
    }
    Ok(())
}

// ----- `x is P` -----

/// Synthetic projection used only by the generated tag/literal conjunction.
/// Neither '?' nor '#' can occur in a source identifier.
pub(crate) fn inspection(name: &str) -> bool {
    name.starts_with("p?_")
}

impl Pass {
    fn fresh(&mut self) -> String {
        self.next += 1;
        format!("p#{}", self.next)
    }

    fn is_expr(&mut self, scrut: Expr, pat: &Pat, negated: bool, line: usize) -> Result<Expr, String> {
        check_dup_binds(pat, &mut BTreeSet::new(), line)?;
        let mut bound = BTreeSet::new();
        names(pat, &mut bound);
        if negated && !bound.is_empty() {
            let list = bound.iter().map(|n| format!("`{}`", n)).collect::<Vec<_>>().join(", ");
            return Err(diag("E1414", &format!("{} bound by `is not` in a nested pattern: write a `match`, or test with `is` (R-MAT-7)", list), line));
        }
        let mut conj = Vec::new();
        self.is_chain(scrut, pat, line, bound.is_empty(), &mut conj)?;
        let all = and_all(conj);
        Ok(if negated { Expr { line, kind: ExprKind::Not(Box::new(all)) } } else { all })
    }

    /// `scrut is pat` as a list of conjuncts: one `is` per variant level, a `==` per literal.
    fn is_chain(&mut self, scrut: Expr, pat: &Pat, line: usize, inspect: bool, out: &mut Vec<Expr>) -> Result<(), String> {
        match pat {
            Pat::Or(_) => Err(diag("E1406", "an or-pattern is allowed only in the arm of a `match`; after `is` write `x is A || x is B` (R-MAT-1)", line)),
            Pat::Variant { .. } => {
                out.push(Expr { line, kind: ExprKind::Is { scrut: Box::new(scrut), pat: pat.clone(), negated: false } });
                Ok(())
            }
            Pat::Nest { ty, name, subs } => {
                let mut binds = Vec::new();
                let mut later = Vec::new();
                for s in subs {
                    match s {
                        Pat::Wild => binds.push("_".to_string()),
                        Pat::Bind(n) => binds.push(n.clone()),
                        other => {
                            // Retain the generated-name marker for binder scope checks.
                            let f = if inspect {
                                self.next += 1;
                                format!("p?_#{}", self.next)
                            } else {
                                self.fresh()
                            };
                            binds.push(f.clone());
                            later.push((f, other));
                        }
                    }
                }
                out.push(Expr { line, kind: ExprKind::Is { scrut: Box::new(scrut), pat: Pat::Variant { ty: ty.clone(), name: name.clone(), binds }, negated: false } });
                for (f, sub) in later {
                    self.is_chain(var(&f, line), sub, line, inspect, out)?;
                }
                Ok(())
            }
            Pat::Lit(l, site) => {
                let lit = match l {
                    Lit::Int(v) => ExprKind::Int(*v, site.clone()),
                    Lit::Float(x) => ExprKind::Float(*x),
                    Lit::Str(s) => ExprKind::Str(s.clone()),
                    Lit::Bool(b) => ExprKind::Bool(*b),
                };
                let rhs = Expr { line, kind: lit };
                out.push(Expr { line, kind: ExprKind::Binary { op: BinOp::Eq, lhs: Box::new(scrut), rhs: Box::new(rhs), ty: crate::parser::int_site() } });
                Ok(())
            }
            Pat::Wild | Pat::Bind(_) => Ok(()),
        }
    }
}

fn and_all(mut conj: Vec<Expr>) -> Expr {
    let mut acc = conj.remove(0);
    for c in conj {
        let line = c.line;
        acc = Expr { line, kind: ExprKind::Binary { op: BinOp::And, lhs: Box::new(acc), rhs: Box::new(c), ty: crate::parser::int_site() } };
    }
    acc
}

// ----- `match` -----

/// One arm (or one alternative of an arm) while the columns are specialised.
#[derive(Clone)]
struct Row {
    pats: Vec<Pat>,
    /// `let name = column variable;` at the start of the body.
    lets: Vec<(String, String, Option<usize>)>,
    body: Expr,
    arm: usize,
    line: usize,
}

struct Compile<'a> {
    pass: &'a mut Pass,
    used: Vec<bool>,
    copies: usize,
    err: Option<String>,
}

impl Pass {
    fn match_expr(&mut self, scrut: Expr, arms: Vec<Arm>, line: usize) -> Result<Expr, String> {
        for a in &arms {
            check_dup_binds(&a.pat, &mut BTreeSet::new(), a.line)?;
            check_or(&a.pat, a.line, &self.enums)?;
        }
        let lines: Vec<usize> = arms.iter().map(|a| a.line).collect();
        let rows: Vec<Row> = arms.into_iter().enumerate().map(|(i, a)| Row { pats: vec![a.pat], lets: Vec::new(), body: a.body, arm: i, line: a.line }).collect();
        let mut c = Compile { pass: self, used: vec![false; lines.len()], copies: 0, err: None };
        let out = c.compile(vec![scrut], rows, line);
        if let Some(e) = c.err {
            return Err(e);
        }
        if let Some(i) = c.used.iter().position(|u| !u) {
            return Err(diag("E1408", "this arm is unreachable: the arms before it already match every value it matches (R-MAT-4)", lines[i]));
        }
        Ok(out)
    }
}

fn irrefutable(p: &Pat) -> bool {
    matches!(p, Pat::Wild | Pat::Bind(_))
}

/// The same variant? The name and the number of slots decide; the enum is the first one written. A pattern with another
/// number of slots is a group of its own, and the checker reports it as E1403.
fn same_head(a: &Pat, b: &Pat) -> bool {
    match (enum_of(a), enum_of(b)) {
        (Some((_, x)), Some((_, y))) => x == y && subs_of(a).len() == subs_of(b).len(),
        _ => matches!((a, b), (Pat::Lit(x, _), Pat::Lit(y, _)) if x == y),
    }
}

/// The payload slots of a variant pattern as patterns.
fn subs_of(p: &Pat) -> Vec<Pat> {
    match p {
        Pat::Variant { binds, .. } => binds.iter().map(|b| if b == "_" { Pat::Wild } else { Pat::Bind(b.clone()) }).collect(),
        Pat::Nest { subs, .. } => subs.clone(),
        _ => Vec::new(),
    }
}

fn enum_of(p: &Pat) -> Option<(&str, &str)> {
    match p {
        Pat::Variant { ty, name, .. } | Pat::Nest { ty, name, .. } => Some((ty, name)),
        _ => None,
    }
}

impl Compile<'_> {
    fn fail(&mut self, msg: String) {
        self.err.get_or_insert(msg);
    }

    fn placeholder(line: usize) -> Expr {
        Expr { line, kind: ExprKind::Bool(false) }
    }

    /// Alternatives in the first column become separate rows (the body is copied).
    fn expand_or(&mut self, rows: Vec<Row>) -> Vec<Row> {
        let mut rows = rows;
        loop {
            if !rows.iter().any(|r| matches!(r.pats[0], Pat::Or(_))) {
                return rows;
            }
            let mut next = Vec::new();
            for r in rows {
                if let Pat::Or(alts) = &r.pats[0] {
                    for a in alts {
                        let mut c = r.clone();
                        c.pats[0] = a.clone();
                        self.copies += 1;
                        next.push(c);
                    }
                } else {
                    next.push(r);
                }
            }
            if self.copies > MAX_COPIES {
                self.fail(format!("error: parse error at line {}: this match expands to more than {} arm bodies; split the or-patterns or the nested patterns", next[0].line, MAX_COPIES));
                return Vec::new();
            }
            rows = next;
        }
    }

    fn wrap(&mut self, r: Row) -> Expr {
        self.used[r.arm] = true;
        self.copies += 1;
        if r.lets.is_empty() {
            return r.body;
        }
        let line = r.line;
        let stmts = r.lets.into_iter().map(|(n, v, mark)| Stmt::Let { name: n, ty: None, value: var(&v, mark.unwrap_or(line)), line }).collect();
        Expr { line, kind: ExprKind::Block(Block { stmts, tail: Some(Box::new(r.body)) }) }
    }

    /// The columns are scrutinee expressions (the first one, at the top, is the `match`'s own; the others are variables).
    fn compile(&mut self, cols: Vec<Expr>, rows: Vec<Row>, line: usize) -> Expr {
        if self.err.is_some() || rows.is_empty() {
            return Self::placeholder(line);
        }
        if cols.is_empty() {
            // The first row wins; the rows after it are unreachable on this path.
            return self.wrap(rows.into_iter().next().expect("rows is not empty"));
        }
        let rows = self.expand_or(rows);
        if rows.is_empty() || self.copies > MAX_COPIES {
            return Self::placeholder(line);
        }
        let mut cols = cols;
        let col = cols.remove(0);
        let all_plain = rows.iter().all(|r| irrefutable(&r.pats[0]));
        // A binder in a catch-all row is `let n = column;`, so the column must be a variable.
        let needs_var = all_plain || rows.iter().any(|r| matches!(r.pats[0], Pat::Bind(_)));
        let (prelude, cname, col) = self.as_var(col, needs_var, line);
        // Every row accepts anything in this column: drop it, naming the binders.
        if all_plain {
            let rows = rows.into_iter().map(|r| self.pop_bind(r, &cname)).collect();
            let rest = self.compile(cols, rows, line);
            return Self::with_prelude(prelude, rest, line);
        }
        let mut heads: Vec<Pat> = Vec::new();
        for r in &rows {
            if !irrefutable(&r.pats[0]) && !heads.iter().any(|h| same_head(h, &r.pats[0])) {
                heads.push(r.pats[0].clone());
            }
        }
        let mut arms = Vec::new();
        for head in &heads {
            let group: Vec<&Row> = rows.iter().filter(|r| irrefutable(&r.pats[0]) || same_head(head, &r.pats[0])).collect();
            let body = match head {
                Pat::Lit(..) => {
                    let sub: Vec<Row> = group.iter().map(|r| self.pop_bind((*r).clone(), &cname)).collect();
                    (head.clone(), self.compile(cols.clone(), sub, line))
                }
                _ => self.specialise(head, &group, &cols, &cname, line),
            };
            arms.push(Arm { pat: body.0, body: body.1, line });
        }
        let defaults: Vec<Row> = rows.iter().filter(|r| irrefutable(&r.pats[0])).cloned().collect();
        if !defaults.is_empty() {
            let binders = defaults.iter().filter(|r| matches!(r.pats[0], Pat::Bind(_))).count();
            let (pat, drows): (Pat, Vec<Row>) = if defaults.len() == 1 && binders == 1 {
                // A lone binder keeps its own name (the lookalike check of E1416 still sees it).
                let Pat::Bind(n) = defaults[0].pats[0].clone() else { unreachable!("one binder row") };
                let mut r = defaults[0].clone();
                r.pats.remove(0);
                (Pat::Bind(n), vec![r])
            } else if binders > 0 {
                let f = self.pass.fresh();
                let drows = defaults.into_iter().map(|r| self.pop_bind(r, &f)).collect();
                (Pat::Bind(f), drows)
            } else {
                let drows = defaults.into_iter().map(|r| self.pop_bind(r, &cname)).collect();
                (Pat::Wild, drows)
            };
            let body = self.compile(cols.clone(), drows, line);
            arms.push(Arm { pat, body, line });
        }
        let m = Expr { line, kind: ExprKind::Match { scrut: Box::new(col), arms } };
        Self::with_prelude(prelude, m, line)
    }

    /// The group of rows that start with `head` (or with a catch-all), as one flat arm over fresh payload names.
    fn specialise(&mut self, head: &Pat, group: &[&Row], cols: &[Expr], cname: &str, line: usize) -> (Pat, Expr) {
        let (ty0, name) = enum_of(head).expect("a variant head");
        let arity = subs_of(head).len();
        let mut ty = ty0.to_string();
        let mut sub_rows: Vec<Row> = Vec::new();
        for r in group {
            let mut r2 = (*r).clone();
            let first = r2.pats.remove(0);
            let subs = match enum_of(&first) {
                Some((t, _)) => {
                    let s = subs_of(&first);
                    if ty.is_empty() {
                        ty = t.to_string();
                    } else if !t.is_empty() && t != ty {
                        let ut = t.strip_suffix("$dyn").unwrap_or(t);
                        let uty = ty.strip_suffix("$dyn").unwrap_or(&ty);
                        self.fail(diag("E1406", &format!("pattern `{}::{}` does not match the enum `{}` of the arms before it (R-MAT-1)", ut, name, uty), r.line));
                    }
                    s
                }
                None => {
                    if let Pat::Bind(n) = &first {
                        let mark = (arity > 0).then(|| {
                            CATCHALL_LETS.with(|c| {
                                let mut c = c.borrow_mut();
                                c.push((r.line, n.clone(), cname.to_string()));
                                SYNTH_LINE + c.len() - 1
                            })
                        });
                        r2.lets.push((n.clone(), cname.to_string(), mark));
                    }
                    vec![Pat::Wild; arity]
                }
            };
            let mut pats = subs;
            pats.extend(r2.pats.drain(..));
            r2.pats = pats;
            sub_rows.push(r2);
        }
        if self.err.is_some() {
            return (Pat::Wild, Self::placeholder(line));
        }
        // A slot that every row leaves as `_` is `_` in the flat arm and has no column.
        let mut binds = Vec::new();
        let mut new_cols = Vec::new();
        let mut keep = Vec::new();
        for j in 0..arity {
            if sub_rows.iter().all(|r| matches!(r.pats[j], Pat::Wild)) {
                binds.push("_".to_string());
                keep.push(false);
            } else {
                let f = self.pass.fresh();
                new_cols.push(var(&f, line));
                binds.push(f);
                keep.push(true);
            }
        }
        for r in &mut sub_rows {
            let rest = r.pats.split_off(arity);
            let mut pats: Vec<Pat> = r.pats.iter().zip(&keep).filter(|(_, k)| **k).map(|(p, _)| p.clone()).collect();
            pats.extend(rest);
            r.pats = pats;
        }
        new_cols.extend(cols.iter().cloned());
        let body = self.compile(new_cols, sub_rows, line);
        (Pat::Variant { ty, name: name.to_string(), binds }, body)
    }

    /// Drop the first column of a row that is a catch-all there; a binder becomes a `let` of the column variable.
    fn pop_bind(&mut self, mut r: Row, cname: &str) -> Row {
        let first = r.pats.remove(0);
        if let Pat::Bind(n) = first {
            r.lets.push((n, cname.to_string(), None));
        }
        r
    }

    /// The column as a variable: its prelude statement (a `let p#N = scrut;`, when `needed`), its name, and the
    /// expression to match. A scrutinee expression that nothing binds stays the `match`'s own scrutinee.
    fn as_var(&mut self, col: Expr, needed: bool, line: usize) -> (Option<Stmt>, String, Expr) {
        if let ExprKind::Var(n) = &col.kind {
            let n = n.clone();
            return (None, n, col);
        }
        if !needed {
            return (None, String::new(), col);
        }
        let f = self.pass.fresh();
        let stmt = Stmt::Let { name: f.clone(), ty: None, value: col, line };
        (Some(stmt), f.clone(), var(&f, line))
    }

    fn with_prelude(prelude: Option<Stmt>, e: Expr, line: usize) -> Expr {
        match prelude {
            Some(s) => Expr { line, kind: ExprKind::Block(Block { stmts: vec![s], tail: Some(Box::new(e)) }) },
            None => e,
        }
    }
}

/// Lane 457 (DECISIONS 117.457, B-948): the reserved line range cannot collide with a real line.
#[cfg(test)]
mod pat457_tests {
    use super::*;
    use crate::parser::parse_at;

    /// Three lines; the statement is on the third, so the largest line of the program is `first + 2`.
    const THREE: &str = "pub fn main() {\n\n    print(1); }\n";

    fn run_at(src: &str, first: usize) -> Result<(), Vec<String>> {
        let mut prog = parse_at(src, first).expect("the program parses");
        run(&mut prog)
    }

    #[test]
    fn pat457_b948_the_last_line_below_the_range_is_accepted() {
        assert_eq!(run_at(THREE, SYNTH_LINE - 3), Ok(()));
    }

    #[test]
    fn pat457_b948_a_program_that_reaches_the_range_is_refused_with_a_parse_style_error() {
        let e = run_at(THREE, SYNTH_LINE - 2).expect_err("line 1_000_000_000 is reserved");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error: parse error at line 1000000000: "), "{}", e[0]);
        assert!(e[0].contains("999999999"), "{}", e[0]);
        assert!(!e[0].starts_with("error["), "no code is added: {}", e[0]);
    }

    #[test]
    fn pat457_b948_a_program_far_above_the_range_is_refused_at_its_largest_line() {
        let e = run_at(THREE, SYNTH_LINE + 500).expect_err("a line above the range is refused");
        assert!(e[0].starts_with("error: parse error at line 1000000502: "), "{}", e[0]);
    }

    #[test]
    fn pat457_b948_a_function_declared_in_the_range_is_refused_too() {
        let src = "pub fn main() {}\n\n\nfn g() {}\n";
        assert!(run_at(src, SYNTH_LINE - 4).is_ok(), "g is declared on line 999999999");
        let e = run_at(src, SYNTH_LINE - 3).expect_err("g is declared on line 1000000000");
        assert!(e[0].starts_with("error: parse error at line 1000000000: "), "{}", e[0]);
    }

    #[test]
    fn pat457_b948_a_match_arm_in_the_range_is_refused() {
        // The last arm and its body are on line 6 of 6.
        let src = "pub fn main() {}\nenum E { A, B }\nfn f(e: E): Int {\n    match e {\n        E::A => 1,\n        E::B => 2 }\n}\n";
        assert!(run_at(src, SYNTH_LINE - 6).is_ok(), "the last arm is on line 999999999");
        assert!(run_at(src, SYNTH_LINE - 5).is_err(), "the last arm is on line 1000000000");
    }

    #[test]
    fn pat457_b948_a_catch_all_after_nested_rows_at_a_high_first_line_keeps_its_own_message() {
        // m4 of lane 153 at a first line whose last line is 999999999: the copy's reserved line is not a real line.
        let src = "unique enum Msg { Data(Bytes), Stop }\nunique enum Outer { W(Msg), N(Int) }\nfn g(o: Outer): Int { match o { Outer::N(n) => n, _ => 0 } }\nfn f(o: Outer): Int { match o { Outer::W(Msg::Stop) => 1, rest => g(rest) } }\npub fn main() { print(f(Outer::N(5))); }\n";
        let prog = parse_at(src, SYNTH_LINE - 5).expect("parses");
        let e = crate::front_end_prog(prog).expect_err("the catch-all after a nested row on an owned value is refused");
        assert!(e.iter().any(|m| m.starts_with("error[E0102]: the catch-all `rest` needs the whole of `o`")), "{:?}", e);
        assert!(e.iter().all(|m| !m.contains("1000000")), "no reserved line leaks into a message: {:?}", e);
    }

    #[test]
    fn pat457_b948_a_genuine_e0102_below_the_range_keeps_the_checkers_text() {
        let src = "pub fn main() {\n    let b = bytes_new(2);\n    let c = b;\n    print(bytes_len(b));\n    print(bytes_len(c));\n}\n";
        let prog = parse_at(src, SYNTH_LINE - 7).expect("parses");
        let e = crate::front_end_prog(prog).expect_err("`b` is used after it was moved");
        assert!(e.iter().any(|m| m.starts_with("error[E0102]: `b` is used after it was moved")), "{:?}", e);
        assert!(e.iter().all(|m| !m.contains("the catch-all")), "{:?}", e);
    }
}

/// Lane 500 (DECISIONS 117.500, B-1688): the walker descends into the index and the value of an `IndexAssign`.
#[cfg(test)]
mod walk_index_assign_tests {
    use super::*;
    use crate::parser::parse_at;

    /// Every `line: N` number of the debug text of an expression (read without the walker under test).
    fn lines_in(dbg: &str) -> Vec<usize> {
        dbg.split("line: ").skip(1).filter_map(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()).collect()
    }

    fn main_body(prog: &Program) -> &Block {
        &prog.fns.iter().find(|f| f.name == "main").expect("main").body
    }

    #[test]
    fn walk_index_assign_largest_line_sees_an_arm_inside_the_value() {
        // The statement is on line 4 and the value's last arm on line 6: only the walk into the value reaches it.
        let src = "fn id(n: Int): Int { n }\npub fn main() {\n    var v = [0];\n    v[0] = id(match 1 {\n        1 => 1,\n        _ => 2 });\n}\n";
        let mut ok = parse_at(src, SYNTH_LINE - 6).expect("parses");
        assert_eq!(run(&mut ok), Ok(()), "the last line is 999999999");
        let mut prog = parse_at(src, SYNTH_LINE - 5).expect("parses");
        let e = run(&mut prog).expect_err("the arm in the value is on line 1000000000, which is reserved");
        assert!(e[0].starts_with("error: parse error at line 1000000000: "), "{}", e[0]);
        assert!(e[0].contains("(B-948)"), "{}", e[0]);
    }

    #[test]
    fn walk_index_assign_unmark_puts_the_real_lines_back_inside_the_value() {
        // A catch-all row after a nested row is copied with reserved lines; the match is the whole value of the assignment.
        let src = "enum Why { X, Y }\nenum T { P(Int, Why), Q }\nfn g(t: T): Int { match t { T::P(n, _) => n, T::Q => 0 } }\n\
                   pub fn main() {\n    var v = [0];\n    let y = T::Q;\n    v[0] = match y { T::P(s, Why::X) => s, z => g(z) + 1000 };\n}\n";
        let mut prog = parse_at(src, 1).expect("parses");
        run(&mut prog).expect("the patterns lower");
        let before = main_body(&prog).stmts.iter().filter_map(|s| if let Stmt::IndexAssign { value, .. } = s { Some(format!("{:?}", value)) } else { None }).next().expect("the assignment");
        assert!(lines_in(&before).iter().any(|l| *l >= SYNTH_LINE), "the copy of the catch-all row carries a reserved line: {before}");
        unmark(&mut prog);
        let after = main_body(&prog).stmts.iter().filter_map(|s| if let Stmt::IndexAssign { value, .. } = s { Some(format!("{:?}", value)) } else { None }).next().expect("the assignment");
        assert!(lines_in(&after).iter().all(|l| *l < SYNTH_LINE), "no reserved line is left in the value: {after}");
    }
}
