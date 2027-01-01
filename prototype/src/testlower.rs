//! Lowering of `test` and `examples` items to plain functions (lane 039, docs/design/TESTING_DESIGN_2.md section 5.2).
//!
//! A test unit becomes `fn __unit_K()`; `main` dispatches on `arg(0)`, so one program (and, in C, one binary) holds every
//! unit and each unit runs in its own process or fresh interpreter. `check e;` is rewritten into plain statements:
//! sub-expressions are bound once (let-insertion), a false result reports one unit record carrying the values and counts a
//! failure, and the unit exits 1 at the end when any check failed. Nothing here touches the checkers: the lowered program
//! goes through the normal front end, so a test is checked exactly like the code it tests.
//!
//! Call chains (M3, B-507): in a test body the arguments of a call that is a comparison operand, an `is` scrutinee or the
//! whole check are bound too, up to `CHAIN_LEVELS` levels, each once in evaluation order (`bind_args`). So a failing
//! `check a(b(c(x))) == y` reports `c(x)`, `b(c(x))`, `a(b(c(x)))` and `y`. Only where the parameter keeps the value
//! readable after the call (`bindable`); examples rows are lowered as before.
//!
//! Result protocol (lane 144 R3): each report is one call of the internal builtin `__unit`, which both engines turn into
//! a typed record (testrun.rs reads it; a Str value is quoted, see interp.rs `quote_text`):
//!   `__unit("check", <check source>, "fail", <line>, <label>, <value>, ...)`   a failed check
//!   `__unit("err", "?", "err", <line>, "err", <error>)`   the test ended on `?` with an `Err`
//!   `__unit("todo", <message>, "todo", <line>)`           a `fn f(..) = todo;` ran (parser.rs)
//!   `__unit("ret", <row text>, "ret", <line>)`            an examples row returned (a `panics` row passes only when this is absent)

use crate::parser::*;
use std::collections::{HashMap, HashSet};

/// Which source construct a unit comes from.
pub enum Source<'a> {
    Test(&'a TestDef),
    Row(&'a ExamplesDef, &'a ExRow),
    /// The measurement loop of one `bench` row (lane 049); the unit reads `arg(1)` = N and `arg(2)` = mode (0 call, 1 setup only).
    Bench(&'a ExamplesDef, &'a ExRow),
    /// The value unit of one bench row (lane 050, `--seeds`): one call, its result reported as a `ret` record labelled `value`, then the `=> want` check; run under the interpreter once per seed and once in C.
    Seed(&'a ExamplesDef, &'a ExRow),
    /// The open-loop unit of one bench row (lane 050, `--rate`): reads arg(1) = number of calls; the schedule comes from CAIMAN_BENCH_RATE.
    Rate(&'a ExamplesDef, &'a ExRow),
}

pub struct UnitSpec<'a> {
    pub id: usize,
    pub src: Source<'a>,
}

pub fn unit_fn(id: usize) -> String {
    format!("__unit_{}", id)
}

pub(crate) fn ex(line: usize, kind: ExprKind) -> Expr {
    Expr { line, kind }
}
pub(crate) fn var(line: usize, n: &str) -> Expr {
    ex(line, ExprKind::Var(n.to_string()))
}
pub(crate) fn int(line: usize, n: i64) -> Expr {
    ex(line, ExprKind::Int(n, int_site()))
}
pub(crate) fn string(line: usize, s: &str) -> Expr {
    ex(line, ExprKind::Str(s.to_string()))
}
pub(crate) fn call(line: usize, name: &str, args: Vec<Expr>) -> Expr {
    ex(line, ExprKind::Call { name: name.to_string(), args, inst: crate::parser::inst_site() })
}
pub(crate) fn stmt_call(line: usize, name: &str, args: Vec<Expr>) -> Stmt {
    Stmt::Expr(call(line, name, args))
}
pub(crate) fn block(stmts: Vec<Stmt>, tail: Option<Expr>) -> Block {
    Block { stmts, tail: tail.map(Box::new) }
}
fn binary(line: usize, op: BinOp, l: Expr, r: Expr) -> Expr {
    ex(line, ExprKind::Binary { op, lhs: Box::new(l), rhs: Box::new(r), ty: int_site() })
}

// ---------------------------------------------------------------------------------------------------------------
// Source text of an expression (the labels in a failure report).

fn op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::NotEq => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BitAnd => "&",
        BinOp::BitOr => "|",
        BinOp::BitXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

fn pat_text(p: &Pat) -> String {
    match p {
        Pat::Wild => "_".to_string(),
        Pat::Bind(n) => n.clone(),
        Pat::Lit(l, _) => match l {
            Lit::Int(n) => n.to_string(),
            Lit::Float(x) => format!("{:?}", x),
            Lit::Str(t) => format!("{:?}", t),
            Lit::Bool(b) => b.to_string(),
        },
        Pat::Variant { ty, name, binds } => {
            let head = if ty.is_empty() || ty == "Result" { name.clone() } else { format!("{}::{}", ty, name) };
            if binds.is_empty() {
                head
            } else {
                format!("{}({})", head, binds.join(", "))
            }
        }
        Pat::Nest { ty, name, subs } => {
            let head = if ty.is_empty() { name.clone() } else { format!("{}::{}", ty, name) };
            format!("{}({})", head, subs.iter().map(pat_text).collect::<Vec<_>>().join(", "))
        }
        Pat::Or(alts) => alts.iter().map(pat_text).collect::<Vec<_>>().join(" | "),
    }
}

