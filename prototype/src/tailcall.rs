//! Lane 065, R-TCE-1: a self call in tail position reuses the caller's place when nothing of the caller is needed
//! after it. This module decides, from the syntax alone, which calls qualify; cgen and the interpreter both read the
//! same decision, so the two backends agree. A call that looks like a tail call and is excluded keeps the ordinary
//! call and gets a warning that names the reason (`warnings`).
//!
//! Tail positions: the body's value, the value of an `if` (with an `else`) or `match` in tail position, the tail of a
//! block in tail position, and the operand of a `return` anywhere outside a loop. Exclusions (any one excludes a call):
//! - POINTS: an argument of a `var` parameter; a borrowed argument that names a variable other than a parameter of
//!   this function, or is a slice; (`var`/slice of a local, the musttail rule: no pointer into the caller's frame).
//! - RELEASE: a `let`/`var` binding on the path to the call; a parameter that is not a scalar and not borrowed or
//!   `var` (it may need release at return); a borrowed argument that is a call (a temporary to free); a call, method,
//!   or other value-making expression in a `match` scrutinee (the scrutinee is held until the arm ends).
//! - STATE: the function is a state machine (it can wait or is a spawn target): each call needs its own frame.

use crate::parser::{Block, Expr, ExprKind, FnDef, Program, Stmt};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

/// The reason text used in the warning (Layer 2 words; the human reads it after "because").
pub const REASON_POINTS: &str = "an argument points at a variable of this call (`var`/slice of a local)";
pub const REASON_TEMP: &str = "an argument builds a counted (recursive-type) value that must be released after the call";
pub const REASON_RELEASE: &str = "something may need to be released after the call";
pub const REASON_SHAPE: &str = "the two functions do not share a register-only scalar signature (Int, Bool, Float, Unit; the same return type) that gcc can tail-call";
pub const REASON_STATE_SELF: &str = "this function can wait (it is a state machine) and each call gets its own frame";
pub const REASON_STATE: &str = "one of the two functions can suspend (it is a state machine), so the call is not a plain jump";

/// The scalar parameter types: a value of these owns nothing, so a call may drop it without a release.
const SCALARS: &[&str] = &["Int", "Bool", "Float", "Str", "Unit"];

/// One call in tail position to the function itself or to a group member: its node address (the key the backends use),
/// its line, its verdict, and the callee of a mutual call (None for a self call).
pub struct Site {
    pub key: usize,
    pub line: usize,
    pub reason: Option<&'static str>,
    pub callee: Option<String>,
}

/// The signature facts the mutual rule reads: parameter type names and the return type name.
struct Sig {
    params: Vec<String>,
    ret: String,
}

/// The call-cycle groups of a program (lane 065, probe (e)): the strongly connected component of each function on a
/// call cycle, the plain functions (not state machines), and the signatures.
#[derive(Default)]
pub struct Group {
    scc: HashMap<String, usize>,
    plain: HashSet<String>,
    sig: HashMap<String, Sig>,
    /// Lane 065 K1: the types that hold a counted node (a recursive type, or one that reaches one), and the functions
    /// that return such a type. An argument that makes one of these is a counted temporary the call must release.
    holding: HashSet<String>,
    counted_fns: HashSet<String>,
}

/// The group facts of a program. `plain` is cgen's state-machine classification, inverted (cgen::plain_fns).
pub fn group(prog: &Program) -> Group {
    let ids = crate::allocs::scc_ids(prog);
    let plain = crate::cgen::plain_fns(prog);
    let mut g = Group::default();
    for (i, f) in prog.fns.iter().enumerate() {
        if let Some(id) = ids[i] {
            g.scc.insert(f.name.clone(), id);
        }
        if plain[i] {
            g.plain.insert(f.name.clone());
        }
        let params = f.params.iter().map(|p| p.ty.name.clone()).collect();
        let ret = f.ret.as_ref().map_or_else(|| "Unit".to_string(), |t| t.name.clone());
        g.sig.insert(f.name.clone(), Sig { params, ret });
    }
    g.holding = holding_types(prog);
    if !g.holding.is_empty() {
        for f in &prog.fns {
            if f.ret.as_ref().is_some_and(|t| mentions(t, &g.holding)) {
                g.counted_fns.insert(f.name.clone());
            }
        }
    }
    g
}

fn mentions(t: &crate::parser::Type, set: &HashSet<String>) -> bool {
    set.contains(&t.name) || t.args.iter().any(|a| mentions(a, set))
}