/// A one-line rendering of an expression, close to what the author wrote. Compound forms with blocks are abbreviated.
pub fn expr_text(e: &Expr) -> String {
    let list = |v: &[Expr]| v.iter().map(expr_text).collect::<Vec<_>>().join(", ");
    match &e.kind {
        ExprKind::Index { base, index } => format!("{}[{}]", expr_text(base), expr_text(index)),
        ExprKind::VecLit(elems) => format!("[{}]", list(elems)),
        ExprKind::Int(n, _) => n.to_string(),
        ExprKind::Float(x) => format!("{:?}", x),
        ExprKind::Str(s) => format!("{:?}", s),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::Var(n) => n.clone(),
        ExprKind::Call { name, args, .. } => {
            if name.starts_with("__lam#") {
                "(<lambda>)".to_string()
            } else {
                format!("{}({})", name, list(args))
            }
        }
        ExprKind::Spawn { name, args } => format!("spawn {}({})", name, list(args)),
        ExprKind::Binary { op, lhs, rhs, .. } => format!("{} {} {}", expr_text(lhs), op_text(*op), expr_text(rhs)),
        ExprKind::Neg(x, _) => format!("-{}", expr_text(x)),
        ExprKind::Not(x) => format!("!{}", expr_text(x)),
        ExprKind::BitNot(x, _) => format!("~{}", expr_text(x)),
        ExprKind::Try(x, _) => format!("{}?", expr_text(x)),
        ExprKind::If { cond, .. } => format!("if {} {{ .. }}", expr_text(cond)),
        ExprKind::Block(_) => "{ .. }".to_string(),
        ExprKind::TryBlock(_) => "try { .. }".to_string(),
        ExprKind::StructLit { name, fields } => {
            let fs = fields.iter().map(|(n, v)| format!("{}: {}", n, expr_text(v))).collect::<Vec<_>>().join(", ");
            format!("{} {{ {} }}", name, fs)
        }
        ExprKind::Field { base, name } => format!("{}.{}", expr_text(base), name),
        ExprKind::Arena { name, .. } => format!("arena {} {{ .. }}", name),
        ExprKind::With { name, value, .. } => format!("with {} = {} {{ .. }}", name, expr_text(value)),
        ExprKind::NewIn { ty, region, .. } => format!("{}.new_in({}, ..)", ty, region),
        ExprKind::Decode { target, arg } => format!("decode[{}]({})", target.name, expr_text(arg)),
        ExprKind::Method { recv, name, args, .. } => format!("{}.{}({})", expr_text(recv), name, list(args)),
        ExprKind::StaticCall { ty, name, args, .. } => format!("{}::{}({})", ty, name, list(args)),
        ExprKind::Variant { ty, name, args } => {
            if args.is_empty() {
                format!("{}::{}", ty, name)
            } else {
                format!("{}::{}({})", ty, name, list(args))
            }
        }
        ExprKind::Match { scrut, .. } => format!("match {} {{ .. }}", expr_text(scrut)),
        ExprKind::Select { .. } => "select { .. }".to_string(),
        ExprKind::Is { scrut, pat, negated } => {
            format!("{} is {}{}", expr_text(scrut), if *negated { "not " } else { "" }, pat_text(pat))
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// A generic walker over the expressions and blocks of a body.

pub trait Visit {
    /// Called on every expression before its children.
    fn expr(&mut self, _e: &mut Expr) {}
    /// Called on every block after its children (the place to rewrite statements).
    fn block(&mut self, _b: &mut Block) {}
    /// Called around the body of a `for i in a..b` loop with the loop variable's name (`enter` true before the body).
    fn for_var(&mut self, _name: &str, _enter: bool) {}
}

pub fn walk_block(b: &mut Block, v: &mut dyn Visit) {
    for s in b.stmts.iter_mut() {
        match s {
            // The index and the value are walked, not only visited (lane 500, B-1688): a nested `is` or `match` inside them
            // is reached like the one in any other statement. The source order: the index first.
            Stmt::IndexAssign { index, value, .. } => {
                walk_expr(index, v);
                walk_expr(value, v);
            }
            Stmt::Let { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::SetVar { value, .. } => walk_expr(value, v),
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => walk_expr(e, v),
            Stmt::While { cond, body, .. } => {
                walk_expr(cond, v);
                // the parser's desugaring of `for i in a..b` starts the body with `let i = for#idxN;`
                let var = match body.stmts.first() {
                    Some(Stmt::Let { name, value: Expr { kind: ExprKind::Var(h), .. }, .. }) if h.starts_with("for#idx") => Some(name.clone()),
                    _ => None,
                };
                if let Some(n) = &var {
                    v.for_var(n, true);
                }
                walk_block(body, v);
                if let Some(n) = &var {
                    v.for_var(n, false);
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = b.tail.as_mut() {
        walk_expr(t, v);
    }
    v.block(b);
}

pub fn walk_expr(e: &mut Expr, v: &mut dyn Visit) {
    v.expr(e);
    match &mut e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Index { base, index } => {
            walk_expr(base, v);
            walk_expr(index, v);
        }
        ExprKind::VecLit(elems) => {
            for a in elems.iter_mut() {
                walk_expr(a, v);
            }
        }
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
            for a in args {
                walk_expr(a, v);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(lhs, v);
            walk_expr(rhs, v);
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => walk_expr(x, v),
        ExprKind::If { cond, then, els } => {
            walk_expr(cond, v);
            walk_block(then, v);
            if let Some(b) = els {
                walk_block(b, v);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => walk_block(b, v),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, f) in fields {
                walk_expr(f, v);
            }
        }
        ExprKind::Field { base, .. } => walk_expr(base, v),
        ExprKind::Arena { budget, block, .. } => {
            if let Some(b) = budget {
                walk_expr(b, v);
            }
            walk_block(block, v);
        }
        ExprKind::With { value, body, .. } => {
            walk_expr(value, v);
            walk_block(body, v);
        }
        ExprKind::Decode { arg, .. } => walk_expr(arg, v),
        ExprKind::Method { recv, args, .. } => {
            walk_expr(recv, v);
            for a in args {
                walk_expr(a, v);
            }
        }
        ExprKind::Match { scrut, arms } => {
            walk_expr(scrut, v);
            for a in arms {
                walk_expr(&mut a.body, v);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms.iter_mut() {
                match &mut a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => walk_expr(chan, v),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        walk_expr(chan, v);
                        walk_expr(val, v);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => walk_expr(ctx, v),
                    crate::parser::SelectArmKind::After(ms) => walk_expr(ms, v),
                    crate::parser::SelectArmKind::Default => {}
                }
            }
            for a in arms.iter_mut() {
                walk_expr(&mut a.body, v);
            }
        }
        ExprKind::Is { scrut, .. } => walk_expr(scrut, v),
    }
}

struct Facts {
    has_try: bool,
    calls: std::collections::BTreeSet<String>,
}
impl Visit for Facts {
    fn expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Try(..) => self.has_try = true,
            ExprKind::Call { name, .. } | ExprKind::Spawn { name, .. }
                if name != "check#" && !name.starts_with("__lam#") && !name.starts_with("__lam_param#") =>
            {
                self.calls.insert(name.clone());
            }
            _ => {}
        }
    }
}

/// Whether the body uses `?` outside a `try { }` block of its own, and the functions it calls directly.
fn facts(b: &Block) -> Facts {
    let mut f = Facts { has_try: false, calls: Default::default() };
    let mut copy = b.clone();
    walk_block(&mut copy, &mut f);
    f
}

/// The direct callees of a test body (the `reached` field of the result, for the matrix lane).
pub fn reached_of_test(t: &TestDef) -> Vec<String> {
    facts(&t.body).calls.into_iter().collect()
}

// ---------------------------------------------------------------------------------------------------------------
// `check e;` lowering.

struct Cx<'a> {
    /// Fresh-name counter, per unit.
    n: usize,
    /// The check's source line and text.
    line: usize,
    src: String,
    /// The program, for type/callee inspection and (when `chains` is set) call chains (`bind_args`).
    prog: Option<&'a Program>,
    /// True for test bodies (expands call chains in `bind_args`), false for examples/seed rows.
    chains: bool,
    /// Known local variable types in the enclosing block, used to avoid reporting moved or Vec-holding `is` scrutinees.
    env: &'a HashMap<String, Type>,
}

impl Cx<'_> {
    fn fresh(&mut self) -> String {
        self.n += 1;
        format!("__c{}", self.n)
    }
}

type Vis = Vec<(String, Expr)>;

/// The statements that report a failed check: count it and report the values seen so far (`__unit`, lane 144 R3).
fn report(cx: &Cx<'_>, vis: &Vis) -> Vec<Stmt> {
    let l = cx.line;
    let mut args = vec![string(l, "check"), string(l, &cx.src), string(l, "fail"), int(l, cx.line as i64)];
    for (label, value) in vis {
        args.push(string(l, label));
        args.push(value.clone());
    }
    vec![
        Stmt::SetVar { name: "__f".to_string(), value: binary(l, BinOp::Add, var(l, "__f"), int(l, 1)), line: l },
        Stmt::Expr(call(l, "__unit", args)),
    ]
}

/// A trivial operand can be read twice; anything else is bound once.
fn trivial(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_))
}

/// A literal, or `-` of a number: it shows nothing the check text does not, so it is never bound.
fn literal_like(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => true,
        ExprKind::Neg(x, _) => matches!(x.kind, ExprKind::Int(..) | ExprKind::Float(_)),
        _ => false,
    }
}

/// How many levels of a call chain are bound: a comparison operand, `is` scrutinee or whole check is level 1, its call
/// arguments level 2, and so on. An argument is bound while its level is at most this (`bind_args`).
const CHAIN_LEVELS: usize = 4;

/// Whether a type names one of the given type parameters, at any depth.
fn mentions(t: &Type, names: &[&str]) -> bool {
    names.contains(&t.name.as_str()) || t.args.iter().any(|a| mentions(a, names))
}

/// Whether the argument `arg` of parameter `p` of `f` is bound to a temporary before the call, and the annotation of that
/// temporary: `None` = not bound; `Some(None)` = bound without an annotation (the type mentions a type parameter of `f`);
/// `Some(Some(t))` = bound as `t`. A value the call moves or changes is never bound: the report would read a moved value,
/// and the lowered program would not compile. A `borrow` parameter takes a fresh owned value only.
fn bindable(prog: &Program, f: &FnDef, p: &Param, arg: &Expr) -> Option<Option<Type>> {
    let tparams: Vec<&str> = f.tparams.iter().map(|t| t.name.as_str()).collect();
    if p.ty.region.is_some() {
        return None;
    }
    if p.ty.name == "borrow" {
        let [inner] = p.ty.args.as_slice() else { return None };
        if inner.region.is_some() {
            return None;
        }
        // a field, an index or a call that returns a borrow is never moved into a temporary
        let ExprKind::Call { name, .. } = &arg.kind else { return None };
        let g = fn_named(prog, name)?;
        if !g.ret.as_ref().is_some_and(|r| r.name != "borrow" && r.name != "var") {
            return None;
        }
        if !no_vec_in_ty(prog, inner, &mut HashSet::new()) {
            return None;
        }
        return Some(if mentions(inner, &tparams) { None } else { Some(inner.clone()) });
    }
    if matches!(p.ty.name.as_str(), "var" | "unique" | "own" | "counted") || !p.ty.args.is_empty() || tparams.contains(&p.ty.name.as_str()) {
        return None;
    }
    // a scalar keeps its context typing through the annotation: `w8(2 + 3)` with an Int8 parameter is still Int8
    if copied(prog, &p.ty) {
        Some(Some(p.ty.clone()))
    } else {
        None
    }
}

/// Whether `t` holds a `Cell` anywhere inside (directly, in type arguments, or through struct fields / enum variants).
fn holds_cell_in(prog: &Program, t: &Type, seen: &mut HashSet<String>) -> bool {
    let t = peel(t);
    if t.name == "Cell" {
        return true;
    }
    if t.args.iter().any(|a| holds_cell_in(prog, a, seen)) {
        return true;
    }
    if !seen.insert(t.name.clone()) {
        return false;
    }
    if let Some(s) = prog.structs.iter().find(|s| s.name == t.name) {
        return s.fields.iter().any(|(_, ft)| holds_cell_in(prog, ft, seen));
    }
    if let Some(d) = prog.enums.iter().find(|d| d.name == t.name) {
        return d.variants.iter().any(|(_, pts)| pts.iter().any(|pt| holds_cell_in(prog, pt, seen)));
    }
    false
}

/// Whether a value of type `t` stays usable after it is read into a temporary: a scalar or `Str`, a counted struct or an
/// enum without `Cell` interior mutability (a unique or resource struct, a unique enum, a Cell-holding type, a Bytes, a
/// region type or a generic one does not).
fn copied(prog: &Program, t: &Type) -> bool {
    let scalar = matches!(
        t.name.as_str(),
        "Int" | "Bool" | "Float" | "Str" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64"
    );
    let counted = (prog.structs.iter().any(|s| s.name == t.name && !s.unique && !s.resource)
        || prog.enums.iter().any(|d| d.name == t.name && !d.unique))
        && !holds_cell_in(prog, t, &mut HashSet::new());
    t.args.is_empty() && t.region.is_none() && (scalar || counted)
}

/// Whether a variable passed to parameter `p` of `f` can be read into a temporary first: the parameter takes a copied
/// value (`copied`), by value or through `borrow`, and the type is not a type parameter of `f`.
fn read_copies(prog: &Program, f: &FnDef, p: &Param) -> bool {
    let t = match (p.ty.name.as_str(), p.ty.args.as_slice()) {
        ("borrow", [inner]) => inner,
        ("borrow", _) => return false,
        _ => &p.ty,
    };
    p.ty.region.is_none() && !f.tparams.iter().any(|tp| tp.name == t.name) && copied(prog, t)
}

/// The call chain of one check operand: the arguments of `e` (a call at `level`) are bound left to right, each once, and
/// the arguments of a bound argument one level deeper, so the report shows every value in evaluation order. An argument
/// that is not bound stays inline, and then the later arguments stay inline too (they would otherwise run before it).
/// A variable argument is read where it stands: before a later argument that may be bound (and could change the
/// variable through a `var` parameter) it is copied into a temporary, or, when its value is not copied on a read, it
/// ends the binding. Nothing is bound without a program (examples rows), for a builtin or a method call, or at
/// `CHAIN_LEVELS`.
fn bind_args(cx: &mut Cx<'_>, e: &Expr, vis: &mut Vis, out: &mut Vec<Stmt>, level: usize) -> Expr {
    let ExprKind::Call { name, args, inst } = &e.kind else { return e.clone() };
    let Some(prog) = cx.prog.filter(|_| cx.chains) else { return e.clone() };
    if level >= CHAIN_LEVELS {
        return e.clone();
    }
    let Some(f) = fn_named(prog, name) else { return e.clone() };
    if f.params.len() != args.len() {
        return e.clone();
    }
    let mut open = true;
    let mut new_args = Vec::with_capacity(args.len());
    for (i, (arg, p)) in args.iter().zip(&f.params).enumerate() {
        if literal_like(arg) || !open {
            new_args.push(arg.clone());
            continue;
        }
        if trivial(arg) {
            // a `var` parameter takes the place, not the value, so the call reads it the same either way
            if p.ty.name != "var" && args[i + 1..].iter().any(|a| !trivial(a) && !literal_like(a)) {
                if read_copies(prog, f, p) {
                    let t = cx.fresh();
                    out.push(Stmt::Let { name: t.clone(), ty: None, value: arg.clone(), line: arg.line });
                    new_args.push(var(arg.line, &t));
                    continue;
                }
                open = false;
            }
            new_args.push(arg.clone());
            continue;
        }
        match bindable(prog, f, p, arg) {
            Some(ann) => {
                let inner = bind_args(cx, arg, vis, out, level + 1);
                let t = cx.fresh();
                out.push(Stmt::Let { name: t.clone(), ty: ann, value: inner, line: arg.line });
                vis.push((expr_text(arg), var(arg.line, &t)));
                new_args.push(var(arg.line, &t));
            }
            None => {
                new_args.push(bind_args(cx, arg, vis, out, level + 1));
                open = false;
            }
        }
    }
    ex(e.line, ExprKind::Call { name: name.clone(), args: new_args, inst: inst.clone() })
}

/// Whether `e` passes the variable `name` to a `var` parameter in its call chain (B-821), and so may change it before a
/// comparison reads it: `Some(true)` when the variable's value is copied on a read (it can be saved in a temporary),
/// `Some(false)` when it is not (a Bytes, a unique value: left as it was), `None` when no call changes it.
fn changed_by_var_param(prog: &Program, e: &Expr, name: &str) -> Option<bool> {
    match &e.kind {
        ExprKind::Call { name: callee, args, .. } => {
            if let Some(f) = fn_named(prog, callee).filter(|f| f.params.len() == args.len()) {
                for (arg, p) in args.iter().zip(&f.params) {
                    if p.ty.name == "var" && matches!(&arg.kind, ExprKind::Var(v) if v == name) {
                        return Some(match p.ty.args.as_slice() {
                            [t] => !f.tparams.iter().any(|tp| tp.name == t.name) && copied(prog, t),
                            _ => false,
                        });
                    }
                }
            }
            args.iter().find_map(|a| changed_by_var_param(prog, a, name))
        }
        // A method call: the impl functions of that method name are `Trait::m[Type]`, the receiver is their first parameter.
        // The receiver's type is not known here, so the variable is copied only where every impl of the name agrees.
        ExprKind::Method { recv, name: m, args, .. } => {
            let impls: Vec<&FnDef> = prog
                .fns
                .iter()
                .filter(|f| {
                    f.params.len() == args.len() + 1
                        && matches!((f.name.find("::"), f.name.find('[')), (Some(a), Some(b)) if a + 2 <= b && &f.name[a + 2..b] == m.as_str())
                })
                .collect();
            for (i, arg) in args.iter().enumerate() {
                if !matches!(&arg.kind, ExprKind::Var(v) if v == name) || impls.is_empty() {
                    continue;
                }
                let var_at = |f: &&FnDef| f.params[i + 1].ty.name == "var";
                if impls.iter().all(var_at) {
                    let copy = |f: &&FnDef| match f.params[i + 1].ty.args.as_slice() {
                        [t] => !f.tparams.iter().any(|tp| tp.name == t.name) && copied(prog, t),
                        _ => false,
                    };
                    return Some(impls.iter().all(copy));
                }
            }
            changed_by_var_param(prog, recv, name).or_else(|| args.iter().find_map(|a| changed_by_var_param(prog, a, name)))
        }
        ExprKind::Binary { lhs, rhs, .. } => changed_by_var_param(prog, lhs, name).or_else(|| changed_by_var_param(prog, rhs, name)),
        ExprKind::Index { base, index } => changed_by_var_param(prog, base, name).or_else(|| changed_by_var_param(prog, index, name)),
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Try(x, _) | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => {
            changed_by_var_param(prog, x, name)
        }
        ExprKind::Field { base, .. } => changed_by_var_param(prog, base, name),
        ExprKind::VecLit(elems) | ExprKind::Variant { args: elems, .. } | ExprKind::Spawn { args: elems, .. } => {
            elems.iter().find_map(|a| changed_by_var_param(prog, a, name))
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            fields.iter().find_map(|(_, a)| changed_by_var_param(prog, a, name))
        }
        ExprKind::If { cond, then, els } => changed_by_var_param(prog, cond, name)
            .or_else(|| changed_by_var_in_block(prog, then, name))
            .or_else(|| els.as_ref().and_then(|b| changed_by_var_in_block(prog, b, name))),
        ExprKind::Block(b) | ExprKind::TryBlock(b) => changed_by_var_in_block(prog, b, name),
        ExprKind::With { value, body, .. } => changed_by_var_param(prog, value, name).or_else(|| changed_by_var_in_block(prog, body, name)),
        ExprKind::Arena { budget, block, .. } => budget
            .as_ref()
            .and_then(|b| changed_by_var_param(prog, b, name))
            .or_else(|| changed_by_var_in_block(prog, block, name)),
        ExprKind::Match { scrut, arms } => changed_by_var_param(prog, scrut, name)
            .or_else(|| arms.iter().find_map(|a| changed_by_var_param(prog, &a.body, name))),
        ExprKind::Select { arms, .. } => arms
            .iter()
            .find_map(|a| match &a.kind {
                crate::parser::SelectArmKind::Recv { chan, .. } => changed_by_var_param(prog, chan, name),
                crate::parser::SelectArmKind::Send { chan, val } => changed_by_var_param(prog, chan, name).or_else(|| changed_by_var_param(prog, val, name)),
                crate::parser::SelectArmKind::CtxDone { ctx, .. } => changed_by_var_param(prog, ctx, name),
                crate::parser::SelectArmKind::After(ms) => changed_by_var_param(prog, ms, name),
                crate::parser::SelectArmKind::Default => None,
            })
            .or_else(|| arms.iter().find_map(|a| changed_by_var_param(prog, &a.body, name))),
        _ => None,
    }
}

fn changed_by_var_in_block(prog: &Program, b: &Block, name: &str) -> Option<bool> {
    b.stmts
        .iter()
        .find_map(|s| changed_by_var_in_stmt(prog, s, name))
        .or_else(|| b.tail.as_ref().and_then(|t| changed_by_var_param(prog, t, name)))
}

fn changed_by_var_in_stmt(prog: &Program, s: &Stmt, name: &str) -> Option<bool> {
    match s {
        Stmt::Let { value, .. }
        | Stmt::Var { value, .. }
        | Stmt::SetVar { value, .. }
        | Stmt::Assign { value, .. }
        | Stmt::LetPair { value, .. }
        | Stmt::LetFields { value, .. }
        | Stmt::Discard(value)
        | Stmt::Expr(value)
        | Stmt::Return(value, _) => changed_by_var_param(prog, value, name),
        Stmt::IndexAssign { index, value, .. } => {
            changed_by_var_param(prog, index, name).or_else(|| changed_by_var_param(prog, value, name))
        }
        Stmt::While { cond, body, .. } => {
            changed_by_var_param(prog, cond, name).or_else(|| changed_by_var_in_block(prog, body, name))
        }
        Stmt::Break(_) | Stmt::Continue(_) => None,
    }
}

fn unbindable_scope(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Select { .. } | ExprKind::With { .. } | ExprKind::Arena { .. }
    )
}

/// Binds a comparison operand or an `is` scrutinee once: a trivial one is read as it is; anything else is evaluated into a
/// temporary after the temporaries of its call chain (`bind_args`).
fn bind(cx: &mut Cx<'_>, e: &Expr, vis: &mut Vis, out: &mut Vec<Stmt>) -> Expr {
    if trivial(e) {
        return e.clone();
    }
    let e2 = bind_args(cx, e, vis, out, 1);
    let t = cx.fresh();
    out.push(Stmt::Let { name: t.clone(), ty: None, value: e2, line: e.line });
    var(e.line, &t)
}

fn snapshot_vis(cx: &mut Cx<'_>, vis: &mut Vis, rhs: &Expr, out: &mut Vec<Stmt>) {
    let Some(prog) = cx.prog.filter(|_| cx.chains) else {
        return;
    };
    for (_, val) in vis.iter_mut() {
        if let ExprKind::Var(n) = &val.kind {
            if changed_by_var_param(prog, rhs, n) == Some(true) {
                let t = cx.fresh();
                out.push(Stmt::Let { name: t.clone(), ty: None, value: val.clone(), line: val.line });
                *val = var(val.line, &t);
            }
        }
    }
}

/// Emits the statements that evaluate `e` (a Bool) with its sub-expressions bound, and returns a simple Bool expression
/// for the result. A false leaf prints its report when `rep` is set; `a || b` reports once, when both sides failed.
fn lower_cond(cx: &mut Cx<'_>, e: &Expr, vis: &mut Vis, out: &mut Vec<Stmt>, rep: bool) -> Expr {
    let l = e.line;
    match &e.kind {
        ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
            let pl = lower_cond(cx, lhs, vis, out, rep);
            let mut inner = Vec::new();
            let mut vis2 = vis.clone();
            snapshot_vis(cx, &mut vis2, rhs, &mut inner);
            let pr = lower_cond(cx, rhs, &mut vis2, &mut inner, rep);
            let t = cx.fresh();
            let cond = ex(
                l,
                ExprKind::If { cond: Box::new(pl), then: block(inner, Some(pr)), els: Some(block(vec![], Some(ex(l, ExprKind::Bool(false))))) },
            );
            out.push(Stmt::Let { name: t.clone(), ty: None, value: cond, line: l });
            var(l, &t)
        }
        ExprKind::Binary { op: BinOp::Or, lhs, rhs, .. } => {
            let pl = lower_cond(cx, lhs, vis, out, false);
            let mut inner = Vec::new();
            let mut vis2 = vis.clone();
            snapshot_vis(cx, &mut vis2, rhs, &mut inner);
            let pr = lower_cond(cx, rhs, &mut vis2, &mut inner, false);
            if rep {
                let r = report(cx, &vis2);
                inner.push(Stmt::Expr(ex(
                    l,
                    ExprKind::If { cond: Box::new(ex(l, ExprKind::Not(Box::new(pr.clone())))), then: block(r, None), els: None },
                )));
            }
            let t = cx.fresh();
            let cond = ex(
                l,
                ExprKind::If { cond: Box::new(pl), then: block(vec![], Some(ex(l, ExprKind::Bool(true)))), els: Some(block(inner, Some(pr))) },
            );
            out.push(Stmt::Let { name: t.clone(), ty: None, value: cond, line: l });
            var(l, &t)
        }
        ExprKind::Binary { op, lhs, rhs, .. }
            if matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge) =>
        {
            // B-2216: do not let-bind an operand that is a scoped block/control form (`Block`/`If`/`Match`/`With`/`Arena`),
            // and keep a following inline operand inline to preserve left-to-right evaluation order.
            let lhs_inline = unbindable_scope(lhs);
            let rhs_inline = lhs_inline || unbindable_scope(rhs);
            // a literal operand shows nothing the check text does not; an operand's chain values come before its label
            // A variable on the left that a `var` parameter in the right operand changes is read first (B-821, D2).
            let saved = !lhs_inline
                && match (&lhs.kind, cx.prog.filter(|_| cx.chains)) {
                    (ExprKind::Var(n), Some(prog)) => changed_by_var_param(prog, rhs, n) == Some(true),
                    _ => false,
                };
            let a = if lhs_inline {
                (**lhs).clone()
            } else if saved {
                let t = cx.fresh();
                out.push(Stmt::Let { name: t.clone(), ty: None, value: (**lhs).clone(), line: lhs.line });
                var(lhs.line, &t)
            } else {
                bind(cx, lhs, vis, out)
            };
            if !lhs_inline && !matches!(lhs.kind, ExprKind::Int(..) | ExprKind::Str(_) | ExprKind::Bool(_)) {
                vis.push((expr_text(lhs), a.clone()));
            }
            let b = if rhs_inline { (**rhs).clone() } else { bind(cx, rhs, vis, out) };
            if !rhs_inline && !matches!(rhs.kind, ExprKind::Int(..) | ExprKind::Str(_) | ExprKind::Bool(_)) {
                vis.push((expr_text(rhs), b.clone()));
            }
            leaf(cx, binary(l, *op, a, b), vis, out, rep)
        }
        ExprKind::Is { scrut, pat, negated } => {
            let s = bind(cx, scrut, vis, out);
            if scrut_showable(cx, scrut, pat) {
                vis.push((expr_text(scrut), s.clone()));
            }
            leaf(cx, ex(l, ExprKind::Is { scrut: Box::new(s), pat: pat.clone(), negated: *negated }), vis, out, rep)
        }
        _ => {
            // a Bool call or other Bool expression: its call chain is bound; the Bool itself is not shown (`v2.pop`)
            let e2 = bind_args(cx, e, vis, out, 1);
            let t = cx.fresh();
            out.push(Stmt::Let { name: t.clone(), ty: None, value: e2, line: l });
            vis.push((expr_text(e), var(l, &t)));
            let r = var(l, &t);
            let mut v2 = vis.clone();
            v2.pop(); // the Bool itself is not interesting: the check text says it
            leaf_done(cx, r, &v2, out, rep)
        }
    }
}