/// The types of a recursive group (a type that reaches itself through its fields) and every type that reaches one.
fn holding_types(prog: &Program) -> HashSet<String> {
    let mut edges: HashMap<&str, Vec<&crate::parser::Type>> = HashMap::new();
    for s in &prog.structs {
        edges.entry(s.name.as_str()).or_default().extend(s.fields.iter().map(|(_, t)| t));
    }
    for e in &prog.enums {
        edges.entry(e.name.as_str()).or_default().extend(e.variants.iter().flat_map(|(_, v)| v.iter()));
    }
    fn names<'t>(t: &'t crate::parser::Type, out: &mut Vec<&'t str>) {
        out.push(t.name.as_str());
        for a in &t.args {
            names(a, out);
        }
    }
    let reach = |from: &str| -> HashSet<String> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = vec![from.to_string()];
        let mut first = true;
        while let Some(n) = stack.pop() {
            if !first && !seen.insert(n.clone()) {
                continue;
            }
            first = false;
            if let Some(ts) = edges.get(n.as_str()) {
                for t in ts {
                    let mut v = Vec::new();
                    names(t, &mut v);
                    stack.extend(v.into_iter().filter(|x| edges.contains_key(x)).map(String::from));
                }
            }
        }
        seen
    };
    let mut group: HashSet<String> = HashSet::new();
    let reaches: HashMap<&str, HashSet<String>> = edges.keys().map(|k| (*k, reach(k))).collect();
    for (k, r) in &reaches {
        if r.contains(*k) {
            group.insert(k.to_string());
        }
    }
    let mut out = group.clone();
    for (k, r) in &reaches {
        if r.iter().any(|x| group.contains(x)) {
            out.insert(k.to_string());
        }
    }
    out
}

/// Parameter and return type names that gcc passes and returns in registers, with the same meaning in C.
/// Lane 927 (B-2209): only Int, Bool and Float parameters are admitted, so no counted value is read by the `expr_mv` of a mutual
/// tail call's argument; widen MT_PARAMS only together with the `tco_i` slots of `tail_self_call` (cgen.rs).
const MT_PARAMS: &[&str] = &["Int", "Bool", "Float"];
const MT_RETS: &[&str] = &["Int", "Bool", "Float", "Unit"];

/// Both signatures have the same return type, scalar parameters, and at most six integer-class and eight float-class
/// parameters each, so neither call passes anything on the stack (the case gcc rejects at -O0).
fn musttail_shape(a: &Sig, b: &Sig) -> bool {
    let fits = |s: &Sig| {
        s.params.iter().all(|p| MT_PARAMS.contains(&p.as_str()))
            && s.params.iter().filter(|p| p.as_str() != "Float").count() <= 6
            && s.params.iter().filter(|p| p.as_str() == "Float").count() <= 8
    };
    a.ret == b.ret && MT_RETS.contains(&a.ret.as_str()) && fits(a) && fits(b)
}

impl Group {
    /// `callee` is another function of the caller's group (a mutual call candidate).
    fn mutual(&self, caller: &str, callee: &str) -> bool {
        callee != caller
            && matches!((self.scc.get(caller), self.scc.get(callee)), (Some(a), Some(b)) if a == b)
    }

    fn mutual_reason(&self, caller: &str, callee: &str) -> Option<&'static str> {
        if !self.plain.contains(caller) || !self.plain.contains(callee) {
            return Some(REASON_STATE);
        }
        match (self.sig.get(caller), self.sig.get(callee)) {
            (Some(a), Some(b)) if musttail_shape(a, b) => None,
            _ => Some(REASON_SHAPE),
        }
    }
}

/// The node address of an expression: the key that identifies a call node in both backends.
pub fn key(e: &Expr) -> usize {
    e as *const Expr as usize
}

/// The self calls and mutual calls of `def` in tail position, each with its verdict (None: lowered to a jump).
pub fn sites(def: &FnDef, g: &Group) -> Vec<Site> {
    let mut w = Walk { def, g, out: Vec::new() };
    w.block_tail(&def.body, false, None);
    w.block_returns(&def.body, false, None);
    w.out
}

/// The keys of the calls that are lowered to a jump (a self call) or a musttail/frame replacement (a mutual call).
pub fn lowered(def: &FnDef, g: &Group) -> HashSet<usize> {
    sites(def, g).into_iter().filter(|s| s.reason.is_none()).map(|s| s.key).collect()
}