fn leaf(cx: &mut Cx<'_>, test: Expr, vis: &Vis, out: &mut Vec<Stmt>, rep: bool) -> Expr {
    let l = test.line;
    let t = cx.fresh();
    out.push(Stmt::Let { name: t.clone(), ty: None, value: test, line: l });
    leaf_done(cx, var(l, &t), vis, out, rep)
}

fn leaf_done(cx: &mut Cx<'_>, ok: Expr, vis: &Vis, out: &mut Vec<Stmt>, rep: bool) -> Expr {
    let l = ok.line;
    if rep {
        let r = report(cx, vis);
        out.push(Stmt::Expr(ex(l, ExprKind::If { cond: Box::new(ex(l, ExprKind::Not(Box::new(ok.clone())))), then: block(r, None), els: None })));
    }
    ok
}

/// Whether `scrut is p` (after `patlower.rs`) binds any payload or synthetic sub-pattern variable, which consumes an
/// owning scrutinee (`Result`, `Option`, `unique` struct/enum, etc.) in `types.rs::is_pattern`.
fn pat_moves(p: &Pat) -> bool {
    match p {
        Pat::Wild | Pat::Lit(..) => false,
        Pat::Bind(_) => true,
        Pat::Variant { binds, .. } => binds.iter().any(|b| b != "_"),
        Pat::Nest { subs, .. } => subs.iter().any(|s| !matches!(s, Pat::Wild)),
        Pat::Or(alts) => alts.iter().any(pat_moves),
    }
}

fn named_ty(name: &str) -> Type {
    Type { name: name.to_string(), args: vec![], source: None, region: None }
}

fn infer_expr_ty(prog: &Program, env: &HashMap<String, Type>, e: &Expr) -> Option<Type> {
    match &e.kind {
        ExprKind::Var(n) => env.get(n).cloned(),
        ExprKind::Call { name, .. } => {
            let f = fn_named(prog, name)?;
            if !f.tparams.is_empty() || f.infer_ret {
                return None;
            }
            f.ret.clone()
        }
        ExprKind::StructLit { name, .. } => Some(named_ty(name)),
        ExprKind::Variant { ty, .. } if !ty.is_empty() => Some(named_ty(ty)),
        ExprKind::VecLit(_) => Some(named_ty("Vec")),
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().and_then(|t| infer_expr_ty(prog, env, t)),
        _ => None,
    }
}

/// Whether `t` is a non-owning, printable value with no `Vec`, `Bytes`, `unique`, `resource`, `Handle`, `Channel`, `Cell`,
/// or `Raw` anywhere inside it: safe to pass to `__unit` even after a binder-carrying `is` pattern.
fn plain_printable(prog: &Program, t: &Type, seen: &mut HashSet<String>) -> bool {
    if t.region.is_some() {
        return false;
    }
    match (t.name.as_str(), t.args.as_slice()) {
        (
            "Int" | "Bool" | "Float" | "Str" | "Unit" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64"
            | "I8" | "I16" | "I32" | "U8" | "U16" | "U32" | "U64" | "Byte",
            [],
        ) => true,
        ("Result", [e, ok]) => plain_printable(prog, e, seen) && plain_printable(prog, ok, seen),
        ("Option", [x]) => plain_printable(prog, x, seen),
        (name, []) => {
            if !seen.insert(name.to_string()) {
                return true;
            }
            if let Some(s) = prog.structs.iter().find(|s| s.name == name) {
                return !s.unique && !s.resource && s.fields.iter().all(|(_, ft)| plain_printable(prog, ft, seen));
            }
            if let Some(d) = prog.enums.iter().find(|d| d.name == name) {
                return !d.unique && d.variants.iter().all(|(_, pts)| pts.iter().all(|pt| plain_printable(prog, pt, seen)));
            }
            false
        }
        _ => false,
    }
}

/// Whether `t` is known to contain no `Vec`, `resource`, or `Raw` anywhere inside it, so `__unit` can print it on
/// failure of a non-moving (`pat_moves == false`) `is` check without tripping `E1401` or `E0107`.
fn no_vec_in_ty(prog: &Program, t: &Type, seen: &mut HashSet<String>) -> bool {
    let t = peel(t);
    match (t.name.as_str(), t.args.as_slice()) {
        (
            "Int" | "Bool" | "Float" | "Str" | "Unit" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64"
            | "I8" | "I16" | "I32" | "U8" | "U16" | "U32" | "U64" | "Byte" | "Bytes" | "Slice" | "arena",
            [],
        ) => true,
        ("Result", [e, ok]) => no_vec_in_ty(prog, e, seen) && no_vec_in_ty(prog, ok, seen),
        ("Option" | "Channel" | "Sender" | "Receiver" | "Handle" | "Cell", [x]) => no_vec_in_ty(prog, x, seen),
        (name, []) => {
            if !seen.insert(name.to_string()) {
                return true;
            }
            if let Some(s) = prog.structs.iter().find(|s| s.name == name) {
                return !s.resource && s.fields.iter().all(|(_, ft)| no_vec_in_ty(prog, ft, seen));
            }
            if let Some(d) = prog.enums.iter().find(|d| d.name == name) {
                return d.variants.iter().all(|(_, pts)| pts.iter().all(|pt| no_vec_in_ty(prog, pt, seen)));
            }
            false
        }
        _ => false,
    }
}

/// Whether the scrutinee of `check scrut is pat` may be passed to `__unit` in the failure report: only when `scrut`'s
/// type is known, not moved by `pat`, and holds no `Vec` (or `resource`/`Raw`).
fn scrut_showable(cx: &Cx<'_>, scrut: &Expr, pat: &Pat) -> bool {
    let Some(prog) = cx.prog else { return false };
    let Some(ty) = infer_expr_ty(prog, cx.env, scrut) else { return false };
    let mut seen = HashSet::new();
    if pat_moves(pat) {
        plain_printable(prog, &ty, &mut seen)
    } else {
        no_vec_in_ty(prog, &ty, &mut seen)
    }
}

/// `check e;` as plain statements. `src` overrides the printed text of the check (used for examples rows). `prog` turns on
/// the call chains (test bodies pass it; examples rows pass `None` and are lowered as before).
pub fn lower_check(e: &Expr, line: usize, src: Option<String>, n: &mut usize, loops: &[String], prog: Option<&Program>) -> Vec<Stmt> {
    let empty = HashMap::new();
    lower_check_in(e, line, src, n, loops, prog, prog.is_some(), &empty)
}

fn lower_check_in(
    e: &Expr,
    line: usize,
    src: Option<String>,
    n: &mut usize,
    loops: &[String],
    prog: Option<&Program>,
    chains: bool,
    env: &HashMap<String, Type>,
) -> Vec<Stmt> {
    let mut cx = Cx { n: *n, line, src: src.unwrap_or_else(|| expr_text(e)), prog, chains, env };
    let mut out = Vec::new();
    // the row context: the values of the enclosing `for` loop variables lead the report
    let mut vis: Vis = loops.iter().map(|v| (format!("for {}", v), var(line, v))).collect();
    lower_cond(&mut cx, e, &mut vis, &mut out, true);
    *n = cx.n;
    // Wrapped in a block so the temporaries of one check never clash with the next one's.
    vec![Stmt::Expr(ex(line, ExprKind::Block(block(out, None))))]
}

struct Rewrite<'a> {
    n: usize,
    loops: Vec<String>,
    prog: Option<&'a Program>,
    env: HashMap<String, Type>,
}
impl Visit for Rewrite<'_> {
    fn for_var(&mut self, name: &str, enter: bool) {
        if enter {
            self.loops.push(name.to_string());
        } else {
            self.loops.pop();
        }
    }
    fn block(&mut self, b: &mut Block) {
        let saved = self.env.clone();
        for l in &self.loops {
            self.env.entry(l.clone()).or_insert_with(|| named_ty("Int"));
        }
        let old = std::mem::take(&mut b.stmts);
        for s in old {
            match s {
                Stmt::Expr(Expr { kind: ExprKind::Call { ref name, ref args, .. }, line }) if name == "check#" && args.len() == 1 => {
                    let loops = self.loops.clone();
                    b.stmts.extend(lower_check_in(&args[0], line, None, &mut self.n, &loops, self.prog, self.prog.is_some(), &self.env));
                }
                other => {
                    match &other {
                        Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                            let inferred = ty.clone().or_else(|| self.prog.and_then(|p| infer_expr_ty(p, &self.env, value)));
                            if let Some(t) = inferred {
                                self.env.insert(name.clone(), t);
                            } else {
                                self.env.remove(name);
                            }
                        }
                        Stmt::LetPair { tx, rx, .. } => {
                            self.env.remove(tx);
                            self.env.remove(rx);
                        }
                        Stmt::LetFields { fields, .. } => {
                            for n in fields {
                                self.env.remove(n);
                            }
                        }
                        _ => {}
                    }
                    b.stmts.push(other);
                }
            }
        }
        self.env = saved;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Cells: unqualified variants resolve against the declared types (R-MAT-5 reused, R-TST-3).

pub(crate) fn peel(t: &Type) -> &Type {
    match t.name.as_str() {
        "var" | "borrow" | "unique" | "counted" if t.args.len() == 1 => peel(&t.args[0]),
        _ => t,
    }
}

fn resolve(prog: &Program, e: &Expr, want: &Type) -> Expr {
    let want = peel(want);
    let line = e.line;
    let enum_of = |n: &str| prog.enums.iter().find(|d| d.name == n);
    match (&e.kind, want.name.as_str()) {
        (ExprKind::Call { name, args, .. }, "Result") if (name == "Ok" || name == "Err") && args.len() == 1 && want.args.len() == 2 => {
            let inner = if name == "Ok" { &want.args[1] } else { &want.args[0] };
            ex(line, ExprKind::Call { name: name.clone(), args: vec![resolve(prog, &args[0], inner)], inst: crate::parser::inst_site() })
        }
        (ExprKind::Var(v), tn) => match enum_of(tn) {
            Some(d) if d.variants.iter().any(|(n, p)| n == v && p.is_empty()) => {
                ex(line, ExprKind::Variant { ty: tn.to_string(), name: v.clone(), args: vec![] })
            }
            _ => e.clone(),
        },
        (ExprKind::Call { name, args, .. }, tn) => match enum_of(tn) {
            Some(d) => match d.variants.iter().find(|(n, p)| n == name && p.len() == args.len()) {
                Some((_, payload)) => ex(
                    line,
                    ExprKind::Variant {
                        ty: tn.to_string(),
                        name: name.clone(),
                        args: args.iter().zip(payload).map(|(a, t)| resolve(prog, a, t)).collect(),
                    },
                ),
                None => e.clone(),
            },
            None => e.clone(),
        },
        (ExprKind::Variant { ty, name, args }, _) => {
            let payload = enum_of(ty).and_then(|d| d.variants.iter().find(|(n, _)| n == name)).map(|(_, p)| p.clone());
            match payload {
                Some(p) if p.len() == args.len() => ex(
                    line,
                    ExprKind::Variant { ty: ty.clone(), name: name.clone(), args: args.iter().zip(&p).map(|(a, t)| resolve(prog, a, t)).collect() },
                ),
                _ => e.clone(),
            }
        }
        _ => e.clone(),
    }
}