/// Whether W1612 is on globally for this run (tests/explicit switch), or per-package from manifests (`NON_TAIL_PKGS`, B-1449).
static NON_TAIL_LINT: AtomicBool = AtomicBool::new(false);

thread_local! {
    static NON_TAIL_PKGS: std::cell::RefCell<HashSet<String>> = std::cell::RefCell::new(HashSet::new());
}

/// Switches W1612 on or off globally.
#[allow(dead_code)]
pub fn set_non_tail_lint(on: bool) {
    NON_TAIL_LINT.store(on, Ordering::Relaxed);
}

/// Sets the package names for which W1612 is enabled (`warn_non_tail_self_call = true`, B-1449).
pub fn set_non_tail_pkgs(pkgs: HashSet<String>) {
    NON_TAIL_PKGS.with(|p| *p.borrow_mut() = pkgs);
}

/// The warnings of a checked program: one per excluded tail-looking self call (W1610) or mutual call (W1611), and, when
/// the opt-in lint is on for a function's package (or globally), one per self call that is not in tail position (W1612).
pub fn warnings(prog: &Program) -> Vec<String> {
    let global = NON_TAIL_LINT.load(Ordering::Relaxed);
    let mut out = NON_TAIL_PKGS.with(|p| warnings_for_pkgs(prog, global, &p.borrow()));
    out.extend(crate::pkg::take_w1613_warnings());
    out
}

/// `warnings`, with a global W1612 switch given.
#[allow(dead_code)]
pub fn warnings_with(prog: &Program, non_tail: bool) -> Vec<String> {
    warnings_for_pkgs(prog, non_tail, &HashSet::new())
}

/// `warnings`, enabling W1612 globally (`non_tail`) or for functions whose `f.pkg` is in `pkgs` (`B-1449`).
pub fn warnings_for_pkgs(prog: &Program, non_tail: bool, pkgs: &HashSet<String>) -> Vec<String> {
    let g = group(prog);
    let mut v = Vec::new();
    let any_non_tail = non_tail || !pkgs.is_empty();
    let self_calls = if any_non_tail { crate::types::self_calls(prog) } else { Vec::new() };
    let mut reported: HashSet<(String, usize, usize)> = HashSet::new();
    for f in &prog.fns {
        let found = sites(f, &g);
        for s in &found {
            if let Some(r) = s.reason {
                v.push(match &s.callee {
                    None => format!(
                        "warning[W1610]: `{}` calls itself as its last step, but this call keeps a place until the inner one returns because {}, so a very deep chain can run out of room at line {}",
                        f.name, r, s.line
                    ),
                    Some(c) => format!(
                        "warning[W1611]: this call is the last step but may use stack: `{}` calls `{}` in tail position, and the call keeps a place until `{}` returns because {}, so a very deep chain can run out of room at line {}",
                        f.name, c, c, r, s.line
                    ),
                });
            }
        }
        let fn_non_tail = non_tail || (!f.pkg.is_empty() && pkgs.contains(&f.pkg));
        if fn_non_tail {
            // The self calls in tail position (with or without a W1610) are not W1612. A call can be recorded twice (as the
            // body's value and as a `return`), so the tail calls are counted by node; each line is counted once per call.
            let mut keys: HashSet<usize> = HashSet::new();
            let mut tail: Vec<usize> = found.iter().filter(|s| s.callee.is_none() && keys.insert(s.key)).map(|s| s.line).collect();
            // An instance of a generic function or impl (`f[Int]`) has the calls of the source function: one warning per call.
            let base = f.name.split('[').next().unwrap_or(&f.name).to_string();
            let mut nth: HashMap<usize, usize> = HashMap::new();
            for (_, line) in self_calls.iter().filter(|(n, _)| *n == f.name) {
                if let Some(i) = tail.iter().position(|l| l == line) {
                    tail.swap_remove(i);
                    continue;
                }
                let k = nth.entry(*line).or_insert(0);
                *k += 1;
                if reported.insert((base.clone(), *line, *k)) {
                    v.push(format!(
                        "warning[W1612]: `{}` calls itself here, but not as its last step, so each level keeps a place until the inner one returns and a very deep chain can run out of room at line {}",
                        base, line
                    ));
                }
            }
        }
    }
    v
}

fn has_local(b: &Block) -> bool {
    b.stmts.iter().any(|s| matches!(s, Stmt::Let { .. } | Stmt::Var { .. } | Stmt::LetPair { .. } | Stmt::LetFields { .. }))
}