/// A bare pattern in `=> is Pattern` resolves like any unqualified pattern (the checker does it from the scrutinee).
pub(crate) fn fn_named<'a>(prog: &'a Program, name: &str) -> Option<&'a FnDef> {
    prog.fns.iter().find(|f| f.name == name)
}

// ---------------------------------------------------------------------------------------------------------------
// Units.

fn fail_exit(l: usize) -> Stmt {
    Stmt::Expr(ex(
        l,
        ExprKind::If {
            cond: Box::new(binary(l, BinOp::NotEq, var(l, "__f"), int(l, 0))),
            then: block(vec![stmt_call(l, "print", vec![string(l, "@@FAILED")]), stmt_call(l, "exit", vec![int(l, 1)])], None),
            els: None,
        },
    ))
}

fn plain(name: String, body: Block, line: usize) -> FnDef {
    FnDef { name, pkg: String::new(), read_default: false, tparams: vec![], is_pub: false, idempotent: false, nocancel: false, params: vec![], ret: None, infer_ret: false, effects: None, body, attrs: vec![], bodyless: false, impl_method: false, line }
}

fn test_unit(t: &TestDef, id: usize, prog: &Program) -> FnDef {
    let l = t.line;
    let mut body = t.body.clone();
    walk_block(&mut body, &mut Rewrite { n: id * 1000, loops: vec![], prog: Some(prog), env: HashMap::new() });
    let has_try = facts(&t.body).has_try;
    let mut stmts = vec![Stmt::Var { name: "__f".to_string(), ty: None, value: int(l, 0), line: l }];
    let tail = body.tail.take().map(|t| *t);
    if has_try {
        // `?` ends the unit with the error: the body runs as a `try` block (R-RES-2).
        let mut inner = body.stmts;
        if let Some(t) = tail {
            inner.push(Stmt::Discard(t));
        }
        let tb = ex(l, ExprKind::TryBlock(block(inner, Some(call(l, "Ok", vec![int(l, 0)])))));
        let arms = vec![
            Arm { pat: Pat::Variant { ty: "Result".to_string(), name: "Ok".to_string(), binds: vec!["_".to_string()] }, body: ex(l, ExprKind::Block(block(vec![], None))), line: l },
            Arm {
                pat: Pat::Variant { ty: "Result".to_string(), name: "Err".to_string(), binds: vec!["__e".to_string()] },
                body: ex(
                    l,
                    ExprKind::Block(block(vec![stmt_call(l, "__unit", vec![string(l, "err"), string(l, "?"), string(l, "err"), int(l, l as i64), string(l, "err"), var(l, "__e")]), stmt_call(l, "exit", vec![int(l, 1)])], None)),
                ),
                line: l,
            },
        ];
        stmts.push(Stmt::Expr(ex(l, ExprKind::Match { scrut: Box::new(tb), arms })));
    } else {
        stmts.extend(body.stmts);
        if let Some(t) = tail {
            stmts.push(Stmt::Discard(t));
        }
    }
    stmts.push(fail_exit(l));
    plain(unit_fn(id), block(stmts, None), l)
}

/// The text of one examples row as the report shows it: `"90m" => Ok(5400)`.
pub fn row_text(row: &ExRow) -> String {
    let cells = row.cells.iter().map(expr_text).collect::<Vec<_>>().join(", ");
    let cells = if row.cells.len() == 1 { cells } else { format!("({})", cells) };
    let want = match &row.want {
        Want::Value(e) => expr_text(e),
        Want::Is(p) => format!("is {}", pat_text(p)),
        Want::Panics(None) => "panics".to_string(),
        Want::Panics(Some(s)) => format!("panics {:?}", s),
        Want::Nothing => return cells,
    };
    format!("{} => {}", cells, want)
}

fn row_unit(prog: &Program, d: &ExamplesDef, row: &ExRow, id: usize) -> Result<FnDef, String> {
    let l = row.line;
    let f = fn_named(prog, &d.func).ok_or_else(|| format!("error: examples at line {}: no function `{}` (R-TST-3)", d.line, d.func))?;
    if f.params.len() != row.cells.len() {
        return Err(format!(
            "error: examples row at line {}: `{}` takes {} argument(s), the row has {} (R-TST-3)",
            l,
            d.func,
            f.params.len(),
            row.cells.len()
        ));
    }
    // a `var` parameter takes a `var` binding, as in a bench unit (lane 050; E0113 otherwise); the other cells stay in the call
    let (binds, args) = bind_cells(prog, f, row, l, false);
    let the_call = call(l, &d.func, args);
    let mut stmts = vec![Stmt::Var { name: "__f".to_string(), ty: None, value: int(l, 0), line: l }];
    stmts.extend(binds);
    let mut n = id * 1000;
    let src = row_text(row);
    match &row.want {
        Want::Value(w) => {
            let w = match &f.ret {
                Some(rt) => resolve(prog, w, rt),
                None => w.clone(),
            };
            stmts.extend(lower_check(&binary(l, BinOp::Eq, the_call, w), l, Some(src), &mut n, &[], None));
        }
        Want::Is(p) => {
            let empty = HashMap::new();
            stmts.extend(lower_check_in(&ex(l, ExprKind::Is { scrut: Box::new(the_call), pat: p.clone(), negated: false }), l, Some(src), &mut n, &[], Some(prog), false, &empty));
        }
        Want::Panics(_) => {
            stmts.push(Stmt::Discard(the_call));
            stmts.push(stmt_call(l, "__unit", vec![string(l, "ret"), string(l, &src), string(l, "ret"), int(l, l as i64)]));
        }
        Want::Nothing => stmts.push(Stmt::Discard(the_call)),
    }
    stmts.push(fail_exit(l));
    Ok(plain(unit_fn(id), block(stmts, None), l))
}

/// Whether a parameter needs a fresh value for every call: it is consumed (`unique`, an owned non-scalar) or changed (`var`).
/// Such a row is a *rebuild* row: its cells are evaluated inside the loop and the cost of that is measured and subtracted
/// (BENCH_DESIGN 2.2 step 5). Scalars and `borrow` parameters are set up once.
pub fn param_rebuilds(t: &Type) -> bool {
    // CAIMAN_BENCH_REUSE=1 reuses every cell across iterations, as a hand-written loop would: how the seeded broken-bench
    // test makes state grow (a debugging aid for the runner's own checks, never a baseline setting)
    if std::env::var_os("CAIMAN_BENCH_REUSE").is_some_and(|v| v == "1") {
        return false;
    }
    match t.name.as_str() {
        "borrow" => false,
        "var" | "unique" | "counted" => true,
        "Int" | "Bool" | "Float" | "Str" | "Unit" | "I8" | "I16" | "I32" | "U8" | "U16" | "U32" | "U64" | "Byte" => false,
        _ => true,
    }
}

/// `match parse_int(arg(i)) { Ok(name) => { inner } Err(_) => { } }`, nested for several names.
fn with_ints(l: usize, names: &[(&str, i64)], inner: Vec<Stmt>) -> Vec<Stmt> {
    match names.split_first() {
        None => inner,
        Some(((name, at), rest)) => {
            let scrut = call(l, "parse_int", vec![call(l, "arg", vec![int(l, *at)])]);
            let ok = Arm {
                pat: Pat::Variant { ty: "Result".to_string(), name: "Ok".to_string(), binds: vec![name.to_string()] },
                body: ex(l, ExprKind::Block(block(with_ints(l, rest, inner), None))),
                line: l,
            };
            let err = Arm {
                pat: Pat::Variant { ty: "Result".to_string(), name: "Err".to_string(), binds: vec!["_".to_string()] },
                body: ex(l, ExprKind::Block(block(vec![stmt_call(l, "print", vec![string(l, "@@NOARG")]), stmt_call(l, "exit", vec![int(l, 2)])], None))),
                line: l,
            };
            vec![Stmt::Expr(ex(l, ExprKind::Match { scrut: Box::new(scrut), arms: vec![ok, err] }))]
        }
    }
}

fn bench_marker(l: usize, tag: i64, rest: Vec<Expr>) -> Stmt {
    let mut args = vec![int(l, tag)];
    args.extend(rest);
    stmt_call(l, "__bench", args)
}

/// The cells of one bench row, bound the way its measurement units bind them (lane 049; `rate_unit` of lane 050 too): `pre`
/// holds the set-up-once bindings, `fresh` the rebuilt ones (bound again at the top of each iteration), `args` the call's
/// arguments.
struct BenchCells {
    pre: Vec<Stmt>,
    fresh: Vec<Stmt>,
    args: Vec<Expr>,
    /// the rebuilt arguments: the setup-only mode sinks them
    rebuilt: Vec<Expr>,
    /// the `var` arguments: a changed argument is observable state, so it goes to the sink after the call
    vars: Vec<Expr>,
}

/// The function of a bench row and its cells (lane 049, BENCH_DESIGN 2.2); the same errors for an unknown function or a
/// wrong number of arguments as before.
fn bench_cells<'p>(prog: &'p Program, d: &ExamplesDef, row: &ExRow) -> Result<(&'p FnDef, BenchCells), String> {
    let l = row.line;
    let f = fn_named(prog, &d.func).ok_or_else(|| format!("error: bench at line {}: no function `{}`", d.line, d.func))?;
    if f.params.len() != row.cells.len() {
        return Err(format!("error: bench row at line {}: `{}` takes {} argument(s), the row has {}", l, d.func, f.params.len(), row.cells.len()));
    }
    let cells: Vec<Expr> = row.cells.iter().zip(&f.params).map(|(c, p)| resolve(prog, c, &p.ty)).collect();
    let names: Vec<String> = (0..cells.len()).map(|k| format!("__a{}", k)).collect();
    let rebuild: Vec<bool> = f.params.iter().map(|p| param_rebuilds(&p.ty)).collect();
    let is_var = |k: usize| f.params[k].ty.name == "var";
    let bind = |k: usize| {
        let (name, value) = (names[k].clone(), cells[k].clone());
        if is_var(k) {
            Stmt::Var { name, ty: None, value, line: l }
        } else {
            Stmt::Let { name, ty: None, value, line: l }
        }
    };
    let pre: Vec<Stmt> = (0..cells.len()).filter(|k| !rebuild[*k]).map(|k| bind(k)).collect();
    let fresh: Vec<Stmt> = (0..cells.len()).filter(|k| rebuild[*k]).map(|k| bind(k)).collect();
    let args: Vec<Expr> = names.iter().map(|n| var(l, n)).collect();
    let rebuilt: Vec<Expr> = (0..cells.len()).filter(|k| rebuild[*k]).map(|k| var(l, &names[k])).collect();
    let vars: Vec<Expr> = (0..cells.len()).filter(|k| is_var(*k)).map(|k| var(l, &names[k])).collect();
    Ok((f, BenchCells { pre, fresh, args, rebuilt, vars }))
}

/// The statements of one call of a bench row, after its cells are bound (lane 049): the arguments' marker (tag 3), the call
/// with its result to the opaque sink (tag 2), and the `var` arguments to the sink.
fn bench_call(d: &ExamplesDef, f: &FnDef, cells: &BenchCells, l: usize) -> Vec<Stmt> {
    let mut out = Vec::new();
    if !cells.args.is_empty() {
        out.push(bench_marker(l, 3, cells.args.clone()));
    }
    let the_call = call(l, &d.func, cells.args.clone());
    if f.ret.is_some() {
        out.push(Stmt::Let { name: "__r".to_string(), ty: None, value: the_call, line: l });
        out.push(bench_marker(l, 2, vec![var(l, "__r")]));
    } else {
        out.push(Stmt::Expr(the_call));
    }
    if !cells.vars.is_empty() {
        out.push(bench_marker(l, 2, cells.vars.clone()));
    }
    out
}

/// The measurement unit of one bench row (lane 049, BENCH_DESIGN 2.2): cells that can be reused are evaluated once, then
/// `__bench(0)`, a loop of N calls whose result goes to the opaque sink `__bench(2, r)`, then `__bench(1, N)`. In mode 1 the
/// loop evaluates the rebuilt cells and sinks them without the call: the setup cost B minus A removes.
fn bench_unit(prog: &Program, d: &ExamplesDef, row: &ExRow, id: usize) -> Result<FnDef, String> {
    let l = row.line;
    let (f, cells) = bench_cells(prog, d, row)?;
    let bump = Stmt::SetVar { name: "__i".to_string(), value: binary(l, BinOp::Add, var(l, "__i"), int(l, 1)), line: l };
    let cond = || binary(l, BinOp::Lt, var(l, "__i"), var(l, "__n"));
    // mode 0: setup and call
    let mut body0 = cells.fresh.clone();
    body0.extend(bench_call(d, f, &cells, l));
    body0.push(bump.clone());
    // mode 1: setup only
    let mut body1 = cells.fresh.clone();
    if !cells.rebuilt.is_empty() {
        body1.push(bench_marker(l, 2, cells.rebuilt.clone()));
    }
    body1.push(bump);
    let loop0 = Stmt::While { cond: cond(), body: block(body0, None), line: l };
    let loop1 = Stmt::While { cond: cond(), body: block(body1, None), line: l };
    let mut stmts = cells.pre;
    stmts.push(Stmt::Var { name: "__i".to_string(), ty: None, value: int(l, 0), line: l });
    stmts.push(bench_marker(l, 0, vec![]));
    stmts.push(Stmt::Expr(ex(
        l,
        ExprKind::If {
            cond: Box::new(binary(l, BinOp::Eq, var(l, "__m"), int(l, 0))),
            then: block(vec![loop0], None),
            els: Some(block(vec![loop1], None)),
        },
    )));
    stmts.push(bench_marker(l, 1, vec![var(l, "__n")]));
    Ok(plain(unit_fn(id), block(with_ints(l, &[("__n", 1), ("__m", 2)], stmts), None), l))
}

/// The open-loop unit of one bench row (lane 050, `caiman-proto bench --rate`): `__bench(4)` starts the schedule; for each call
/// i the rebuilt cells, `__bench(5, i)` waits for its intended start, the call (sunk as in `bench_unit`), `__bench(6, i)` counts
/// its completion; `__bench(7, n)` reports the n calls. The unit reads arg(1) = n; the schedule comes from CAIMAN_BENCH_RATE.
fn rate_unit(prog: &Program, d: &ExamplesDef, row: &ExRow, id: usize) -> Result<FnDef, String> {
    let l = row.line;
    let (f, cells) = bench_cells(prog, d, row)?;
    let bump = Stmt::SetVar { name: "__i".to_string(), value: binary(l, BinOp::Add, var(l, "__i"), int(l, 1)), line: l };
    let mut body = cells.fresh.clone();
    body.push(bench_marker(l, 5, vec![var(l, "__i")]));
    body.extend(bench_call(d, f, &cells, l));
    body.push(bench_marker(l, 6, vec![var(l, "__i")]));
    body.push(bump);
    let mut stmts = cells.pre;
    stmts.push(Stmt::Var { name: "__i".to_string(), ty: None, value: int(l, 0), line: l });
    stmts.push(bench_marker(l, 4, vec![]));
    stmts.push(Stmt::While { cond: binary(l, BinOp::Lt, var(l, "__i"), var(l, "__n")), body: block(body, None), line: l });
    stmts.push(bench_marker(l, 7, vec![var(l, "__n")]));
    Ok(plain(unit_fn(id), block(with_ints(l, &[("__n", 1)], stmts), None), l))
}

/// The cells of a row for its call (lane 050): a `var` parameter takes a `var` binding `__aK`, as `bench_unit` binds it (the
/// front end's E0113 otherwise). With `all` (a seed unit) every other cell takes a `let` binding too; without it the cell stays
/// in the call, so an examples row's check text still prints the call with its arguments. Returns the statements and the arguments.
fn bind_cells(prog: &Program, f: &FnDef, row: &ExRow, l: usize, all: bool) -> (Vec<Stmt>, Vec<Expr>) {
    let mut stmts = Vec::new();
    let mut args = Vec::new();
    for (k, (c, p)) in row.cells.iter().zip(&f.params).enumerate() {
        let value = resolve(prog, c, &p.ty);
        if p.ty.name == "var" || all {
            let name = format!("__a{}", k);
            stmts.push(if p.ty.name == "var" {
                Stmt::Var { name: name.clone(), ty: None, value, line: l }
            } else {
                Stmt::Let { name: name.clone(), ty: None, value, line: l }
            });
            args.push(var(l, &name));
        } else {
            args.push(value);
        }
    }
    (stmts, args)
}