/// Expressions that make no value needing release: literals, names, operators over them.
fn plain(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => true,
        ExprKind::Binary { lhs, rhs, .. } => plain(lhs) && plain(rhs),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) => plain(x),
        ExprKind::Field { base, .. } => plain(base),
        _ => false,
    }
}

struct Walk<'d> {
    def: &'d FnDef,
    g: &'d Group,
    out: Vec<Site>,
}

impl<'d> Walk<'d> {
    fn is_param(&self, n: &str) -> bool {
        self.def.params.iter().any(|p| p.name == n)
    }

    /// A value of `e` that is in tail position: a self call is recorded, control flow is followed.
    fn tail_expr(&mut self, e: &Expr, locals: bool, pending: Option<&'static str>) {
        match &e.kind {
            ExprKind::Call { name, args, .. } if *name == self.def.name => {
                let reason = pending
                    .or_else(|| if self.g.plain.contains(&self.def.name) { None } else { Some(REASON_STATE_SELF) })
                    .or_else(|| if locals { Some(REASON_RELEASE) } else { self.verdict(args) });
                self.out.push(Site { key: key(e), line: e.line, reason, callee: None });
            }
            ExprKind::Call { name, args, .. } if self.g.mutual(&self.def.name, name) => {
                let reason = pending
                    .or_else(|| if locals { Some(REASON_RELEASE) } else { self.g.mutual_reason(&self.def.name, name) })
                    .or_else(|| if args.iter().any(|a| self.makes_counted(a)) { Some(REASON_TEMP) } else { None });
                self.out.push(Site { key: key(e), line: e.line, reason, callee: Some(name.clone()) });
            }
            ExprKind::If { then, els: Some(els), .. } => {
                // A condition leaves nothing owned behind: cgen releases its counted temporaries right after the test (B1).
                let p = pending;
                self.block_tail(then, locals, p);
                self.block_tail(els, locals, p);
            }
            ExprKind::Match { scrut, arms } => {
                let p = self.test_pending(scrut, pending);
                for a in arms {
                    self.tail_expr(&a.body, locals, p);
                }
            }
            ExprKind::Block(b) => self.block_tail(b, locals, pending),
            // A `with` closes its resource after the body's value (R-OWN-12): something is released after the call.
            ExprKind::With { body, .. } => self.block_tail(body, true, pending),
            _ => {}
        }
    }

    fn test_pending(&self, e: &Expr, pending: Option<&'static str>) -> Option<&'static str> {
        pending.or_else(|| if plain(e) { None } else { Some(REASON_RELEASE) })
    }

    /// A block whose value is in tail position.
    fn block_tail(&mut self, b: &Block, locals: bool, pending: Option<&'static str>) {
        let locals = locals || has_local(b);
        if let Some(t) = &b.tail {
            self.tail_expr(t, locals, pending);
        }
        self.block_returns(b, locals, pending);
    }

    /// The `return` statements of a block: their operands are in tail position wherever they sit outside a loop.
    fn block_returns(&mut self, b: &Block, locals: bool, pending: Option<&'static str>) {
        let locals = locals || has_local(b);
        for s in &b.stmts {
            match s {
                Stmt::Return(e, _) => self.tail_expr(e, locals, pending),
                Stmt::Expr(e) | Stmt::Discard(e) => self.returns_in(e, locals, pending),
                _ => {}
            }
        }
        if let Some(t) = &b.tail {
            self.returns_in(t, locals, pending);
        }
    }

    /// Returns nested in a statement-level `if`, `match` or block: their value is discarded, but a `return` in them
    /// still ends the function.
    fn returns_in(&mut self, e: &Expr, locals: bool, pending: Option<&'static str>) {
        match &e.kind {
            ExprKind::If { then, els, .. } => {
                let p = pending;
                self.block_returns(then, locals, p);
                if let Some(els) = els {
                    self.block_returns(els, locals, p);
                }
            }
            ExprKind::Match { scrut, arms } => {
                let p = self.test_pending(scrut, pending);
                for a in arms {
                    self.returns_in(&a.body, locals, p);
                }
            }
            ExprKind::Select { arms, .. } => {
                for a in arms {
                    self.returns_in(&a.body, locals, Some(REASON_RELEASE));
                }
            }
            ExprKind::Block(b) => self.block_returns(b, locals, pending),
            ExprKind::With { body, .. } => self.block_returns(body, true, pending),
            _ => {}
        }
    }

    /// The first reason an argument list cannot be a jump, or None.
    fn verdict(&self, args: &[Expr]) -> Option<&'static str> {
        if args.iter().any(|a| self.makes_counted(a)) {
            return Some(REASON_TEMP);
        }
        for p in &self.def.params {
            let scalar = SCALARS.contains(&p.ty.name.as_str());
            if p.ty.name != "borrow" && p.ty.name != "var" && !scalar {
                return Some(REASON_RELEASE);
            }
        }
        for (a, p) in args.iter().zip(self.def.params.iter()) {
            if p.ty.name == "var" {
                return Some(REASON_POINTS);
            }
            if p.ty.name == "borrow" {
                if let Some(r) = self.borrowed_arg(a) {
                    return Some(r);
                }
            }
        }
        None
    }