/// The value unit of one bench row (lane 050, BENCH_DESIGN section 3): `let __r = f(cells)`, `__unit("ret", <row>, "ret",
/// <line>, "value", __r)`, then the `=> want` check as an examples row does. `__unit` does not move its arguments.
fn seed_unit(prog: &Program, d: &ExamplesDef, row: &ExRow, id: usize) -> Result<FnDef, String> {
    let l = row.line;
    let f = fn_named(prog, &d.func).ok_or_else(|| format!("error: bench at line {}: no function `{}`", d.line, d.func))?;
    if f.params.len() != row.cells.len() {
        return Err(format!("error: bench row at line {}: `{}` takes {} argument(s), the row has {}", l, d.func, f.params.len(), row.cells.len()));
    }
    let (binds, args) = bind_cells(prog, f, row, l, true);
    let the_call = call(l, &d.func, args);
    let src = row_text(row);
    let mut stmts = vec![Stmt::Var { name: "__f".to_string(), ty: None, value: int(l, 0), line: l }];
    stmts.extend(binds);
    let mut n = id * 1000;
    match &f.ret {
        None => {
            stmts.push(Stmt::Expr(the_call));
            stmts.push(stmt_call(l, "__unit", vec![string(l, "ret"), string(l, &src), string(l, "ret"), int(l, l as i64)]));
        }
        Some(rt) => {
            stmts.push(Stmt::Let { name: "__r".to_string(), ty: None, value: the_call, line: l });
            let mut rec = vec![string(l, "ret"), string(l, &src), string(l, "ret"), int(l, l as i64), string(l, "value"), var(l, "__r")];
            // a top-level `Bytes` prints as `Bytes(len)`, which cannot tell two contents of one length apart: the value unit of such a
            // row also reports a CRC-32C of the content, and `--seeds` compares value and digest (lane 364, B-825; records, options and
            // vectors that hold a Bytes are not digested)
            let p = peel(rt);
            if p.name == "Bytes" && p.args.is_empty() {
                let len = call(l, "bytes_len", vec![var(l, "__r")]);
                rec.extend([string(l, "digest"), call(l, "crc32c", vec![var(l, "__r"), int(l, 0), len])]);
            }
            stmts.push(stmt_call(l, "__unit", rec));
            match &row.want {
                Want::Value(w) => stmts.extend(lower_check(&binary(l, BinOp::Eq, var(l, "__r"), resolve(prog, w, rt)), l, Some(src.clone()), &mut n, &[], None)),
                Want::Is(p) => {
                    let mut env = HashMap::new();
                    env.insert("__r".to_string(), rt.clone());
                    stmts.extend(lower_check_in(&ex(l, ExprKind::Is { scrut: Box::new(var(l, "__r")), pat: p.clone(), negated: false }), l, Some(src.clone()), &mut n, &[], Some(prog), false, &env));
                }
                Want::Nothing | Want::Panics(_) => {}
            }
        }
    }
    stmts.push(fail_exit(l));
    Ok(plain(unit_fn(id), block(stmts, None), l))
}

/// The program the units run in: the original functions and types, every selected unit as a function, and a `main`
/// that picks the unit named by its first argument. Test and examples items are dropped.
pub fn build(prog: &Program, units: &[UnitSpec]) -> Result<Program, String> {
    let mut out = prog.clone();
    out.tests.clear();
    out.examples.clear();
    out.benches.clear();
    out.fns.retain(|f| f.name != "main");
    let mut arms = Vec::new();
    for u in units {
        let f = match &u.src {
            Source::Test(t) => test_unit(t, u.id, prog),
            Source::Row(d, r) => row_unit(prog, d, r, u.id)?,
            Source::Bench(d, r) => bench_unit(prog, d, r, u.id)?,
            Source::Seed(d, r) => seed_unit(prog, d, r, u.id)?,
            Source::Rate(d, r) => rate_unit(prog, d, r, u.id)?,
        };
        let l = f.line;
        arms.push(Stmt::Expr(ex(
            l,
            ExprKind::If {
                cond: Box::new(binary(l, BinOp::Eq, call(l, "arg", vec![int(l, 0)]), string(l, &u.id.to_string()))),
                then: block(vec![stmt_call(l, &f.name, vec![])], None),
                els: None,
            },
        )));
        out.fns.push(f);
    }
    // The unit is picked by comparing `arg(0)` with its id as text: no `parse_int` call, so a program that defines its own
    // `parse_int` (the broker does) still builds (lane 048).
    let l = 1;
    arms.push(Stmt::Expr(ex(
        l,
        ExprKind::If {
            cond: Box::new(binary(l, BinOp::Eq, call(l, "arg", vec![int(l, 0)]), string(l, ""))),
            then: block(vec![stmt_call(l, "print", vec![string(l, "@@NOUNIT")]), stmt_call(l, "exit", vec![int(l, 2)])], None),
            els: None,
        },
    )));
    let main_body = block(arms, None);
    out.fns.push(plain("main".to_string(), main_body, l));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b2327_unique_enum_is_not_copied() {
        let src = r#"
unique enum Packet { Raw(Bytes), Code(Int) }
enum Plain { A(Int), B }
fn mk_pkt(n: Int): Packet { Packet::Raw(bytes_new(n)) }
fn consume_pkt(p: Packet): Int {
    match p {
        Packet::Raw(b) => bytes_len(b),
        Packet::Code(k) => k,
    }
}
test "unique_enum_arg_in_check" {
    check consume_pkt(mk_pkt(8)) == 8;
}
pub fn main() {}
"#;
        let prog = crate::parser::parse(src).expect("parse");
        assert!(!copied(&prog, &named_ty("Packet")));
        assert!(copied(&prog, &named_ty("Plain")));
        let specs: Vec<UnitSpec> = prog.tests.iter().enumerate().map(|(id, t)| UnitSpec { id, src: Source::Test(t) }).collect();
        let lowered = build(&prog, &specs).expect("lower");
        crate::front_end_prog(lowered).expect("front_end_prog must pass without bogus E0102");
    }

    #[test]
    fn b2328_borrow_vec_is_not_bindable() {
        let src = r#"
unique type WrapVec { xs: Vec[Int] }
fn build_vec(x: Int): Vec[Int] {
    var xs: Vec[Int] = vec_new();
    vec_push(xs, x);
    xs
}
fn head_vec(xs: borrow Vec[Int]): Int { xs[0] }
fn mk_wrap(x: Int): WrapVec { WrapVec { xs: build_vec(x) } }
fn head_wrap(w: borrow WrapVec): Int { w.xs[0] }
test "borrow_vec_arg_in_check" {
    check head_vec(build_vec(42)) == 42;
    check head_wrap(mk_wrap(7)) == 7;
}
pub fn main() {}
"#;
        let prog = crate::parser::parse(src).expect("parse");
        let specs: Vec<UnitSpec> = prog.tests.iter().enumerate().map(|(id, t)| UnitSpec { id, src: Source::Test(t) }).collect();
        let lowered = build(&prog, &specs).expect("lower");
        crate::front_end_prog(lowered).expect("front_end_prog must pass without bogus E1401");
    }

    #[test]
    fn b2329_cell_struct_is_not_copied_and_e0118_fires() {
        let src = r#"
struct BoxCell { v: Cell[Int], n: Int }
struct OuterCell { inner: BoxCell }
fn bump_cell(c: borrow BoxCell, d: Int): Int {
    c.v.set(c.v.get() + d);
    c.v.get()
}
fn pair_read(c: borrow BoxCell, k: Int): Int {
    c.v.get() * 100 + k
}
test "cell_alias_bypasses_e0118_in_test" {
    arena a budget 1024 {
        let c = BoxCell.new_in(a, v: 10, n: 1);
        check pair_read(c, bump_cell(c, 5)) == 1015;
    }
}
pub fn main() {}
"#;
        let prog = crate::parser::parse(src).expect("parse");
        assert!(!copied(&prog, &named_ty("BoxCell")));
        assert!(!copied(&prog, &named_ty("OuterCell")));
        let specs: Vec<UnitSpec> = prog.tests.iter().enumerate().map(|(id, t)| UnitSpec { id, src: Source::Test(t) }).collect();
        let lowered = build(&prog, &specs).expect("lower");
        let errs = crate::front_end_prog(lowered).expect_err("must reject aliased Cell borrow with E0118");
        assert!(errs.iter().any(|e| e.contains("E0118")), "expected E0118, got {:?}", errs);
    }

    #[test]
    fn b2216_binary_check_does_not_let_bind_scoped_operands() {
        let src = r#"
unique type Boxed { o: Option[Bytes] }
fn mkn(n: Int): Boxed { Boxed { o: Some(bytes_new(n)) } }
fn eq_opt(a: Int, b: Int): Bool { a == b }
test "scoped_operands_in_binary_check" {
    check { mkn(1).o } != None;
    check (if true { mkn(2).o } else { None }) != None;
    check (match 1 { 1 => mkn(3).o, _ => None }) != None;
    check eq_opt(1 + 2, 3) == true;
}
pub fn main() {
    discard ({ mkn(1).o } != None);
}
"#;
        let prog = crate::parser::parse(src).expect("parse");
        let specs: Vec<UnitSpec> = prog.tests.iter().enumerate().map(|(id, t)| UnitSpec { id, src: Source::Test(t) }).collect();
        let lowered = build(&prog, &specs).expect("lower");
        crate::front_end_prog(lowered).expect("scoped operands in Binary check must match main acceptance without E0110");
    }
}