    /// Whether `e` contains an expression that makes a counted temporary: a constructor of a type that holds a counted
    /// node, or a call that returns one (lane 065 K1: the call's release code would sit after the jump).
    fn makes_counted(&self, e: &Expr) -> bool {
        if self.g.holding.is_empty() {
            return false;
        }
        let any = |v: &[Expr]| v.iter().any(|x| self.makes_counted(x));
        let blk = |b: &Block| {
            b.stmts.iter().any(|s| match s {
                Stmt::Let { value, .. } | Stmt::Var { value, .. } => self.makes_counted(value),
                Stmt::Return(x, _) | Stmt::Expr(x) | Stmt::Discard(x) => self.makes_counted(x),
                _ => false,
            }) || b.tail.as_ref().is_some_and(|t| self.makes_counted(t))
        };
        match &e.kind {
            ExprKind::Variant { ty, args, .. } => self.g.holding.contains(ty) || any(args),
            ExprKind::StructLit { name, fields } => {
                self.g.holding.contains(name) || fields.iter().any(|(_, x)| self.makes_counted(x))
            }
            ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, x)| self.makes_counted(x)),
            ExprKind::Call { name, args, .. } => self.g.counted_fns.contains(name) || any(args),
            ExprKind::Method { recv, name, args, .. } => {
                self.g.counted_fns.contains(name) || self.makes_counted(recv) || any(args)
            }
            ExprKind::Spawn { args, .. } => any(args),
            ExprKind::Binary { lhs, rhs, .. } => self.makes_counted(lhs) || self.makes_counted(rhs),
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => self.makes_counted(x),
            ExprKind::Field { base, .. } => self.makes_counted(base),
            ExprKind::Index { base, index } => self.makes_counted(base) || self.makes_counted(index),
            ExprKind::VecLit(v) => any(v),
            ExprKind::Decode { arg, .. } => self.makes_counted(arg),
            ExprKind::Is { scrut, .. } => self.makes_counted(scrut),
            ExprKind::If { cond, then, els } => {
                self.makes_counted(cond) || blk(then) || els.as_ref().is_some_and(|b| blk(b))
            }
            ExprKind::Match { scrut, arms } => self.makes_counted(scrut) || arms.iter().any(|a| self.makes_counted(&a.body)),
            ExprKind::Select { arms, .. } => arms.iter().any(|a| {
                let hdr = match &a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => self.makes_counted(chan),
                    crate::parser::SelectArmKind::Send { chan, val } => self.makes_counted(chan) || self.makes_counted(val),
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => self.makes_counted(ctx),
                    crate::parser::SelectArmKind::After(ms) => self.makes_counted(ms),
                    crate::parser::SelectArmKind::Default => false,
                };
                hdr || self.makes_counted(&a.body)
            }),
            ExprKind::Block(b) | ExprKind::TryBlock(b) => blk(b),
            ExprKind::Arena { block, .. } => blk(block),
            ExprKind::With { value, body, .. } => self.makes_counted(value) || blk(body),
            _ => false,
        }
    }

    fn borrowed_arg(&self, a: &Expr) -> Option<&'static str> {
        match &a.kind {
            ExprKind::Var(n) => if self.is_param(n) { None } else { Some(REASON_POINTS) },
            ExprKind::Call { name, .. } if name == "slice" => Some(REASON_POINTS),
            ExprKind::Call { .. } | ExprKind::Method { .. } => Some(REASON_RELEASE),
            ExprKind::Field { base, .. } => self.borrowed_arg(base),
            _ if plain(a) => None,
            _ => Some(REASON_RELEASE),
        }
    }
}
