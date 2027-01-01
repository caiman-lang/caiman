//! AST to MIR lowering (lane 017). The input is a program that passed `checker::check` and `types::check`.
//!
//! Move positions follow `interp.rs`'s compiler (`expr_move`), so the two interpreters agree on which reads empty a
//! resource (R-OWN-9). Every user local that can own something gets a `Drop` on every way out of its scope (fall
//! through, `return`, `break`, `continue`, `?`), and the verifier checks that.

use crate::mir::*;
use crate::mir_hir::{self, lit, strip, Ctx, FastMap, RangeFact, Ty};
use crate::parser::{BinOp, Block as AstBlock, Expr, ExprKind, FnDef, IntTy, Pat, Program, SelectArmKind, Stmt as AstStmt};
use std::collections::{BTreeMap, HashSet};
use std::collections::HashMap;
use std::rc::Rc;

fn is_syncx_owned_name(name: &str, hir: &Ctx) -> bool {
    matches!(
        name,
        "MutexGuard"
            | "OnceTicket"
            | "PoolInitTicket"
            | "EgWorker"
            | "SfLeader"
            | "OneshotTx"
            | "OneshotRx"
            | "OneshotPair"
            | "BroadcastRx"
            | "BroadcastPair"
            | "OnceAcquire"
            | "PoolAcquire"
            | "SfOutcome"
    ) || (name == "Lease" && !hir.structs.contains_key("Lease"))
}

fn is_syncx_counted_name(name: &str, hir: &Ctx) -> bool {
    matches!(
        name,
        "Mutex"
            | "Watch"
            | "WatchTx"
            | "WatchRx"
            | "WatchPair"
            | "RwSnapshot"
            | "OnceCell"
            | "BroadcastTx"
            | "Pool"
            | "Singleflight"
            | "ErrGroup"
    ) && !hir.structs.contains_key(name)
}

fn has_syncx_owned(ty: &crate::parser::Type, hir: &Ctx) -> bool {
    let mut base = ty;
    while matches!(base.name.as_str(), "borrow" | "unique" | "var") && base.args.len() == 1 {
        base = &base.args[0];
    }
    if is_syncx_owned_name(&base.name, hir) {
        return true;
    }
    matches!(base.name.as_str(), "Result" | "Option") && base.args.iter().any(|a| has_syncx_owned(a, hir))
}

fn class_of(t: &Option<Ty>, hir: &Ctx) -> Class {
    let Some(ty) = t.as_ref() else {
        return Class::Unknown;
    };
    let s = strip(ty);
    if s.name == "borrow" {
        return Class::Borrow;
    }
    if is_syncx_owned_name(&s.name, hir) {
        return Class::Resource;
    }
    if is_syncx_counted_name(&s.name, hir) {
        return Class::Counted;
    }
    if matches!(s.name.as_str(), "Result" | "Option") && s.args.iter().any(|a| has_syncx_owned(a, hir)) {
        return Class::Unique;
    }
    mir_hir::class_of(t, hir)
}

fn local_type(name: &str, args: Vec<crate::parser::Type>) -> Ty {
    Rc::new(crate::parser::Type { name: name.to_string(), args, source: None, region: None })
}

fn extract_arg(t: &Option<Ty>, expected: &str, idx: usize) -> Option<crate::parser::Type> {
    let ty = t.as_ref()?;
    let s = strip(ty);
    if s.name == expected {
        s.args.get(idx).cloned()
    } else {
        None
    }
}

fn hole_ty() -> crate::parser::Type {
    crate::parser::Type { name: crate::mir_hir::HOLE.to_string(), args: Vec::new(), source: None, region: None }
}

fn syncx_err_ty() -> crate::parser::Type {
    crate::parser::Type { name: "SyncxErr".to_string(), args: Vec::new(), source: None, region: None }
}

fn local_builtin_ret(cx: &Ctx, name: &str, first: Option<Ty>, second: Option<Ty>) -> Option<Ty> {
    let t_or_hole = |expected: &str, idx: usize| -> crate::parser::Type {
        extract_arg(&first, expected, idx).unwrap_or_else(hole_ty)
    };
    let s_or_hole = || -> crate::parser::Type {
        first.as_ref().map(|t| (**t).clone()).unwrap_or_else(hole_ty)
    };
    let unit_ty = || (*cx.named("Unit")).clone();
    let int_ty = || (*cx.named("Int")).clone();
    match name {
        "__rt_ctx_clock_ns" | "__rt_ctx_cur_rf_num" | "__rt_ctx_scope_enter" | "__rt_ctx_cancel_new"
        | "__rt_ctx_siphash" | "__rt_drain_install" | "__rt_drain_state" | "__rt_drain_sig"
        | "__rt_drain_dl_ns" | "__rt_drain_accept_tok" | "__rt_drain_inflight_tok"
        | "__syncx_rcu_publish" | "__syncx_rcu_seq" | "__syncx_rcu_seen_seq" | "__syncx_bcast_send" => Some(cx.named("Int")),
        "__rt_ctx_cancel_is_fired" | "__rt_ctx_was_canceled" | "__syncx_oneshot_send"
        | "__syncx_oneshot_abort" | "__syncx_sf_forget_int" | "__syncx_sf_forget_bytes" => Some(cx.named("Bool")),
        "__rt_ctx_cancel_fire" | "__rt_ctx_scope_exit" | "__rt_drain_trigger" | "__rt_drain_sim_schedule"
        | "__syncx_vault_put" | "__syncx_guard_set" | "__syncx_rcu_mark_seen" | "__syncx_oneshot_close_rx"
        | "__syncx_bcast_close" | "__syncx_pool_abort" | "__syncx_eg_ok" | "__syncx_eg_fail" => Some(cx.named("Unit")),
        "__rt_drain_wait_chan" | "__syncx_vault_wait_chan" | "__syncx_rcu_wait_chan"
        | "__syncx_oneshot_wait_chan" | "__syncx_once_wait_chan" | "__syncx_bcast_wait_chan"
        | "__syncx_pool_wait_chan" | "__syncx_eg_sem_chan" | "__syncx_eg_wait_chan" => Some(cx.channel()),
        "__syncx_vault_new" => Some(local_type("Mutex", vec![s_or_hole()])),
        "__syncx_vault_take" => Some(local_type("Option", vec![t_or_hole("Mutex", 0)])),
        "__syncx_guard_make" => Some(local_type("MutexGuard", vec![t_or_hole("Mutex", 0)])),
        "__syncx_guard_get" => Some(local_type("borrow", vec![t_or_hole("MutexGuard", 0)])),
        "__syncx_guard_release" | "__syncx_once_commit" | "__syncx_once_abort"
        | "__syncx_lease_return" | "__syncx_lease_evict" => Some(local_type("Result", vec![syncx_err_ty(), unit_ty()])),
        "__syncx_rcu_new" => Some(local_type("WatchPair", vec![s_or_hole()])),
        "__syncx_rcu_load" => Some(Rc::new(extract_arg(&first, "RwSnapshot", 0).unwrap_or_else(|| t_or_hole("WatchRx", 0)))),
        "__syncx_rcu_snap" => Some(local_type("RwSnapshot", vec![extract_arg(&first, "WatchRx", 0).unwrap_or_else(|| t_or_hole("Watch", 0))])),
        "__syncx_rcu_sub" => Some(local_type("WatchRx", vec![t_or_hole("WatchTx", 0)])),
        "__syncx_oneshot_new" => Some(local_type("OneshotPair", vec![hole_ty()])),
        "__syncx_oneshot_tx" => Some(local_type("OneshotTx", vec![t_or_hole("OneshotPair", 0)])),
        "__syncx_oneshot_rx" => Some(local_type("OneshotRx", vec![t_or_hole("OneshotPair", 0)])),
        "__syncx_oneshot_try_recv" => Some(local_type("Result", vec![syncx_err_ty(), t_or_hole("OneshotRx", 0)])),
        "__syncx_once_new" => Some(local_type("OnceCell", vec![hole_ty()])),
        "__syncx_once_get" => Some(local_type("Option", vec![t_or_hole("OnceCell", 0)])),
        "__syncx_once_start" => Some(local_type("Option", vec![local_type_raw("OnceAcquire", vec![t_or_hole("OnceCell", 0)])])),
        "__syncx_bcast_new" => Some(local_type("BroadcastPair", vec![hole_ty()])),
        "__syncx_bcast_sub" => Some(local_type("BroadcastRx", vec![t_or_hole("BroadcastTx", 0)])),
        "__syncx_bcast_try_recv" => Some(local_type("Result", vec![syncx_err_ty(), t_or_hole("BroadcastRx", 0)])),
        "__syncx_pool_new" => Some(local_type("Pool", vec![hole_ty()])),
        "__syncx_pool_acquire" => Some(local_type("Result", vec![syncx_err_ty(), local_type_raw("PoolAcquire", vec![t_or_hole("Pool", 0)])])),
        "__syncx_pool_commit" => Some(local_type("Result", vec![syncx_err_ty(), local_type_raw("Lease", vec![t_or_hole("PoolInitTicket", 0)])])),
        "__syncx_lease_get" => Some(local_type("borrow", vec![t_or_hole("Lease", 0)])),
        "__syncx_sf_new" => Some(local_type("Singleflight", vec![hole_ty(), hole_ty()])),
        "__syncx_sf_enter_int" | "__syncx_sf_enter_bytes" => {
            let v = t_or_hole("Singleflight", 0);
            let e = t_or_hole("Singleflight", 1);
            Some(local_type("Result", vec![syncx_err_ty(), local_type_raw("SfLeader", vec![v, e])]))
        }
        "__syncx_sf_finish" => Some(local_type("Result", vec![syncx_err_ty(), int_ty()])),
        "__syncx_eg_new" => Some(local_type("ErrGroup", vec![hole_ty()])),
        "__syncx_eg_ctx" => Some(cx.named("Context")),
        "__syncx_eg_checkout" => Some(local_type("Result", vec![syncx_err_ty(), local_type_raw("EgWorker", vec![t_or_hole("ErrGroup", 0)])])),
        "__syncx_eg_wait" => Some(local_type("Result", vec![t_or_hole("ErrGroup", 0), unit_ty()])),
        _ => cx.builtin_ret(name, first.or(second).filter(|_| name == "__none__")),
    }
}

fn local_type_raw(name: &str, args: Vec<crate::parser::Type>) -> crate::parser::Type {
    crate::parser::Type { name: name.to_string(), args, source: None, region: None }
}

fn syncx_payload_types(ty: &str, name: &str, st: &Option<Ty>, n: usize) -> Option<Vec<Option<Ty>>> {
    let args: Vec<crate::parser::Type> = st.as_ref().map(|t| strip(t).args.clone()).unwrap_or_default();
    let t_or_hole = |idx: usize| args.get(idx).cloned().unwrap_or_else(hole_ty);
    let out = match (ty, name) {
        ("OnceAcquire", "Ready") => vec![Some(Rc::new(t_or_hole(0)))],
        ("OnceAcquire", "Init") => vec![Some(local_type("OnceTicket", vec![t_or_hole(0)]))],
        ("PoolAcquire", "Hit") => vec![Some(local_type("Lease", vec![t_or_hole(0)]))],
        ("PoolAcquire", "Init") => vec![Some(local_type("PoolInitTicket", vec![t_or_hole(0)]))],
        ("SfOutcome", "Lead") => vec![Some(local_type("SfLeader", vec![t_or_hole(0), t_or_hole(1)]))],
        ("SfOutcome", "Shared") => vec![
            Some(local_type("Result", vec![t_or_hole(1), t_or_hole(0)])),
            Some(local_type("Int", Vec::new())),
        ],
        _ => return None,
    };
    let mut res = out;
    res.resize(n, None);
    Some(res)
}

/// The builtins that can park a riverflow, and why.
pub fn suspend_kind(name: &str) -> Option<SuspendKind> {
    Some(match name {
        // Lane 351 (D2): the audited reveal's send parks as `send` does; the executor runs it by name (interp.rs).
        "send" | "__cls_audit_send" => SuspendKind::Send,
        "recv" => SuspendKind::Recv,
        "yield" => SuspendKind::Yield,
        "race" => SuspendKind::Race,
        "tcp_accept" | "tcp_connect" | "tcp_connect_to" | "tcp_read" | "stdin_read" | "tcp_write" | "tcp_sendfile" => SuspendKind::Io,
        _ => return None,
    })
}

/// Lowering counters the report quotes.
#[derive(Debug, Default, Clone)]
pub struct LowerStats {
    /// Nanoseconds spent building the program-wide tables, and lowering the functions.
    pub setup_ns: u128,
    pub body_ns: u128,
    /// Forms this lowering does not handle yet (Vec stage A, lane 121): the program is reported as unsupported, not lowered.
    pub unsupported: Vec<String>,
}

struct LCtx<'a> {
    /// The unsupported forms met while lowering (see `LowerStats::unsupported`).
    unsupported: std::cell::RefCell<Vec<String>>,
    hir: Ctx<'a>,
    decls: FastMap<&'a str, Vec<(String, String)>>,
    plans: HashMap<String, crate::layout::Plan>,
    /// Lane 895 (B-1881): `CAIMAN_MIR_LEND=off` turns the lending of a value passed to a `borrow` parameter off (the base lowering).
    lend: bool,
}

impl<'a> LCtx<'a> {
    fn is_user(&self, name: &str) -> bool {
        self.hir.fns.contains_key(name)
    }
}

/// Whether evaluating the expression may run user code or a block, which can change a local.
fn has_call(cx: &LCtx, e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => false,
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Field { base: x, .. } | ExprKind::Is { scrut: x, .. } => has_call(cx, x),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => has_call(cx, lhs) || has_call(cx, rhs),
        ExprKind::VecLit(xs) | ExprKind::Variant { args: xs, .. } => xs.iter().any(|x| has_call(cx, x)),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, x)| has_call(cx, x)),
        ExprKind::Call { name, args, .. } => {
            cx.is_user(name) || !crate::checker::is_builtin_name(name) || matches!(name.as_str(), "retry" | "race") || args.iter().any(|x| has_call(cx, x))
        }
        _ => true,
    }
}

/// Lane 534 (D3): a later argument may change a lent root when it may run user code (`has_call`) or contains an in-place builtin, which
/// changes a buffer without a user call.
fn may_change_root(cx: &LCtx, e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => false,
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Not(x) | ExprKind::Field { base: x, .. } | ExprKind::Is { scrut: x, .. } => may_change_root(cx, x),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => may_change_root(cx, lhs) || may_change_root(cx, rhs),
        ExprKind::VecLit(xs) | ExprKind::Variant { args: xs, .. } => xs.iter().any(|x| may_change_root(cx, x)),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, x)| may_change_root(cx, x)),
        ExprKind::Call { name, args, .. } => {
            has_call(cx, e) || (!cx.is_user(name) && crate::interp::mutator_buffer(name).is_some()) || args.iter().any(|x| may_change_root(cx, x))
        }
        _ => true,
    }
}

/// Lane 527 (D1): whether evaluating `e` may write the local named `n`, at any depth: an assignment to `n` or to a field or element of it
/// (`Assign`, `SetVar`, `IndexAssign`), the bare name (or a field path rooted at it) passed to a `var` parameter of a user function (a
/// `Trait::m[T]` call whose first parameter is `var self` included), or a method called on `n` or a field path rooted at it (`Cell.set`).
/// A name rebound inside `e` counts as written when `e` passes it to a `var` parameter or assigns it: a needless pin is allowed, a wrong
/// value is not. A call of a builtin does not write a plain or counted local (a buffer is no such local).
fn may_write(cx: &LCtx, e: &Expr, n: &str) -> bool {
    let w = |x: &Expr| may_write(cx, x, n);
    let any = |v: &[Expr]| v.iter().any(|a| may_write(cx, a, n));
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => false,
        ExprKind::Call { name, args, .. } | ExprKind::StaticCall { name, args, .. } => {
            let var_arg = cx.hir.fns.get(name.as_str()).is_some_and(|(_, f, _)| {
                f.params.iter().zip(args.iter()).any(|(p, a)| p.ty.name == "var" && crate::parser::field_path(a).is_some_and(|(v, _)| v == n))
            });
            var_arg || any(args)
        }
        ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } => any(args),
        ExprKind::VecLit(xs) => any(xs),
        ExprKind::Binary { lhs, rhs, .. } => w(lhs) || w(rhs),
        ExprKind::Index { base, index } => w(base) || w(index),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => w(x),
        ExprKind::Field { base, .. } => w(base),
        ExprKind::If { cond, then, els } => w(cond) || block_may_write(cx, then, n) || els.as_ref().is_some_and(|b| block_may_write(cx, b, n)),
        ExprKind::Block(b) | ExprKind::TryBlock(b) => block_may_write(cx, b, n),
        ExprKind::With { value, body, .. } => w(value) || block_may_write(cx, body, n),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, f)| w(f)),
        ExprKind::Arena { budget, block, .. } => budget.as_ref().is_some_and(|b| w(b)) || block_may_write(cx, block, n),
        ExprKind::Decode { arg, .. } => w(arg),
        ExprKind::Method { recv, args, .. } => crate::parser::field_path(recv).is_some_and(|(v, _)| v == n) || w(recv) || any(args),
        ExprKind::Match { scrut, arms } => w(scrut) || arms.iter().any(|a| w(&a.body)),
        ExprKind::Select { arms, .. } => arms.iter().any(|a| {
            let hdr = match &a.kind {
                SelectArmKind::Recv { chan, .. } | SelectArmKind::CtxDone { ctx: chan, .. } | SelectArmKind::After(chan) => w(chan),
                SelectArmKind::Send { chan, val } => w(chan) || w(val),
                SelectArmKind::Default => false,
            };
            hdr || w(&a.body)
        }),
        ExprKind::Is { scrut, .. } => w(scrut),
    }
}

fn block_may_write(cx: &LCtx, b: &AstBlock, n: &str) -> bool {
    let w = |x: &Expr| may_write(cx, x, n);
    b.stmts.iter().any(|s| match s {
        AstStmt::Let { value, .. } | AstStmt::Var { value, .. } | AstStmt::LetPair { value, .. } | AstStmt::LetFields { value, .. } => w(value),
        AstStmt::Expr(e) | AstStmt::Discard(e) | AstStmt::Return(e, _) => w(e),
        AstStmt::Assign { base, value, .. } => base == n || w(value),
        AstStmt::SetVar { name, value, .. } => name == n || w(value),
        AstStmt::IndexAssign { base, index, value, .. } => base == n || w(index) || w(value),
        AstStmt::While { cond, body, .. } => w(cond) || block_may_write(cx, body, n),
        AstStmt::Break(_) | AstStmt::Continue(_) => false,
    }) || b.tail.as_ref().is_some_and(|t| w(t))
}

/// Fast O(1)-per-node precheck: true when `e` could write ANY local variable (used to skip quadratic `pin_late` scans on pure literals).
fn expr_may_write_any(cx: &LCtx, e: &Expr) -> bool {
    let any = |v: &[Expr]| v.iter().any(|a| expr_may_write_any(cx, a));
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => false,
        ExprKind::Call { name, args, .. } | ExprKind::StaticCall { name, args, .. } => {
            let var_arg = cx.hir.fns.get(name.as_str()).is_some_and(|(_, f, _)| {
                f.params.iter().zip(args.iter()).any(|(p, a)| p.ty.name == "var" && crate::parser::field_path(a).is_some())
            });
            var_arg || any(args)
        }
        ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => any(args),
        ExprKind::Binary { lhs, rhs, .. } => expr_may_write_any(cx, lhs) || expr_may_write_any(cx, rhs),
        ExprKind::Index { base, index } => expr_may_write_any(cx, base) || expr_may_write_any(cx, index),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => expr_may_write_any(cx, x),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, f)| expr_may_write_any(cx, f)),
        _ => true,
    }
}

pub fn lower<'a>(prog: &'a Program, inferred: &BTreeMap<String, Vec<String>>) -> (MirProgram, LowerStats) {
    let t0 = std::time::Instant::now();
    let cx = LCtx {
        unsupported: std::cell::RefCell::new(Vec::new()),
        hir: Ctx::new(prog),
        decls: prog
            .structs
            .iter()
            .map(|s| {
                (
                    s.name.as_str(),
                    s.fields
                        .iter()
                        .map(|(n, t)| {
                            // Lane 342 (D7): a `Classified[Int]` or `Classified[Str]` field is decoded as its payload (the wrapper is erased).
                            let t = if t.name == "Classified" && t.args.len() == 1 { &t.args[0] } else { t };
                            (n.clone(), t.name.clone())
                        })
                        .collect(),
                )
            })
            .collect(),
        plans: crate::layout::plans(prog),
        lend: std::env::var("CAIMAN_MIR_LEND").map_or(true, |v| v != "off"),
    };
    let mut stats = LowerStats { setup_ns: t0.elapsed().as_nanos(), body_ns: 0, unsupported: Vec::new() };
    let t1 = std::time::Instant::now();
    let mut scratch = Scratch::default();
    let mut fns = Vec::with_capacity(prog.fns.len());
    // The calls the AST engine lowers to tail calls (DECISIONS 116.289): marked, so the depth rule skips them.
    let group = crate::tailcall::group(prog);
    for f in &prog.fns {
        let tail = crate::tailcall::lowered(f, &group);
        fns.push(FnLower::run(f, &cx, mir_hir::base_facts(f, &cx.hir, inferred), &mut scratch, tail));
    }
    stats.body_ns = t1.elapsed().as_nanos();
    stats.unsupported = cx.unsupported.into_inner();
    (MirProgram { fns }, stats)
}

/// Lane 895 (B-1881): the name of a lent temporary in a scope's `names`: a join or block value passed to a `borrow` parameter whose
/// result borrows that parameter is passed as a copy, and its drop is registered in the innermost scope (`FnLower::drop_lent`).
const LENT: &str = "#lent";

/// B-2224: a block-local `call_owned` local whose view from a `borrow[p]` call leaves its block, carried to the enclosing scope.
const KEPT: &str = "#kept";

/// Lane 895: one lent temporary. `seq` orders it among the others; `call` is the block of its `Call` terminator (`usize::MAX` until the
/// call is emitted) and `arg` the argument it is passed as. `pre_drops` records blocks that already contain a `Drop(local)` on an
/// early-exit path before `call`, so `unlend` preserves them (B-1693).
struct Lent {
    local: LocalId,
    seq: usize,
    call: BlockId,
    arg: usize,
    pre_drops: Vec<BlockId>,
}

struct Scope<'a> {
    names: Vec<(&'a str, LocalId)>,
    /// The arena local of an `arena` block's scope: every exit from the block emits `ArenaEnd` for it.
    arena: Option<LocalId>,
    /// The scope of a `with` block: every exit from the block closes its resource (R-OWN-12).
    with: Option<WithCtx>,
}

/// A `with` block (R-OWN-12): the local of its resource, the `convert` of its close error, and how many `try` blocks were
/// open at the `with` (its close error leaves to the innermost of those, as a `?` written there does).
#[derive(Clone)]
struct WithCtx {
    local: LocalId,
    conv: Option<String>,
    tries: usize,
}

/// Work vectors kept between functions, so a function costs no allocation for them.
#[derive(Default)]
struct Scratch<'a> {
    scopes: Vec<Scope<'a>>,
    loops: Vec<LoopCtx>,
    tries: Vec<TryCtx>,
    loop_vars: Vec<&'a str>,
    pool: Vec<Vec<(&'a str, LocalId)>>,
}

struct LoopCtx {
    head: BlockId,
    exit: BlockId,
    depth: usize,
}

struct TryCtx {
    exit: BlockId,
    result: LocalId,
    depth: usize,
}

/// B-1701: an owned temporary from an earlier operand of a call, aggregate or binary op, held until all
/// sibling operands are evaluated; any early exit (`?`, `return`, `break`, `continue`, `with` close error)
/// that leaves its scope or `try` block drops it before leaving.
#[derive(Clone, Copy)]
struct PendingTemp {
    local: LocalId,
    tries: usize,
    scope: usize,
}

/// B-1800: a lent view (`borrow`) local created from a `call_owned` root, directly or through copies, blocks or fields.
struct CallView<'a> {
    local: LocalId,
    name: &'a str,
    root: LocalId,
    scope: usize,
    from_borrow_call: bool,
}

/// B-1800: a sibling expression or block evaluated after the expression currently being lowered, with its enclosing scope depth.
enum Later<'a> {
    Expr(&'a Expr, usize),
    ExprSlice(&'a [Expr], usize),
    FieldSlice(&'a [(String, Expr)], usize),
    Block(&'a AstBlock, usize),
    NamedBlock(&'a str, &'a AstBlock, usize),
    MatchArms(&'a [crate::parser::Arm], usize),
    WhileLoop(usize),
}

impl<'a> Later<'a> {
    fn mentions_after(&self, root_scope: usize, name: &str) -> bool {
        match *self {
            Later::Expr(e, sc) => sc >= root_scope && expr_mentions(e, name),
            Later::ExprSlice(es, sc) => sc >= root_scope && es.iter().any(|e| expr_mentions(e, name)),
            Later::FieldSlice(fs, sc) => sc >= root_scope && fs.iter().any(|(_, e)| expr_mentions(e, name)),
            Later::Block(b, sc) => sc >= root_scope && block_mentions_from(b, 0, name),
            Later::NamedBlock(bound, b, sc) => sc >= root_scope && bound != name && block_mentions_from(b, 0, name),
            Later::MatchArms(arms, sc) => {
                sc >= root_scope
                    && arms.iter().any(|a| {
                        let mut b = Vec::new();
                        pat_names(&a.pat, &mut b);
                        !b.contains(&name) && expr_mentions(&a.body, name)
                    })
            }
            Later::WhileLoop(depth) => depth > root_scope,
        }
    }
}

struct FnLower<'a, 'c> {
    cx: &'c LCtx<'a>,
    facts: mir_hir::FnFacts,
    locals: Vec<Local>,
    blocks: Vec<Block>,
    cur: BlockId,
    scopes: Vec<Scope<'a>>,
    loops: Vec<LoopCtx>,
    tries: Vec<TryCtx>,
    /// The type of the value the last lowered expression produced (set at the end of each `expr`).
    pool: Vec<Vec<(&'a str, LocalId)>>,
    ty: Option<Ty>,
    /// B-2224: underlying joined type when an `if` or `match` mixed `borrow T` and `T` of a non-Counted type.
    mixed_ty: Option<Ty>,
    /// Variables a `while` condition bounds, for the range facts.
    loop_vars: Vec<&'a str>,
    line: u32,
    /// AST operations seen since the last instruction was emitted; the next instruction absorbs them (`Stmt::ticks`).
    pending: u16,
    /// The keys (`tailcall::key`) of the calls of this function that the AST engine lowers to tail calls.
    tail: HashSet<usize>,
    /// Lane 490 (D1): the locals a `let` bound to a field of a call result (every tail of the value, `call_field_tails`). Each keeps its
    /// owned class and its one drop at scope end; the checker types the name a borrow, so a later read of it never moves it.
    call_owned: HashSet<LocalId>,
    /// B-2224: locals bound to a `PlaceField` borrow (`lends == true`) or a copy of one.
    place_borrows: HashSet<LocalId>,
    /// B-1800: active `borrow` locals that are views of `call_owned` roots, pruned when their scope exits.
    call_views: Vec<CallView<'a>>,
    /// Lane 490 (D1): set, to the first local the `let` may create, while the value of a `let` whose every tail is the bare name of a
    /// `call_owned` local read again later (`read_later`) is lowered: a read of such a local bound before the `let` is a `copy` typed
    /// `borrow T` (`lent_copy`), so the new binding is a `borrow` local with no drop.
    copy_call_owned: Option<LocalId>,
    /// Lane 490 (D1, validator 490s): the blocks being lowered, innermost last, with the index of the statement being lowered (the
    /// statement count while the tail is) and the index of the block's scope; `read_later` looks at what follows.
    rest: Vec<(&'a AstBlock, usize, usize)>,
    /// B-1800: later sibling expressions/blocks in the statement or tail currently being lowered.
    later: Vec<Later<'a>>,
    /// Lane 895 (B-1881): the lent temporaries of this function, in the order they were lent.
    lent: Vec<Lent>,
    /// B-2224: `(local, seq)` of `KEPT` `call_owned` locals carried out of a block to an enclosing scope.
    kept: Vec<(LocalId, usize)>,
    /// Lane 895: how many temporaries have been lent so far (the next `Lent::seq`).
    lent_seq: usize,
    /// B-1701: owned temporaries held across evaluation of later sibling operands.
    pending_temps: Vec<PendingTemp>,
    /// Function name and deterministic bail-out flag for the MIR complexity guard.
    fn_name: &'a str,
    aborted: bool,
    /// Active `select` arm specifications for this function (`MirFn::selects`).
    selects: Vec<MirSelectSpec>,
}

impl<'a, 'c> FnLower<'a, 'c> {
    fn run(f: &'a FnDef, cx: &'c LCtx<'a>, facts: mir_hir::FnFacts, scratch: &mut Scratch<'a>, tail: HashSet<usize>) -> MirFn {
        let mut l = FnLower {
            cx,
            facts,
            locals: Vec::new(),
            blocks: Vec::new(),
            cur: 0,
            scopes: std::mem::take(&mut scratch.scopes),
            loops: std::mem::take(&mut scratch.loops),
            tries: std::mem::take(&mut scratch.tries),
            pool: std::mem::take(&mut scratch.pool),
            ty: None,
            mixed_ty: None,
            loop_vars: std::mem::take(&mut scratch.loop_vars),
            line: f.line as u32,
            pending: 0,
            tail,
            call_owned: HashSet::new(),
            place_borrows: HashSet::new(),
            call_views: Vec::new(),
            copy_call_owned: None,
            rest: Vec::new(),
            later: Vec::new(),
            lent: Vec::new(),
            kept: Vec::new(),
            lent_seq: 0,
            pending_temps: Vec::new(),
            fn_name: f.name.as_str(),
            aborted: false,
            selects: Vec::new(),
        };
        l.push_scope();
        l.locals.reserve(f.params.len() + 8);
        l.blocks.reserve(4);
        l.cur = l.new_block();
        for p in &f.params {
            let t = Some(cx.hir.share(&p.ty));
            let id = l.bind_user(&p.name, t);
            if p.ty.name == "var" {
                // A `var` parameter goes back to the caller on return (R-VAR-3): it is never dropped here.
                l.locals[id].class = Class::Borrow;
            }
        }
        let v = l.block(&f.body);
        l.finish_return(v, true);
        while l.scopes.len() > 0 {
            l.pop_scope();
        }
        l.loops.clear();
        l.tries.clear();
        l.loop_vars.clear();
        scratch.scopes = l.scopes;
        scratch.loops = l.loops;
        scratch.tries = l.tries;
        scratch.loop_vars = l.loop_vars;
        scratch.pool = l.pool;
        MirFn {
            name: f.name.clone(),
            nparams: f.params.len(),
            borrowed: if f.params.iter().any(|p| p.ty.name == "borrow") { f.params.iter().map(|p| p.ty.name == "borrow").collect() } else { Vec::new() },
            locals: l.locals,
            blocks: l.blocks,
            facts: l.facts,
            selects: l.selects,
        }
    }

    // ---- blocks and locals ----

    fn new_block(&mut self) -> BlockId {
        self.blocks.push(Block { stmts: Vec::new(), term: Terminator::Unreachable, line: self.line, ticks: 0 });
        self.blocks.len() - 1
    }

    fn push_scope(&mut self) {
        let names = self.pool.pop().unwrap_or_default();
        self.scopes.push(Scope { names, arena: None, with: None });
    }

    fn pop_scope(&mut self) {
        if let Some(mut sc) = self.scopes.pop() {
            sc.names.clear();
            self.pool.push(sc.names);
        }
        let depth = self.scopes.len();
        self.call_views.retain(|cv| cv.scope < depth);
    }

    fn tick(&mut self, n: u16) {
        self.pending += n;
    }

    fn push(&mut self, kind: StmtKind) {
        let line = self.line;
        let ticks = std::mem::take(&mut self.pending);
        self.blocks[self.cur].stmts.push(Stmt { kind, line, ticks });
    }

    /// Ends the current block with `t` and starts a fresh (unreachable until something jumps to it) one.
    fn end(&mut self, t: Terminator) {
        self.blocks[self.cur].term = t;
        self.blocks[self.cur].ticks = std::mem::take(&mut self.pending);
        self.cur = self.new_block();
    }

    /// Ends the current block with `t` and continues in `next`.
    fn end_to(&mut self, t: Terminator, next: BlockId) {
        self.blocks[self.cur].term = t;
        self.blocks[self.cur].ticks = std::mem::take(&mut self.pending);
        self.cur = next;
    }

    fn temp(&mut self) -> LocalId {
        self.locals.push(Local { name: String::new(), ty: None, class: Class::Unknown, user: false });
        self.locals.len() - 1
    }

    fn assign(&mut self, rv: Rvalue) -> LocalId {
        let t = self.temp();
        self.push(StmtKind::Assign(t, rv));
        t
    }

    /// Binds a source name to a fresh local of type `ty`.
    fn bind_user(&mut self, name: &'a str, ty: Option<Ty>) -> LocalId {
        let class = class_of(&ty, &self.cx.hir);
        self.locals.push(Local { name: name.to_string(), ty, class, user: true });
        let id = self.locals.len() - 1;
        self.scopes.last_mut().expect("a scope").names.push((name, id));
        id
    }

    /// Turns the most recent temp into the user local `name` when the last statement built it (no copy), else binds a
    /// new local initialised from `o`.
    fn bind_value(&mut self, name: &'a str, o: Operand, ty: Option<Ty>) -> LocalId {
        let last = self.locals.len().wrapping_sub(1);
        let retarget = matches!(self.blocks[self.cur].stmts.last(),
            Some(Stmt { kind: StmtKind::Assign(t, _), .. }) if *t == last && !self.locals[last].user)
            && matches!(&o, Operand::Move(m) | Operand::Copy(m) if *m == last);
        if retarget {
            let class = class_of(&ty, &self.cx.hir);
            self.locals[last] = Local { name: name.to_string(), ty, class, user: true };
            // The temp was built by the last statement and nothing else reads it: the operand that named it is dropped
            // with the rename.
            self.scopes.last_mut().expect("a scope").names.push((name, last));
            return last;
        }
        let id = self.bind_user(name, ty);
        self.push(StmtKind::Assign(id, Rvalue::Use(o)));
        id
    }

    /// Lane 490 (D1), lane 502 (D1): every tail of `e` (through blocks, `if` and `match` arms, and lane 502's `arena` and `with` blocks but not for `Name`, as
    /// cgen.rs `hand_call_field`, `forget_diverging_leaf`, `all_read` and `read_tails` classify them for lanes 471 and 486) is of the class
    /// `want` (`Tails`). A diverging tail (`exit(..)`, `Err(..)?`, a block with no tail value, so an `arena` or `with` whose body diverges) is
    /// neutral; at least one tail must match. A name bound on the way to the tail (a `let` of the block, a binder of the `match` arm, the
    /// name of an `arena` or `with`) is not the outer local, so that tail does not match as one (Opus validator 490o BLOCKING 1); a
    /// block-local `let` of a call-result field (or a bare-name copy of one) is itself such a binding, and a tail that names it hands its
    /// ownership on (lane 502 D1 d).
    fn call_field_tails(&self, e: &Expr, want: Tails) -> bool {
        type Bound<'e> = Vec<(&'e str, Bind)>;
        fn all<'e>(l: &FnLower, e: &'e Expr, want: Tails, bound: &mut Bound<'e>) -> bool {
            let (mut leaves, mut hits) = (0, 0);
            walk(l, e, want, bound, &mut leaves, &mut hits);
            leaves > 0 && hits == leaves
        }
        fn walk<'e>(l: &FnLower, e: &'e Expr, want: Tails, bound: &mut Bound<'e>, leaves: &mut usize, hits: &mut usize) {
            let user_call = |e: &Expr| matches!(&e.kind, ExprKind::Call { name, .. } if l.cx.is_user(name));
            // The latest binding of `n` on the way to the tail: `Bind::Call` for a block-local call result, `Bind::Owner` for a block-local
            // call-result field binding, `Bind::OuterCopy` for a copy of an outer `call_owned` local, `Bind::Alias` for a block-local copy
            // of a place or of a `borrow` call result (lane 885).
            let inner = |n: &str, bound: &Bound<'e>| bound.iter().rev().find(|(b, _)| *b == n).map(|&(_, o)| o);
            let mark = bound.len();
            // The names a block's statements bind are in scope at its tail.
            let tail_of = |b: &'e AstBlock, bound: &mut Bound<'e>, leaves: &mut usize, hits: &mut usize| {
                for (si, s) in b.stmts.iter().enumerate() {
                    match s {
                        AstStmt::Let { name, value, .. } => {
                            let is_outer_call_owned = matches!(&value.kind, ExprKind::Var(n) if inner(n, bound).is_none() && l.lookup(n).is_some_and(|x| l.call_owned.contains(&x)));
                            let is_inner_lent = matches!(&value.kind, ExprKind::Var(n) if inner(n, bound) == Some(Bind::Owner) && block_mentions_from(b, si + 1, n));
                            let owner = !is_outer_call_owned
                                && !is_inner_lent
                                && (all(l, value, Tails::CallField, bound)
                                    || (!all(l, value, Tails::PlaceField, bound) && all(l, value, Tails::MixedField, bound))
                                    || matches!(&value.kind, ExprKind::Var(n) if inner(n, bound) == Some(Bind::Owner)));
                            let outer_copy = !owner
                                && !is_inner_lent
                                && matches!(&value.kind, ExprKind::Var(n) if match inner(n, bound) {
                                    Some(Bind::OuterCopy) => true,
                                    None => l.lookup(n).is_some_and(|x| l.call_owned.contains(&x)),
                                    _ => false,
                                });
                            let borrow_call_alias = match &value.kind {
                                ExprKind::Call { name, args, .. } => {
                                    let idx = l.cx.hir.fns.get(name.as_str()).and_then(|(_, f, _)| {
                                        let r = f.ret.as_ref().filter(|t| t.name == "borrow")?;
                                        match r.source.as_deref() {
                                            Some(src) => f.params.iter().position(|p| p.name == src),
                                            None => f.params.iter().position(|p| p.ty.name == "borrow"),
                                        }
                                    });
                                    idx.and_then(|i| args.get(i)).is_some_and(|a| {
                                        matches!(&a.kind, ExprKind::Var(n) if inner(n, bound).map_or_else(|| l.lookup(n).is_some(), |b| matches!(b, Bind::Alias | Bind::PlaceBorrow)))
                                    })
                                }
                                _ => false,
                            };
                            let call = !owner
                                && !outer_copy
                                && !is_inner_lent
                                && !borrow_call_alias
                                && (all(l, value, Tails::Call, bound)
                                    || matches!(&value.kind, ExprKind::Var(n) if inner(n, bound) == Some(Bind::Call)));
                            // Lane 885 (B-1859): a copy of a place (`let w = x;`) or of an alias, or a call returning `borrow` of a place, lends the place.
                            // Lane 888 (B-1880): so does a `let` whose every tail is a field of a place; its name reads a place, so `v.buf` in the tail is
                            // a field of a place (the alias case of `Tails::PlaceField`).
                            let place_borrow = !owner && !outer_copy && !call && !is_inner_lent && all(l, value, Tails::PlaceField, bound);
                            let alias = !owner
                                && !call
                                && !place_borrow
                                && (is_inner_lent
                                    || borrow_call_alias
                                    || matches!(&value.kind, ExprKind::Var(n) if inner(n, bound).map_or_else(|| l.lookup(n).is_some(), |b| matches!(b, Bind::Alias | Bind::OuterCopy))));
                            let kind = if owner {
                                Bind::Owner
                            } else if outer_copy {
                                Bind::OuterCopy
                            } else if call {
                                Bind::Call
                            } else if place_borrow {
                                Bind::PlaceBorrow
                            } else if alias {
                                Bind::Alias
                            } else {
                                Bind::Plain
                            };
                            bound.push((name, kind));
                        }
                        AstStmt::Var { name, .. } => bound.push((name, Bind::Plain)),
                        AstStmt::LetPair { tx, rx, .. } => bound.extend([(tx.as_str(), Bind::Plain), (rx.as_str(), Bind::Plain)]),
                        AstStmt::LetFields { fields, .. } => bound.extend(fields.iter().map(|f| (f.as_str(), Bind::Plain))),
                        _ => {}
                    }
                }
                if let Some(t) = &b.tail {
                    walk(l, t, want, bound, leaves, hits);
                }
                bound.truncate(mark);
            };
            match &e.kind {
                ExprKind::Block(b) => tail_of(b, bound, leaves, hits),
                ExprKind::If { then, els, .. } => {
                    for b in std::iter::once(then).chain(els.iter()) {
                        tail_of(b, bound, leaves, hits);
                    }
                    *leaves += usize::from(els.is_none());
                }
                ExprKind::Match { arms, .. } => {
                    for a in arms {
                        let mut binds = Vec::new();
                        pat_names(&a.pat, &mut binds);
                        bound.extend(binds.into_iter().map(|b| (b, Bind::Plain)));
                        walk(l, &a.body, want, bound, leaves, hits);
                        bound.truncate(mark);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        if let Some(b) = a.kind.bind() {
                            if b != "_" {
                                bound.push((b, Bind::Plain));
                            }
                        }
                        walk(l, &a.body, want, bound, leaves, hits);
                        bound.truncate(mark);
                    }
                }
                // Lane 502 (D1 a, c): an `arena` or `with` block is read through to its block's tail (cgen.rs `all_read`, lane 486); its own
                // name is bound inside it. A copy through one (`Name`) is not lent: the wrapper's temporary would hide the view from the
                // verifier, so a lent copy that leaves its owner's block would verify (Sonnet validator 502s, probe d5); it keeps its move.
                ExprKind::Arena { .. } | ExprKind::With { .. } if matches!(want, Tails::Name) => *leaves += 1,
                ExprKind::Arena { name, block, .. } | ExprKind::With { name, body: block, .. } => {
                    bound.push((name, Bind::Plain));
                    tail_of(block, bound, leaves, hits);
                }
                ExprKind::Call { name, .. } if name == "exit" && !l.cx.is_user(name) => {}
                ExprKind::Try(inner, _) if matches!(&inner.kind, ExprKind::Call { name, .. } if name == "Err") => {}
                _ => {
                    *leaves += 1;
                    let mut root = e;
                    while let ExprKind::Field { base, .. } = &root.kind {
                        root = base;
                    }
                    let field = !std::ptr::eq(root, e);
                    let try_owned = |r: &'e Expr, bound: &mut Bound<'e>| {
                        let ExprKind::Try(inner_e, _) = &r.kind else { return false };
                        user_call(inner_e)
                            || matches!(&inner_e.kind, ExprKind::Var(n) if inner(n, bound).map_or_else(|| l.lookup(n).is_some_and(|x| l.class(x) != Class::Borrow), |b| !matches!(b, Bind::Alias | Bind::OuterCopy)))
                            || (matches!(inner_e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. })
                                && all(l, inner_e, Tails::Call, bound))
                    };
                    // Lane 502 (D1 b): a field whose base is a block, `if`, `match`, `arena` or `with` is a field of a call result when every
                    // tail of the base is one (`{ mkn(1) }.buf`; cgen.rs `counted_call_temp`, lane 486).
                    let wrapper = |r: &'e Expr, bound: &mut Bound<'e>| {
                        matches!(r.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. })
                            && all(l, r, Tails::Call, bound)
                    };
                    let inner_call_base = matches!(&root.kind, ExprKind::Var(n) if inner(n, bound) == Some(Bind::Owner));
                    let call_field = |bound: &mut Bound<'e>| field && (user_call(root) || try_owned(root, bound) || wrapper(root, bound) || inner_call_base);
                    let call_field_hit = |bound: &mut Bound<'e>| call_field(bound) || matches!(&e.kind, ExprKind::Var(n) if matches!(inner(n, bound), Some(Bind::Owner | Bind::OuterCopy)));
                    let outer_call_owned_var = matches!(&e.kind, ExprKind::Var(n) if inner(n, bound).is_none() && l.lookup(n).is_some_and(|x| l.call_owned.contains(&x)));
                    let place_field = |bound: &mut Bound<'e>| field && matches!(&root.kind, ExprKind::Var(n) if inner(n, bound).map_or_else(|| l.lookup(n).is_some(), |b| matches!(b, Bind::Alias | Bind::PlaceBorrow)));
                    let outer_place_borrow_var = matches!(&e.kind, ExprKind::Var(n) if inner(n, bound).is_none() && l.lookup(n).is_some_and(|x| l.place_borrows.contains(&x)));
                    let place_field_hit = |bound: &mut Bound<'e>| place_field(bound) || outer_place_borrow_var || matches!(&e.kind, ExprKind::Var(n) if inner(n, bound) == Some(Bind::PlaceBorrow));
                    let hit = match want {
                        Tails::Name => outer_call_owned_var,
                        // Lane 502 (D1 d): a tail naming a block-local call-result field binding hands its ownership on.
                        // B-1800: an outer `call_owned` name moved alongside a `CallField` (when not read later) yields an owner too.
                        Tails::CallField => call_field_hit(bound) || outer_call_owned_var,
                        // Not `Bind::OuterCopy` (fix round 2, Opus validator 502o probes a2, n4): `{ let m = n0; m }` may be a lent copy of `n0`, so
                        // a field of it reads the owner's buffer and is not a field of a call result.
                        // B-1800: an inner `Bind::Call` (`{ let f = mkn(1); f }.buf`) or fresh `Bind::Owner` (`{ let f = mkrn(1).r; f }.buf`) IS a call result.
                        Tails::Call => user_call(e) || try_owned(e, bound) || call_field(bound) || matches!(&e.kind, ExprKind::Var(n) if matches!(inner(n, bound), Some(Bind::Call | Bind::Owner))),
                        Tails::PlaceField => place_field_hit(bound),
                        Tails::MixedField => call_field_hit(bound) || outer_call_owned_var || place_field_hit(bound),
                    };
                    *hits += usize::from(hit);
                }
            }
            bound.truncate(mark);
        }
        all(self, e, want, &mut Vec::new())
    }

    /// Lane 490 (D1): `l` is read as a lent copy: a `call_owned` local bound before the `let` being lowered copies it.
    fn lent_copy(&self, l: LocalId) -> bool {
        matches!(self.copy_call_owned, Some(floor) if l < floor && self.call_owned.contains(&l))
    }

    /// B-1800: collects the `call_owned` roots that `e` may yield a `borrow` view of (either directly from `call_owned` or via `call_views`).
    fn view_roots_of(&self, e: &Expr, out: &mut Vec<LocalId>) {
        type Bound<'e> = Vec<(&'e str, Vec<LocalId>)>;
        fn walk<'e>(l: &FnLower, e: &'e Expr, bound: &mut Bound<'e>, out: &mut Vec<LocalId>) {
            let inner = |n: &str, bound: &Bound<'e>| bound.iter().rev().find(|(b, _)| *b == n).map(|(_, rs)| rs.clone());
            let mark = bound.len();
            let walk_block = |b: &'e AstBlock, bound: &mut Bound<'e>, out: &mut Vec<LocalId>| {
                for s in &b.stmts {
                    match s {
                        AstStmt::Let { name, value, .. } => {
                            let mut rs = Vec::new();
                            walk(l, value, bound, &mut rs);
                            bound.push((name, rs));
                        }
                        AstStmt::Var { name, .. } => bound.push((name, Vec::new())),
                        AstStmt::LetPair { tx, rx, .. } => bound.extend([(tx.as_str(), Vec::new()), (rx.as_str(), Vec::new())]),
                        AstStmt::LetFields { fields, .. } => bound.extend(fields.iter().map(|f| (f.as_str(), Vec::new()))),
                        _ => {}
                    }
                }
                if let Some(t) = &b.tail {
                    walk(l, t, bound, out);
                }
                bound.truncate(mark);
            };
            match &e.kind {
                ExprKind::Var(n) => {
                    if let Some(rs) = inner(n, bound) {
                        for r in rs {
                            if !out.contains(&r) {
                                out.push(r);
                            }
                        }
                    } else if let Some(x) = l.lookup(n) {
                        if l.call_owned.contains(&x) {
                            if !out.contains(&x) {
                                out.push(x);
                            }
                        } else {
                            for cv in &l.call_views {
                                if cv.local == x && !out.contains(&cv.root) {
                                    out.push(cv.root);
                                }
                            }
                        }
                    }
                }
                ExprKind::Block(b) => walk_block(b, bound, out),
                ExprKind::If { then, els, .. } => {
                    walk_block(then, bound, out);
                    if let Some(b) = els {
                        walk_block(b, bound, out);
                    }
                }
                ExprKind::Match { arms, .. } => {
                    for a in arms {
                        let mut binds = Vec::new();
                        pat_names(&a.pat, &mut binds);
                        bound.extend(binds.into_iter().map(|b| (b, Vec::new())));
                        walk(l, &a.body, bound, out);
                        bound.truncate(mark);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        if let Some(b) = a.kind.bind() {
                            if b != "_" {
                                bound.push((b, Vec::new()));
                            }
                        }
                        walk(l, &a.body, bound, out);
                        bound.truncate(mark);
                    }
                }
                ExprKind::Arena { name, block, .. } | ExprKind::With { name, body: block, .. } => {
                    bound.push((name, Vec::new()));
                    walk_block(block, bound, out);
                }
                ExprKind::Field { base, .. } => walk(l, base, bound, out),
                ExprKind::Call { name, args, .. } => {
                    if let Some((_, f, _)) = l.cx.hir.fns.get(name.as_str()) {
                        if let Some(src) = f.ret.as_ref().filter(|r| r.name == "borrow").and_then(|r| r.source.as_deref()) {
                            if let Some(idx) = f.params.iter().position(|p| p.name == src) {
                                if let Some(arg) = args.get(idx) {
                                    walk(l, arg, bound, out);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            bound.truncate(mark);
        }
        walk(self, e, &mut Vec::new(), out);
    }

    /// B-2224: collects `call_owned` roots whose view reaches `e` through a `borrow[p]`-returning user call (directly or via `CallView::from_borrow_call`).
    fn borrow_call_view_roots_of(&self, e: &Expr, out: &mut Vec<LocalId>) {
        type Bound<'e> = Vec<(&'e str, Vec<LocalId>)>;
        fn push_unique(out: &mut Vec<LocalId>, r: LocalId) {
            if !out.contains(&r) {
                out.push(r);
            }
        }
        fn walk<'e>(l: &FnLower, e: &'e Expr, in_borrow_call: bool, bound: &mut Bound<'e>, out: &mut Vec<LocalId>) {
            let inner = |n: &str, bound: &Bound<'e>| bound.iter().rev().find(|(b, _)| *b == n).map(|(_, rs)| rs.clone());
            let mark = bound.len();
            let walk_block = |b: &'e AstBlock, in_borrow_call: bool, bound: &mut Bound<'e>, out: &mut Vec<LocalId>| {
                for s in &b.stmts {
                    match s {
                        AstStmt::Let { name, value, .. } => {
                            let mut rs = Vec::new();
                            walk(l, value, in_borrow_call, bound, &mut rs);
                            bound.push((name, rs));
                        }
                        AstStmt::Var { name, .. } => bound.push((name, Vec::new())),
                        AstStmt::LetPair { tx, rx, .. } => bound.extend([(tx.as_str(), Vec::new()), (rx.as_str(), Vec::new())]),
                        AstStmt::LetFields { fields, .. } => bound.extend(fields.iter().map(|f| (f.as_str(), Vec::new()))),
                        _ => {}
                    }
                }
                if let Some(t) = &b.tail {
                    walk(l, t, in_borrow_call, bound, out);
                }
                bound.truncate(mark);
            };
            match &e.kind {
                ExprKind::Var(n) => {
                    if let Some(rs) = inner(n, bound) {
                        for r in rs {
                            push_unique(out, r);
                        }
                    } else if let Some(x) = l.lookup(n) {
                        if in_borrow_call && l.call_owned.contains(&x) {
                            push_unique(out, x);
                        } else {
                            for cv in &l.call_views {
                                if cv.local == x && (in_borrow_call || cv.from_borrow_call) {
                                    push_unique(out, cv.root);
                                }
                            }
                        }
                    }
                }
                ExprKind::Block(b) => walk_block(b, in_borrow_call, bound, out),
                ExprKind::If { then, els, .. } => {
                    walk_block(then, in_borrow_call, bound, out);
                    if let Some(b) = els {
                        walk_block(b, in_borrow_call, bound, out);
                    }
                }
                ExprKind::Match { arms, .. } => {
                    for a in arms {
                        let mut binds = Vec::new();
                        pat_names(&a.pat, &mut binds);
                        bound.extend(binds.into_iter().map(|b| (b, Vec::new())));
                        walk(l, &a.body, in_borrow_call, bound, out);
                        bound.truncate(mark);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        if let Some(b) = a.kind.bind() {
                            if b != "_" {
                                bound.push((b, Vec::new()));
                            }
                        }
                        walk(l, &a.body, in_borrow_call, bound, out);
                        bound.truncate(mark);
                    }
                }
                ExprKind::Arena { name, block, .. } | ExprKind::With { name, body: block, .. } => {
                    bound.push((name, Vec::new()));
                    walk_block(block, in_borrow_call, bound, out);
                }
                ExprKind::Field { base, .. } => walk(l, base, in_borrow_call, bound, out),
                ExprKind::Call { name, args, .. } => {
                    if let Some((_, f, _)) = l.cx.hir.fns.get(name.as_str()) {
                        if let Some(src) = f.ret.as_ref().filter(|r| r.name == "borrow").and_then(|r| r.source.as_deref()) {
                            if let Some(idx) = f.params.iter().position(|p| p.name == src) {
                                if let Some(arg) = args.get(idx) {
                                    walk(l, arg, true, bound, out);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            bound.truncate(mark);
        }
        walk(self, e, false, &mut Vec::new(), out);
    }

    fn is_name_read_later(&self, n: &str, s: usize) -> bool {
        self.loops.iter().any(|lp| lp.depth > s)
            || self.rest.iter().filter(|r| r.2 >= s).any(|&(b, i, _)| i < b.stmts.len() && block_mentions_from(b, i + 1, n))
            || self.later.iter().any(|lt| lt.mentions_after(s, n))
    }

    /// Lane 490 (D1, validator 490s): some `call_owned` name among the tails of `e`, or an active lent view of it, may be read after the `let` being lowered:
    /// it is named after the statement in its own block, in a later sibling operand/argument, in an enclosing block up to the block that binds it, or in a loop.
    fn read_later(&self, e: &Expr) -> bool {
        fn roots<'e>(e: &'e Expr, out: &mut Vec<&'e str>) {
            match &e.kind {
                ExprKind::Block(b) => b.tail.iter().for_each(|t| roots(t, out)),
                ExprKind::If { then, els, .. } => std::iter::once(then).chain(els.iter()).for_each(|b| b.tail.iter().for_each(|t| roots(t, out))),
                ExprKind::Match { arms, .. } => arms.iter().for_each(|a| roots(&a.body, out)),
                ExprKind::Select { arms, .. } => arms.iter().for_each(|a| roots(&a.body, out)),
                ExprKind::Var(n) => out.push(n),
                _ => {}
            }
        }
        let mut names = Vec::new();
        roots(e, &mut names);
        names.iter().any(|n| {
            let Some(l) = self.lookup(n).filter(|l| self.call_owned.contains(l)) else { return false };
            let s = self.scopes.iter().rposition(|sc| sc.names.iter().any(|&(_, x)| x == l)).unwrap_or(0);
            self.is_name_read_later(n, s)
                || self.call_views.iter().any(|cv| {
                    cv.root == l && self.lookup(cv.name) == Some(cv.local) && self.is_name_read_later(cv.name, cv.scope)
                })
        })
    }

    fn lookup(&self, name: &str) -> Option<LocalId> {
        self.scopes.iter().rev().find_map(|s| s.names.iter().rev().find(|(n, _)| *n == name).map(|(_, l)| *l))
    }

    fn class(&self, l: LocalId) -> Class {
        self.locals[l].class
    }

    fn droppable(&self, l: LocalId) -> bool {
        !matches!(self.class(l), Class::Plain | Class::Borrow)
    }

    // ---- scopes and exits ----

    // ---- lent temporaries (lane 895, B-1881) ----

    /// Whether a value may be a view of a local: its class is not Plain and it is not known to be a fresh non-view value.
    fn may_view(&self, o: &Operand) -> bool {
        self.may_view_depth(o, 0)
    }

    fn may_view_depth(&self, o: &Operand, depth: usize) -> bool {
        fn ty_has_borrow(t: &crate::parser::Type) -> bool {
            t.name == "borrow" || t.args.iter().any(ty_has_borrow)
        }
        let l = match o {
            Operand::Copy(l) | Operand::Move(l) => *l,
            Operand::Const(_) => return false,
        };
        if self.class(l) == Class::Plain {
            return false;
        }
        if depth > 8
            || matches!(self.class(l), Class::Borrow | Class::Unknown)
            || self.call_owned.contains(&l)
            || self.place_borrows.contains(&l)
            || self.lent_copy(l)
            || self.locals[l].ty.as_ref().map_or(true, |t| ty_has_borrow(t))
        {
            return true;
        }
        let mut defs = 0;
        for b in &self.blocks {
            for s in &b.stmts {
                match &s.kind {
                    StmtKind::Assign(d, rv) if *d == l => {
                        defs += 1;
                        let may = match rv {
                            Rvalue::Use(op) => self.may_view_depth(op, depth + 1),
                            Rvalue::Builtin { name, args, .. } => name == "slice" || args.iter().any(|a| self.may_view_depth(a, depth + 1)),
                            Rvalue::Record { fields, .. } => fields.iter().any(|(_, a)| self.may_view_depth(a, depth + 1)),
                            Rvalue::Variant { args, .. } => args.iter().any(|a| self.may_view_depth(a, depth + 1)),
                            _ => true,
                        };
                        if may {
                            return true;
                        }
                    }
                    StmtKind::Mutate { dest, .. } if *dest == l => return true,
                    _ => {}
                }
            }
            match &b.term {
                Terminator::Call { dest, .. } if *dest == l => defs += 1,
                Terminator::Suspend { dest, .. } if *dest == l => return true,
                _ => {}
            }
        }
        defs == 0
    }

    /// Whether the temporary `t` owns its value alone: every definition is a move of an owner (a user local, or an owner-fed temporary of
    /// the same class), a constant, a record or a variant, or a call's result. A field write or a suspension makes it not owner-fed.
    fn owner_fed(&self, t: LocalId, depth: usize) -> bool {
        if depth > 8 || self.locals[t].user || self.class(t) != Class::Unique {
            return false;
        }
        if depth == 0 {
            let refused = self.locals[t].ty.as_ref().map_or(true, |ty| ty.region.is_some() || matches!(strip(ty).name.as_str(), "Handle" | "Receiver"));
            if refused {
                return false;
            }
        }
        let mut defs = 0;
        for b in &self.blocks {
            for s in &b.stmts {
                match &s.kind {
                    StmtKind::Assign(d, rv) if *d == t => {
                        defs += 1;
                        let ok = match rv {
                            Rvalue::Use(Operand::Move(m)) => self.class(*m) == Class::Unique && (self.locals[*m].user || self.owner_fed(*m, depth + 1)),
                            Rvalue::Use(Operand::Const(_)) | Rvalue::Record { .. } | Rvalue::Variant { .. } => true,
                            _ => false,
                        };
                        if !ok {
                            return false;
                        }
                    }
                    StmtKind::Mutate { dest, .. } if *dest == t => return false,
                    _ => {}
                }
            }
            match &b.term {
                Terminator::Call { dest, .. } if *dest == t => defs += 1,
                Terminator::Suspend { dest, .. } if *dest == t => return false,
                _ => {}
            }
        }
        defs > 0
    }

    /// Registers the temporary `t`, the argument `arg` of a call, as lent in the innermost scope; the call passes a copy of it.
    fn lend(&mut self, t: LocalId, arg: usize) {
        self.scopes.last_mut().expect("a scope").names.push((LENT, t));
        self.lent.push(Lent { local: t, seq: self.lent_seq, call: usize::MAX, arg, pre_drops: Vec::new() });
        self.lent_seq += 1;
    }

    /// Reverts the lending of `t`: its call passes the moved value again, and its post-call drops are removed. Early-exit drops
    /// emitted before `call` (`pre_drops`, or all drops if `call` has not been emitted yet) are kept because those paths never reach `call`.
    fn unlend(&mut self, t: LocalId) {
        let Some(at) = self.lent.iter().position(|r| r.local == t) else {
            return;
        };
        let rec = self.lent.remove(at);
        if rec.call != usize::MAX {
            if let Terminator::Call { args, .. } = &mut self.blocks[rec.call].term {
                args[rec.arg] = Operand::Move(t);
            }
            for (bi, b) in self.blocks.iter_mut().enumerate() {
                if !rec.pre_drops.contains(&bi) {
                    b.stmts.retain(|s| s.kind != StmtKind::Drop(t));
                }
            }
        }
        for sc in &mut self.scopes {
            sc.names.retain(|&(n, l)| !(n == LENT && l == t));
        }
    }

    /// `unlend` of every lent temporary registered in the scopes from `from` up.
    fn unlend_scopes(&mut self, from: usize) {
        let lent: Vec<LocalId> = self.scopes[from..].iter().flat_map(|sc| sc.names.iter()).filter(|(n, _)| *n == LENT).map(|&(_, l)| l).collect();
        for t in lent {
            self.unlend(t);
        }
    }

    /// The early drops of the lent temporaries registered since `mark` in the innermost scope, where their statement or condition ends.
    /// The drop has no ticks: `unlend` relies on it, and the statement already counts the operations.
    fn drop_lent(&mut self, mark: usize) {
        let top = self.scopes.len() - 1;
        for k in (0..self.scopes[top].names.len()).rev() {
            let (n, l) = self.scopes[top].names[k];
            let drop_now = match n {
                _ if n == LENT => self.lent.iter().find(|r| r.local == l).is_some_and(|r| r.seq >= mark),
                _ if n == KEPT => self.kept.iter().find(|r| r.0 == l).is_some_and(|r| r.1 >= mark),
                _ => false,
            };
            if drop_now {
                self.scopes[top].names.remove(k);
                let line = self.line;
                self.blocks[self.cur].stmts.push(Stmt { kind: StmtKind::Drop(l), line, ticks: 0 });
            }
        }
    }

    fn drop_scope_at(&mut self, idx: usize) {
        for k in (0..self.scopes[idx].names.len()).rev() {
            let (n, l) = self.scopes[idx].names[k];
            if self.droppable(l) {
                if n == LENT {
                    // Lane 895: a lent drop has no ticks (`unlend` relies on it), like the lane 889 pin drops of `call`.
                    let line = self.line;
                    self.blocks[self.cur].stmts.push(Stmt { kind: StmtKind::Drop(l), line, ticks: 0 });
                } else {
                    self.push(StmtKind::Drop(l));
                }
            }
        }
        if let Some(a) = self.scopes[idx].arena {
            // Zero ticks: closing the arena is not an AST operation, so the costs of the engines do not move.
            let line = self.line;
            self.blocks[self.cur].stmts.push(Stmt { kind: StmtKind::ArenaEnd(a), line, ticks: 0 });
        }
    }

    /// Drops everything in the scopes above `depth` (innermost first) without leaving them.
    fn drop_down_to(&mut self, depth: usize) {
        for i in (depth..self.scopes.len()).rev() {
            self.drop_scope_at(i);
        }
    }

    /// Makes `o` safe to read after drops: a read of a user local is copied into a temp first.
    fn settle(&mut self, o: Operand) -> Operand {
        match o {
            Operand::Copy(l) | Operand::Move(l) if self.locals[l].user => {
                let (ty, class) = (self.locals[l].ty.clone(), self.locals[l].class);
                let t = self.assign(Rvalue::Use(o));
                // The copy holds the value the name held, so it has the name's type and class (a value held across a
                // `with` close is dropped on the error path only when the class is known by then).
                self.locals[t].ty = ty;
                self.locals[t].class = if class == Class::Borrow { Class::Unknown } else { class };
                // Lane 490 (D1): a lent copy of a call-result field binding holds a view, as a `borrow` local's copy does.
                if self.lent_copy(l) {
                    self.locals[t].ty = self.ty.clone();
                    self.locals[t].class = Class::Unknown;
                }
                Operand::Move(t)
            }
            other => other,
        }
    }

    /// B-1701: records an owned non-user temporary held while later sibling operands are evaluated.
    fn push_pending_temp(&mut self, o: &Operand) {
        if let Operand::Move(l) = o {
            if !self.locals[*l].user && self.class(*l).owned() {
                self.pending_temps.push(PendingTemp {
                    local: *l,
                    tries: self.tries.len(),
                    scope: self.scopes.len(),
                });
            }
        }
    }

    fn is_lent_in_scopes(&self, l: LocalId, from_scope: usize) -> bool {
        self.scopes[from_scope..].iter().any(|sc| sc.names.contains(&(LENT, l)))
    }

    /// B-1701: emits `Drop` (with 0 ticks) in reverse order for pending temporaries at or above `min_tries` and `min_scope`
    /// that are not currently tracked as `LENT` in `scopes[lent_from_scope..]` (which `drop_down_to` drops itself).
    /// Does not pop `pending_temps`, because the normal path after a diverging branch still needs them.
    fn emit_pending_drops(&mut self, min_tries: usize, min_scope: usize, lent_from_scope: usize) {
        let line = self.line;
        for i in (0..self.pending_temps.len()).rev() {
            let p = self.pending_temps[i];
            if p.tries >= min_tries && p.scope >= min_scope && !self.is_lent_in_scopes(p.local, lent_from_scope) {
                self.blocks[self.cur].stmts.push(Stmt { kind: StmtKind::Drop(p.local), line, ticks: 0 });
            }
        }
    }

    /// `ret_tick` is false for `?`, whose `EarlyErr` already counted the operation that leaves the function.
    fn finish_return(&mut self, v: Operand, ret_tick: bool) {
        let v = self.settle(v);
        self.emit_pending_drops(0, 0, 0);
        self.drop_down_to(0);
        if ret_tick {
            self.tick(1);
        }
        self.end(Terminator::Return(v));
    }

    /// `?` and friends: leave with `Err(e)` through the innermost `try` block, or return it.
    fn exit_with_err(&mut self, e: Operand) {
        let (tries, below) = (self.tries.len(), self.scopes.len());
        self.leave_with_err(tries, below, e);
    }

    /// Leaves with `Err(e)` through the innermost of the first `tries` open `try` blocks, or returns it. The `with` scopes left
    /// on the way below scope `below` close their resources and drop the results (R-OWN-12: the exit carries an error).
    fn leave_with_err(&mut self, tries: usize, below: usize, e: Operand) {
        let r = self.assign(Rvalue::Builtin { name: "Err".into(), args: vec![e], checked: true });
        match tries.checked_sub(1).map(|i| (self.tries[i].depth, self.tries[i].result, self.tries[i].exit)) {
            Some((depth, result, exit)) => {
                self.emit_pending_drops(tries, 0, depth);
                self.with_drops(depth, below);
                self.drop_down_to(depth);
                self.push(StmtKind::Assign(result, Rvalue::Use(Operand::Move(r))));
                self.end(Terminator::Goto(exit));
            }
            None => {
                self.emit_pending_drops(0, 0, 0);
                self.with_drops(0, below);
                self.drop_down_to(0);
                self.end(Terminator::Return(Operand::Move(r)));
            }
        }
    }

    /// Closes the resources of the `with` scopes in `from..to`, innermost first, and drops the results. No AST operation: the
    /// AST engine does it inside `EarlyErr` and `WithErr`, so the statements cost no tick.
    fn with_drops(&mut self, from: usize, to: usize) {
        for idx in (from..to).rev() {
            if let Some(w) = self.scopes[idx].with.clone() {
                let t = self.temp();
                let line = self.line;
                self.blocks[self.cur].stmts.push(Stmt { kind: StmtKind::Assign(t, Rvalue::WithClose { local: w.local, keep: None }), line, ticks: 0 });
            }
        }
    }

    /// The close of the `with` of scope `idx` at an exit of its block (R-OWN-12; the AST engine's `WithClose`). A failing
    /// close, unless `keep` (a returned value) is an `Err`, is converted as `?` converts it and leaves as a `?` written at the
    /// `with` does (`WithErr`); the lowering goes on where the close gave `Ok`.
    /// `held` is the value the exit carries past the close (the block's value, the returned value). When the close fails
    /// that value is abandoned, so an owned one is dropped on the error path (lane 194; the verifier now follows it).
    fn with_close(&mut self, idx: usize, keep: Option<Operand>, held: Option<LocalId>) {
        let Some(w) = self.scopes[idx].with.clone() else { return };
        self.tick(1); // WithClose
        let r = self.assign(Rvalue::WithClose { local: w.local, keep });
        let ok_bb = self.new_block();
        let err_bb = self.new_block();
        self.end_to(Terminator::Switch { scrut: r, arms: vec![(Some("Ok".into()), ok_bb), (None, err_bb)] }, err_bb);
        let mut e = Operand::Move(self.assign(Rvalue::Payload { of: r, idx: 0 }));
        if let Some(h) = held.filter(|&h| self.class(h).owned()) {
            self.push(StmtKind::Drop(h));
        }
        if let Some(conv) = w.conv {
            self.tick(1); // Call of the conversion
            e = self.call_user_or_builtin(&conv, vec![e], false);
        }
        self.tick(1); // WithErr
        self.leave_with_err(w.tries, idx, e);
        self.cur = ok_bb;
    }

    /// The `with` blocks an exit leaves, the scopes above `depth`, close innermost first (R-OWN-12).
    fn with_closes(&mut self, depth: usize, keep: Option<Operand>) {
        for idx in (depth..self.scopes.len()).rev() {
            let held = match &keep {
                Some(Operand::Copy(l) | Operand::Move(l)) => Some(*l),
                _ => None,
            };
            self.with_close(idx, keep.clone(), held);
        }
    }

    // ---- statements and blocks ----

    fn block(&mut self, b: &'a AstBlock) -> Operand {
        self.block_with(b, false)
    }

    /// Lowers a block. `carry` (a plain `ExprKind::Block`): when its value may be a view, the lent temporaries of the block are handed to the
    /// enclosing scope, so their drop is at that scope's end (lane 895); otherwise they are reverted.
    fn block_with(&mut self, b: &'a AstBlock, carry: bool) -> Operand {
        self.push_scope();
        self.rest.push((b, 0, self.scopes.len() - 1));
        let mut lets = 0;
        for (i, s) in b.stmts.iter().enumerate() {
            self.rest.last_mut().expect("this block").1 = i;
            self.stmt(s);
            lets += match s {
                AstStmt::Let { .. } | AstStmt::Var { .. } => 1,
                AstStmt::LetPair { .. } => 2,
                AstStmt::LetFields { fields, .. } => fields.len(),
                _ => 0,
            };
        }
        self.rest.last_mut().expect("this block").1 = b.stmts.len();
        let v = match &b.tail {
            Some(t) => self.value(t),
            None => {
                self.tick(1);
                // A block that ends in `return`, `break` or `continue` never yields: the other branches give its type.
                let leaves = matches!(b.stmts.last(), Some(AstStmt::Return(..) | AstStmt::Break(..) | AstStmt::Continue(..)));
                self.ty = Some(if leaves { self.cx.hir.k.never.clone() } else { self.cx.hir.unit() });
                Operand::Const(Const::Unit)
            }
        };
        self.rest.pop();
        let v = self.settle(v);
        let idx = self.scopes.len() - 1;
        let mut carried: Vec<(&'a str, LocalId)> = Vec::new();
        if self.may_view(&v) {
            let lent: Vec<LocalId> = self.scopes[idx].names.iter().filter(|(n, _)| *n == LENT).map(|&(_, l)| l).collect();
            if carry && idx > 0 {
                self.scopes[idx].names.retain(|&(n, _)| n != LENT);
                for t in lent {
                    carried.push((LENT, t));
                }
                for k in (0..self.scopes[idx].names.len()).rev() {
                    let (n, l) = self.scopes[idx].names[k];
                    if n == KEPT {
                        self.scopes[idx].names.remove(k);
                        carried.push((KEPT, l));
                    }
                }
                if let Some(tail) = &b.tail {
                    let mut roots = Vec::new();
                    self.borrow_call_view_roots_of(tail, &mut roots);
                    for r in roots {
                        if let Some(pos) = self.scopes[idx].names.iter().rposition(|&(n, l)| n != LENT && n != KEPT && l == r) {
                            self.scopes[idx].names.remove(pos);
                            let seq = self.lent_seq;
                            self.lent_seq += 1;
                            self.kept.push((r, seq));
                            carried.push((KEPT, r));
                        }
                    }
                }
            } else {
                for t in lent {
                    self.unlend(t);
                }
            }
        }
        self.drop_scope_at(idx);
        self.pop_scope();
        for (n, t) in carried.into_iter().rev() {
            self.scopes.last_mut().expect("a scope").names.push((n, t));
        }
        if lets > 0 {
            self.tick(1);
        }
        v
    }

    fn check_budget(&mut self) -> bool {
        if self.aborted {
            return true;
        }
        let nb = self.blocks.len();
        let nl = self.locals.len();
        let cells = nb.saturating_mul(nl);
        if nl > crate::mir_verify::MAX_MIR_LOCALS
            || nb > crate::mir_verify::MAX_MIR_BLOCKS
            || cells > crate::mir_verify::MAX_MIR_STATE_CELLS
        {
            self.aborted = true;
            self.cx.unsupported.borrow_mut().push(format!(
                "fn `{}` at line {} exceeds MIR complexity guard ({} blocks, {} locals, {} state cells; limits: {} blocks, {} locals, {} cells)",
                self.fn_name,
                self.line,
                nb,
                nl,
                cells,
                crate::mir_verify::MAX_MIR_BLOCKS,
                crate::mir_verify::MAX_MIR_LOCALS,
                crate::mir_verify::MAX_MIR_STATE_CELLS
            ));
            return true;
        }
        false
    }

    fn stmt(&mut self, s: &'a AstStmt) {
        if self.check_budget() {
            return;
        }
        match s {
            AstStmt::IndexAssign { base, vec_path, index, path, value, line } => {
                self.line = *line as u32;
                let mark = self.lent_seq;
                let pmark = self.pending_temps.len();
                let later_mark = self.later.len();
                self.later.push(Later::Expr(value, self.scopes.len()));
                let idx = self.expr(index, false);
                self.later.truncate(later_mark);
                let idx = self.pin_late(index, idx, std::iter::once(value), false);
                self.push_pending_temp(&idx);
                let val = self.mv(value);
                self.pending_temps.truncate(pmark);
                let escapes = self.may_view(&val);
                if escapes {
                    self.unlend_scopes(0);
                }
                self.tick(1); // SetIndex
                let mut args = Vec::with_capacity(3 + path.len());
                args.push(idx);
                args.push(val);
                args.push(Operand::Const(Const::Str(base.clone())));
                for seg in path {
                    args.push(Operand::Const(Const::Str(seg.clone())));
                }
                if let Some(l) = self.lookup(base) {
                    let dest = self.temp();
                    self.locals[dest].ty = Some(self.cx.hir.unit());
                    self.locals[dest].class = Class::Plain;
                    self.push(StmtKind::Mutate { dest, local: l, path: vec_path.clone(), name: "vec_set".into(), args, checked: true });
                } else {
                    let _ = self.invalid(format!("`{}` has no Vec named `{}`", base, base));
                }
                if !escapes {
                    self.drop_lent(mark);
                }
            }
            AstStmt::Let { name, ty: declared, value, line } | AstStmt::Var { name, ty: declared, value, line } => {
                let mark = self.lent_seq;
                self.line = *line as u32;
                // Lane 490 (D1): a `let` whose every tail is the name of a call-result field binding copies it (a `borrow` local); one whose
                // every tail is a field of a call result is such a binding. A mixed tail is neither (today's lowering, B-1603).
                // A copy whose source is not read again (`read_later`) keeps today's move, and the new binding becomes the owner: a view
                // that outlives the owner's scope (`{ let t = mkn(1).buf; let c = t; c }`) is then never made (validator 490s).
                let is_let = matches!(s, AstStmt::Let { .. });
                let names = is_let && self.call_field_tails(value, Tails::Name);
                let copies = names && self.read_later(value);
                // Lane 502 (D1 a): every tail a field of a place (`nd.buf`, `arena ar budget 10 { nd.buf }`, `{ with x = mk(1)? { nd.buf } }`).
                let lends = is_let && self.call_field_tails(value, Tails::PlaceField);
                let call_fields = is_let && self.call_field_tails(value, Tails::CallField);
                let mixed_place_field = is_let && !copies && !lends && !call_fields && self.call_field_tails(value, Tails::MixedField);
                let owner = is_let && !copies && (names || call_fields || mixed_place_field);
                let saved = std::mem::replace(&mut self.copy_call_owned, if copies { Some(self.locals.len()) } else { None });
                self.mixed_ty = None;
                let v = self.mv(value);
                self.copy_call_owned = saved;
                self.tick(1);
                let inferred = self.ty.take();
                let mixed_ty = self.mixed_ty.take();
                // A `var` can be assigned a value that fills the holes of a partial `Result` or `Option` type: untyped then.
                let t = match declared {
                    Some(d) => Some(self.cx.hir.share(d)),
                    None => inferred
                        .filter(|t| !(matches!(s, AstStmt::Var { .. }) && crate::mir_hir::has_hole(t)))
                        .or_else(|| mixed_ty.filter(|_| mixed_place_field)),
                };
                // Lane 443 (B-833, D2): a `let` bound to a field read of a place (a name, through fields) lends (R-OWN-11): the
                // local is `borrow T`, so it has no drop and is never moved; the owner drops the buffer once. A field of a call
                // result has no owner and keeps the owned type; so does a `Result` or `Option` field (the checker reads its `let` as a take-out,
                // 117.293 A1); a field that is not an owned kind (a counted or plain one) is unchanged.
                let place_borrow = lends
                    && t.as_ref().is_some_and(|ft| {
                        let base = strip(ft);
                        !matches!(base.name.as_str(), "Result" | "Option") && class_of(&Some(Rc::new(base.clone())), &self.cx.hir).owned()
                    });
                let t = match t {
                    Some(ft) if place_borrow && ft.name != "borrow" => {
                        Some(Rc::new(crate::parser::Type { name: "borrow".into(), args: vec![(*ft).clone()], source: None, region: None }))
                    }
                    Some(ft) if copies && ft.name != "borrow" => Some(Rc::new(crate::parser::Type { name: "borrow".into(), args: vec![(*ft).clone()], source: None, region: None })),
                    t => t,
                };
                let id = self.bind_value(name, v, t);
                if self.class(id) == Class::Plain {
                    self.drop_lent(mark);
                }
                if place_borrow && is_let && self.class(id) == Class::Borrow {
                    self.place_borrows.insert(id);
                }
                if owner && self.class(id).owned() && !self.locals[id].ty.as_ref().map_or(true, |t| matches!(strip(t).name.as_str(), "Result" | "Option")) {
                    self.call_owned.insert(id);
                } else if is_let && self.class(id) == Class::Borrow {
                    let mut roots = Vec::new();
                    self.view_roots_of(value, &mut roots);
                    let mut borrow_call_roots = Vec::new();
                    self.borrow_call_view_roots_of(value, &mut borrow_call_roots);
                    let scope = self.scopes.len() - 1;
                    for root in roots {
                        let from_borrow_call = borrow_call_roots.contains(&root);
                        self.call_views.push(CallView { local: id, name, root, scope, from_borrow_call });
                    }
                }
            }
            AstStmt::SetVar { name, value, line } => {
                self.line = *line as u32;
                let mark = self.lent_seq;
                let v = self.mv(value);
                let escapes = self.may_view(&v);
                self.tick(1);
                if let Some(l) = self.lookup(name) {
                    if self.class(l).owned() {
                        self.push(StmtKind::Drop(l));
                    }
                    self.push(StmtKind::Assign(l, Rvalue::Use(v)));
                }
                if escapes {
                    self.unlend_scopes(0);
                } else {
                    self.drop_lent(mark);
                }
            }
            AstStmt::While { cond, body, line } => {
                self.line = *line as u32;
                let head = self.new_block();
                let body_bb = self.new_block();
                let exit = self.new_block();
                self.tick(1); // LoopEnter
                self.end_to(Terminator::Goto(head), head);
                let mark = self.lent_seq;
                let later_mark = self.later.len();
                self.later.push(Later::WhileLoop(self.scopes.len()));
                let c = self.expr(cond, false);
                self.later.truncate(later_mark);
                self.drop_lent(mark);
                let loop_vars_mark = self.loop_vars.len();
                self.record_loop_bounds(cond, *line);
                self.tick(1); // JumpIfNot
                self.end_to(Terminator::Branch { cond: c, then: body_bb, els: exit }, body_bb);
                self.loops.push(LoopCtx { head, exit, depth: self.scopes.len() });
                self.block(body);
                self.loops.pop();
                self.loop_vars.truncate(loop_vars_mark);
                self.tick(2); // Pop of the body value, Jump to the test
                self.end_to(Terminator::Goto(head), exit);
                self.tick(1); // LoopExit, also where `break` lands
            }
            AstStmt::Break(line) => {
                self.line = *line as u32;
                let (depth, exit) = self.loops.last().map(|l| (l.depth, l.exit)).expect("break inside a loop");
                self.with_closes(depth, None);
                self.tick(1);
                self.emit_pending_drops(0, depth + 1, depth);
                self.drop_down_to(depth);
                self.end(Terminator::Goto(exit));
            }
            AstStmt::Continue(line) => {
                self.line = *line as u32;
                let (depth, head) = self.loops.last().map(|l| (l.depth, l.head)).expect("continue inside a loop");
                self.with_closes(depth, None);
                self.tick(1);
                self.emit_pending_drops(0, depth + 1, depth);
                self.drop_down_to(depth);
                self.end(Terminator::Goto(head));
            }
            AstStmt::LetPair { tx, rx, value, line } => {
                self.line = *line as u32;
                let v = self.expr(value, false);
                let vt = self.ty.take();
                self.tick(1); // BindPair
                let pair_name = vt.as_ref().map(|t| strip(t).name.clone()).unwrap_or_default();
                let elem = vt.as_ref().and_then(|t| strip(t).args.first().cloned()).unwrap_or_else(hole_ty);
                match pair_name.as_str() {
                    "WatchPair" => {
                        let tx_ty = Some(local_type("WatchTx", vec![elem.clone()]));
                        let rx_ty = Some(local_type("WatchRx", vec![elem]));
                        let t = self.bind_user(tx, tx_ty);
                        self.push(StmtKind::Assign(t, Rvalue::Use(v.clone())));
                        let r = self.bind_user(rx, rx_ty);
                        self.push(StmtKind::Assign(r, Rvalue::Use(v)));
                    }
                    "OneshotPair" => {
                        let src = self.assign(Rvalue::Use(v));
                        let tx_ty = Some(local_type("OneshotTx", vec![elem.clone()]));
                        let rx_ty = Some(local_type("OneshotRx", vec![elem]));
                        let t = self.bind_user(tx, tx_ty);
                        self.push(StmtKind::Assign(
                            t,
                            Rvalue::Builtin { name: "__syncx_oneshot_tx".into(), args: vec![Operand::Copy(src)], checked: true },
                        ));
                        let r = self.bind_user(rx, rx_ty);
                        self.push(StmtKind::Assign(
                            r,
                            Rvalue::Builtin { name: "__syncx_oneshot_rx".into(), args: vec![Operand::Move(src)], checked: true },
                        ));
                    }
                    "BroadcastPair" => {
                        let src = self.assign(Rvalue::Use(v));
                        let tx_ty = Some(local_type("BroadcastTx", vec![elem.clone()]));
                        let rx_ty = Some(local_type("BroadcastRx", vec![elem]));
                        let t = self.bind_user(tx, tx_ty);
                        self.push(StmtKind::Assign(t, Rvalue::Use(Operand::Copy(src))));
                        let r = self.bind_user(rx, rx_ty);
                        self.push(StmtKind::Assign(r, Rvalue::Use(Operand::Move(src))));
                    }
                    _ => {
                        let ch = Some(self.cx.hir.channel());
                        let t = self.bind_user(tx, ch.clone());
                        self.push(StmtKind::Assign(t, Rvalue::Use(v.clone())));
                        let rx_ty = Some(self.cx.hir.receiver_end());
                        let r = self.bind_user(rx, rx_ty);
                        self.push(StmtKind::Assign(r, Rvalue::Use(v)));
                    }
                }
            }
            AstStmt::LetFields { ty: tname, fields, value, line, .. } => {
                self.line = *line as u32;
                let v = self.mv(value);
                self.tick(1); // Destructure
                // D3: the record's class is what the facts give the moved value; Counted or Unknown keeps the copies.
                let src = match v {
                    Operand::Move(x) if self.class(x).owned() => Some(x),
                    _ => None,
                };
                let t = self.assign(Rvalue::Use(v));
                let owner = Some(self.cx.hir.named(tname));
                // B-1699 (DECISIONS 117.497 D1): a binder that owns its field takes it out of the record, in the payload binder's form
                // (`payload _t.i`, `i` the field's place in the declaration), and the record's `drop` frees what is left of it. A plain
                // field is a copy. A record whose class is not owned, a source that is not moved, or a destructure with no owning binder
                // keeps the copies (D3).
                let cx = self.cx;
                let decl = cx.hir.structs.get(tname.as_str()).map(|s| &s.fields);
                let rec_class = class_of(&owner, &self.cx.hir);
                let mut takes: Vec<(LocalId, usize)> = Vec::new();
                let mut copies: Vec<(LocalId, &String)> = Vec::new();
                for f in fields {
                    let ft = self.cx.hir.field_ty(&owner, f);
                    let l = self.bind_user(f, ft);
                    match decl.and_then(|d| d.iter().position(|(n, _)| n == f)) {
                        Some(i) if src.is_some() && rec_class.owned() && self.class(l).owned() => takes.push((l, i)),
                        _ => copies.push((l, f)),
                    }
                }
                // The record temporary holds the moved value, so it has its type and class: its `drop` frees what the takes left
                // (all of it when no binder owns, `let P { k, .. } = p`). A `field copy` of an owning field that is still live at that
                // drop stays refused by the emitter (`ownership:take-out`).
                if let (Some(x), true) = (src, rec_class.owned()) {
                    self.locals[t].ty = self.locals[x].ty.clone();
                    self.locals[t].class = self.locals[x].class;
                }
                for (l, f) in copies {
                    self.push(StmtKind::Assign(l, Rvalue::Field(Operand::Copy(t), f.clone())));
                }
                for (l, i) in takes {
                    self.push(StmtKind::Assign(l, Rvalue::Payload { of: t, idx: i }));
                }
                // The source is consumed by the destructuring (R-OWN-11).
                self.push(StmtKind::Drop(t));
            }
            AstStmt::Expr(e) | AstStmt::Discard(e) => {
                let mark = self.lent_seq;
                let o = self.expr(e, false);
                // A discarded value that owns something (a `Result` holding a Bytes) is dropped here (lane 038); a
                // named local is dropped at the end of its scope as before.
                if let Operand::Copy(l) | Operand::Move(l) = o {
                    if !self.locals[l].user && self.class(l).owned() {
                        self.push(StmtKind::Drop(l));
                    }
                }
                self.drop_lent(mark);
                self.tick(1); // Pop
            }
            AstStmt::Return(e, line) => {
                self.line = *line as u32;
                let v = self.mv(e);
                if self.may_view(&v) {
                    self.unlend_scopes(0);
                }
                // The `with` blocks of the function close first; a returned `Err` is kept over a close error (R-OWN-12).
                let v = if self.scopes.iter().any(|s| s.with.is_some()) {
                    let v = self.settle(v);
                    let keep = match &v {
                        Operand::Move(t) | Operand::Copy(t) => Some(Operand::Copy(*t)),
                        other => Some(other.clone()),
                    };
                    self.with_closes(0, keep);
                    v
                } else {
                    v
                };
                self.finish_return(v, true);
            }
            AstStmt::Assign { base, path, value, line } => {
                self.line = *line as u32;
                let v = self.mv(value);
                if self.may_view(&v) {
                    self.unlend_scopes(0);
                }
                self.tick(1); // SetPath
                if let Some(l) = self.lookup(base) {
                    self.push(StmtKind::SetPath { local: l, path: path.clone(), value: v });
                }
            }
        }
    }

    // ---- expressions ----

    /// A block's tail or a match arm's value: a read of a unique/resource/unknown local is a move.
    fn value(&mut self, e: &'a Expr) -> Operand {
        match self.expr(e, false) {
            Operand::Copy(l) if !matches!(self.class(l), Class::Plain | Class::Counted | Class::Borrow) && !self.lent_copy(l) => Operand::Move(l),
            o => o,
        }
    }

    /// An expression in a move position (R-OWN-2).
    fn mv(&mut self, e: &'a Expr) -> Operand {
        self.expr(e, true)
    }

    /// The moved operands of the fields of a struct literal or `new_in`, each pinned when a later field may write its local (lane 527, D1).
    fn field_operands(&mut self, fields: &'a [(String, Expr)]) -> Vec<(String, Operand)> {
        let mark = self.pending_temps.len();
        let mut out = Vec::with_capacity(fields.len());
        let later_scope = self.scopes.len();
        for (i, (f, a)) in fields.iter().enumerate() {
            let later_mark = self.later.len();
            if i + 1 < fields.len() {
                self.later.push(Later::FieldSlice(&fields[i + 1..], later_scope));
            }
            let o = self.mv(a);
            self.later.truncate(later_mark);
            let p = self.pin_late(a, o, fields[i + 1..].iter().map(|(_, x)| x), false);
            self.push_pending_temp(&p);
            out.push((f.clone(), p));
        }
        self.pending_temps.truncate(mark);
        out
    }

    /// The moved operands of the arguments of a variant or a `spawn`, each pinned when a later argument may write its local (lane 527, D1).
    fn arg_operands(&mut self, args: &'a [Expr]) -> Vec<Operand> {
        let mark = self.pending_temps.len();
        let mut out = Vec::with_capacity(args.len());
        let later_scope = self.scopes.len();
        for (i, a) in args.iter().enumerate() {
            let later_mark = self.later.len();
            if i + 1 < args.len() {
                self.later.push(Later::ExprSlice(&args[i + 1..], later_scope));
            }
            let o = self.mv(a);
            self.later.truncate(later_mark);
            let p = self.pin_late(a, o, args[i + 1..].iter(), false);
            self.push_pending_temp(&p);
            out.push(p);
        }
        self.pending_temps.truncate(mark);
        out
    }

    /// Sets the type register and passes the operand through.
    fn typed(&mut self, ty: Option<Ty>, o: Operand) -> Operand {
        if ty.is_some() {
            self.mixed_ty = None;
        }
        self.ty = ty;
        o
    }

    /// B-2224: joins two arm types after stripping a single leading `borrow`, when the two arms mixed `borrow T` and `T`.
    fn unborrow_join(&self, a: &Ty, b: &Ty) -> Option<Ty> {
        let strip_b = |t: &Ty| if t.name == "borrow" && t.args.len() == 1 { Rc::new(t.args[0].clone()) } else { t.clone() };
        self.cx.hir.join(Some(strip_b(a)), Some(strip_b(b)))
    }

    fn use_local(&mut self, name: &str, mv: bool) -> Operand {
        match self.lookup(name) {
            Some(l) => {
                self.ty = self.locals[l].ty.clone();
                // Lane 490 (D1): the bare name of a call-result field binding in a `let` that copies it is lent, not moved.
                if self.lent_copy(l) {
                    self.ty = self.ty.take().map(|t| Rc::new(crate::parser::Type { name: "borrow".into(), args: vec![(*t).clone()], source: None, region: None }));
                    return Operand::Copy(l);
                }
                // A plain value (Int, Bool, a channel end) is never emptied by a move, so it is read as a copy. So is a counted value (R-OWN-10: a
                // read never invalidates the source; the copy shares the count, as the lent form above does): a `move` of it would be a move of a root
                // for the view pass of the verifier while a view of it is live (lane 544). Only Unique, Resource and Unknown locals are moved.
                if mv && !matches!(self.class(l), Class::Plain | Class::Counted | Class::Borrow) {
                    Operand::Move(l)
                } else {
                    Operand::Copy(l)
                }
            }
            None => {
                let t = self.assign(Rvalue::Static(name.to_string()));
                self.ty = self.cx.hir.statics.get(name).cloned();
                Operand::Copy(t)
            }
        }
    }

    /// B-1298 (lane 512): a `var` parameter of the caller is a Borrow-class local. When its type holds nothing owned (a struct of scalars, a
    /// Str: Plain or Counted content) the read `o` of it is copied like a local of that class; the type and class of the value are returned.
    /// A `var` parameter that owns a buffer has no content to copy (a copy would be a second owner, and the checker refuses the call).
    fn var_content(&self, o: &Operand) -> Option<(Ty, Class)> {
        self.var_inner(o).filter(|(_, class)| matches!(class, Class::Plain | Class::Counted))
    }

    /// The shared content type and class of the `var` parameter local that `o` reads, whatever the class (`var_content` keeps the Plain and Counted ones).
    fn var_inner(&self, o: &Operand) -> Option<(Ty, Class)> {
        match o {
            Operand::Copy(l) if self.locals[*l].user && self.locals[*l].class == Class::Borrow => {
                self.locals[*l].ty.as_ref().filter(|t| t.name == "var" && t.args.len() == 1).map(|t| {
                    let inner = self.cx.hir.share(&t.args[0]);
                    let class = if inner.name == "Slice" && !inner.args.is_empty() {
                        Class::Unique
                    } else {
                        class_of(&Some(inner.clone()), &self.cx.hir)
                    };
                    (inner, class)
                })
            }
            _ => None,
        }
    }

    /// Lane 534 (D1, B-1581): the read `o` is a bare name of an owned root that the checker lends: a user local of class Unique or Resource, or a
    /// `var` parameter whose content is one of those. Returns the type the view's temporary holds (the content of a `var` parameter).
    fn lent_root(&self, o: &Operand) -> Option<Option<Ty>> {
        let Operand::Copy(l) = o else { return None };
        if !self.locals[*l].user {
            return None;
        }
        match self.locals[*l].class {
            Class::Unique | Class::Resource => Some(self.locals[*l].ty.clone()),
            Class::Borrow => self.var_inner(o).filter(|(_, class)| matches!(class, Class::Unique | Class::Resource)).map(|(t, _)| Some(t)),
            _ => None,
        }
    }

    /// Lane 534 (D1): copies the lent root `o` into a Borrow-class temporary, so the verifier sees the lend begin where it is evaluated (R-VAR-4).
    /// The caller sets the temporary to Unit after the call.
    fn lend_view(&mut self, o: Operand, ty: Option<Ty>) -> (Operand, LocalId) {
        let Operand::Copy(l) = o else { unreachable!("lent_root checked") };
        let t = self.assign(Rvalue::Use(Operand::Copy(l)));
        self.locals[t].ty = ty;
        self.locals[t].class = Class::Borrow;
        (Operand::Copy(t), t)
    }

    /// Lane 527 (D1, B-1837): the operand `o` of the expression `x` is a read of a user local that a LATER operand of the same operation
    /// (`later`) may write (`may_write`). The operation reads its operands when it runs, after the later ones ran, so the read is copied into a
    /// temp where it stands (the B-908 form, lane 354: a Counted temp needs no drop). A local of class Plain or Counted, a late-typed local
    /// (lane 552: class Unknown, no type), or a `var` parameter whose value is one of those, is pinned; any other operand, and every operand when no later one writes, is returned as it is.
    fn pin_late<'e>(&mut self, x: &Expr, o: Operand, later: impl IntoIterator<Item = &'e Expr>, forced: bool) -> Operand {
        let ExprKind::Var(n) = &x.kind else { return o };
        let (Operand::Copy(l) | Operand::Move(l)) = &o else { return o };
        let l = *l;
        if !self.locals[l].user {
            return o;
        }
        let (ty, class) = match self.locals[l].class {
            Class::Plain | Class::Counted => (self.locals[l].ty.clone(), self.locals[l].class),
            // Lane 552 (D1): a late-typed local (`var o = None;`, the facts layer dropped a type with a hole) is pinned like a Counted one.
            Class::Unknown if self.locals[l].ty.is_none() => (None, Class::Unknown),
            Class::Borrow => match self.var_content(&o) {
                Some((t, c)) => (Some(t), c),
                None => return o,
            },
            _ => return o,
        };
        let cx = self.cx;
        if !forced && !later.into_iter().any(|e| may_write(cx, e, n)) {
            return o;
        }
        let t = self.assign(Rvalue::Use(Operand::Copy(l)));
        self.locals[t].ty = ty;
        self.locals[t].class = class;
        if matches!(o, Operand::Move(_)) {
            Operand::Move(t)
        } else {
            Operand::Copy(t)
        }
    }

    fn expr(&mut self, e: &'a Expr, mv: bool) -> Operand {
        self.line = e.line as u32;
        if self.check_budget() {
            self.ty = None;
            return Operand::Const(Const::Unit);
        }
        let o = self.expr_inner(e, mv);
        // Lane 026: a temporary that holds the value of a typed expression gets the type and class, so the ownership
        // verifier follows owned temporaries as well as named locals.
        if let (Some(t), Operand::Move(l) | Operand::Copy(l)) = (&self.ty, &o) {
            let loc = &mut self.locals[*l];
            if !loc.user && loc.ty.is_none() && loc.class == Class::Unknown {
                loc.class = class_of(&Some(t.clone()), &self.cx.hir);
                loc.ty = Some(t.clone());
            }
        }
        if self.ty.is_some() {
            self.facts.typed += 1;
        } else {
            self.facts.untyped += 1;
            let label = match &e.kind {
                ExprKind::Call { name, .. } => format!("call {}", name),
                ExprKind::Method { name, .. } => format!("method {}", name),
                k => {
                    let d = format!("{:?}", k);
                    d.split(|c: char| c == '(' || c == ' ' || c == '{').next().unwrap_or("?").to_string()
                }
            };
            *self.facts.untyped_by.entry(label).or_insert(0) += 1;
        }
        o
    }

    fn expr_inner(&mut self, e: &'a Expr, mv: bool) -> Operand {
        let hir = &self.cx.hir;
        match &e.kind {
            ExprKind::Int(n, site) => {
                self.tick(1);
                let t = hir.int(*site.borrow());
                // A whole-number literal the checker typed `Float` is a Float constant.
                let c = if *site.borrow() == IntTy::Float { Const::Float(*n as f64) } else { Const::Int(*n) };
                self.typed(Some(t), Operand::Const(c))
            }
            ExprKind::Float(x) => {
                self.tick(1);
                let t = hir.int(IntTy::Float);
                self.typed(Some(t), Operand::Const(Const::Float(*x)))
            }
            ExprKind::Str(s) => {
                self.tick(1);
                let t = hir.k.string.clone();
                self.typed(Some(t), Operand::Const(Const::Str(s.clone())))
            }
            ExprKind::Bool(b) => {
                self.tick(1);
                let t = hir.boolean();
                self.typed(Some(t), Operand::Const(Const::Bool(*b)))
            }
            ExprKind::Var(name) => {
                self.tick(1);
                self.use_local(name, mv)
            }
            ExprKind::Neg(inner, ty) => {
                let o = self.expr(inner, false);
                self.tick(1);
                let ity = *ty.borrow();
                let checked = !self.split_overflow(BinOp::Sub, ity, &o, None);
                let r = Operand::Move(self.assign(Rvalue::Neg(ity, o, checked)));
                let t = self.cx.hir.int(*ty.borrow());
                self.typed(Some(t), r)
            }
            ExprKind::Not(inner) => {
                let o = self.expr(inner, false);
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Not(o)));
                let t = self.cx.hir.boolean();
                self.typed(Some(t), r)
            }
            ExprKind::BitNot(inner, ty) => {
                let o = self.expr(inner, false);
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::BitNot(*ty.borrow(), o)));
                let t = self.cx.hir.int(*ty.borrow());
                self.typed(Some(t), r)
            }
            ExprKind::Binary { op: op @ (BinOp::And | BinOp::Or), lhs, rhs, .. } => {
                let res = self.temp();
                let later_mark = self.later.len();
                self.later.push(Later::Expr(rhs, self.scopes.len()));
                let l = self.expr(lhs, false);
                self.later.truncate(later_mark);
                self.push(StmtKind::Assign(res, Rvalue::Use(l)));
                let rhs_bb = self.new_block();
                let end = self.new_block();
                self.tick(1); // ShortCircuit
                let t = if *op == BinOp::Or { Terminator::Branch { cond: Operand::Copy(res), then: end, els: rhs_bb } } else {
                    Terminator::Branch { cond: Operand::Copy(res), then: rhs_bb, els: end }
                };
                self.end_to(t, rhs_bb);
                let mark = self.lent_seq;
                let r = self.expr(rhs, false);
                self.push(StmtKind::Assign(res, Rvalue::Use(r)));
                // The right operand runs on one path only and has no scope: its lent temporaries end here.
                self.drop_lent(mark);
                self.end_to(Terminator::Goto(end), end);
                let t = self.cx.hir.boolean();
                self.typed(Some(t), Operand::Move(res))
            }
            ExprKind::Binary { op, lhs, rhs, ty } => {
                let mark = self.pending_temps.len();
                let later_mark = self.later.len();
                self.later.push(Later::Expr(rhs, self.scopes.len()));
                let l = self.expr(lhs, false);
                self.later.truncate(later_mark);
                let lt = self.ty.clone();
                let l = self.pin_late(lhs, l, std::iter::once(&**rhs), false);
                self.push_pending_temp(&l);
                let r = self.expr(rhs, false);
                self.pending_temps.truncate(mark);
                self.tick(1);
                let ity = *ty.borrow();
                use BinOp::*;
                let is_str = *op == Add && lt.as_ref().is_some_and(|t| Rc::ptr_eq(&self.cx.hir.k.string, t) || matches!(t.name.as_str(), "Str" | "String"));
                // `+ - * / %` on integers: the overflow check is its own statement just before the operation (B-434).
                let checked = is_str || !matches!(op, Add | Sub | Mul | Div | Rem) || !self.split_overflow(*op, ity, &l, Some(&r));
                let res = Operand::Move(self.assign(Rvalue::Bin { op: *op, ty: ity, l, r, checked }));
                let rt = if is_str {
                    // `+` on two Strs joins them: a new Str, not an integer operation.
                    self.cx.hir.k.string.clone()
                } else if matches!(op, Add | Sub | Mul | Div | Rem | Shl | Shr | BitAnd | BitOr | BitXor) {
                    self.facts.ranges.push(RangeFact::IntOp { line: e.line, op: *op, ty: ity, lhs: lit(lhs), rhs: lit(rhs) });
                    self.cx.hir.int(ity)
                } else {
                    self.cx.hir.boolean()
                };
                self.typed(Some(rt), res)
            }
            ExprKind::Try(inner, site) => self.try_expr(inner, site.borrow().clone()),
            ExprKind::If { cond, then, els } => {
                let mark = self.lent_seq;
                let later_mark = self.later.len();
                let later_scope = self.scopes.len();
                self.later.push(Later::Block(then, later_scope));
                if let Some(b) = els {
                    self.later.push(Later::Block(b, later_scope));
                }
                let c = self.expr(cond, false);
                self.later.truncate(later_mark);
                self.drop_lent(mark);
                let res = self.temp();
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let end = self.new_block();
                self.tick(1); // JumpIfNot
                self.end_to(Terminator::Branch { cond: c, then: then_bb, els: else_bb }, then_bb);
                let v = self.block(then);
                let ta = self.ty.take();
                let then_end = self.cur;
                let then_stmt = self.blocks[then_end].stmts.len();
                self.push(StmtKind::Assign(res, Rvalue::Use(v)));
                self.tick(1); // Jump over the else branch
                self.end_to(Terminator::Goto(end), else_bb);
                let v = match els {
                    Some(b) => self.block(b),
                    None => {
                        self.tick(1); // Push of ()
                        Operand::Const(Const::Unit)
                    }
                };
                let tb = if els.is_some() { self.ty.take() } else { Some(self.cx.hir.unit()) };
                let else_end = self.cur;
                let else_stmt = self.blocks[else_end].stmts.len();
                self.push(StmtKind::Assign(res, Rvalue::Use(v)));
                self.end_to(Terminator::Goto(end), end);
                self.mixed_ty = None;
                let mut t = self.cx.hir.join(ta.clone(), tb.clone());
                let mut mixed_out = None;
                if t.is_none() {
                    if let (Some(a), Some(b)) = (&ta, &tb) {
                        if let Some(joined) = self.unborrow_join(a, b) {
                            if class_of(&Some(joined.clone()), &self.cx.hir) == Class::Counted {
                                let upgrade = |blocks: &mut [Block], bb: BlockId, idx: usize| {
                                    if let StmtKind::Assign(_, Rvalue::Use(op)) = &blocks[bb].stmts[idx].kind {
                                        let op = op.clone();
                                        blocks[bb].stmts[idx].kind = StmtKind::Assign(res, Rvalue::Builtin { name: "own".into(), args: vec![op], checked: true });
                                    }
                                };
                                if a.name == "borrow" {
                                    upgrade(&mut self.blocks, then_end, then_stmt);
                                }
                                if b.name == "borrow" {
                                    upgrade(&mut self.blocks, else_end, else_stmt);
                                }
                                t = Some(joined);
                            } else {
                                mixed_out = Some(joined);
                            }
                        }
                    }
                }
                let out = self.typed(t, Operand::Move(res));
                self.mixed_ty = mixed_out;
                out
            }
            ExprKind::Block(b) => self.block_with(b, true),
            ExprKind::TryBlock(b) => {
                let res = self.temp();
                let exit = self.new_block();
                self.tick(1); // TryBegin
                self.tries.push(TryCtx { exit, result: res, depth: self.scopes.len() });
                let v = self.block(b);
                let t = self.ty.take();
                self.tries.pop();
                self.tick(1); // TryEnd
                self.push(StmtKind::Assign(res, Rvalue::Use(v)));
                self.end_to(Terminator::Goto(exit), exit);
                // `?` inside the block ends it with an `Err` of another type, so a partial type is not its type.
                let t = t.filter(|t| !crate::mir_hir::has_hole(t));
                self.typed(t, Operand::Move(res))
            }
            ExprKind::StructLit { name, fields } => {
                let fs = self.field_operands(fields);
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Record { name: name.clone(), fields: fs }));
                let t = self.cx.hir.named(name);
                self.typed(Some(t), r)
            }
            ExprKind::StaticCall { .. } => unreachable!("mono.rs makes a static trait call a plain call (lane 283)"),
            ExprKind::Variant { ty, name, args } => {
                let a = self.arg_operands(args);
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Variant { ty: ty.clone(), name: name.clone(), args: a }));
                let t = self.cx.hir.named(ty);
                self.typed(Some(t), r)
            }
            ExprKind::Field { base, name } => {
                let b = self.expr(base, false);
                let bt = self.ty.take();
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Field(b, name.clone())));
                let ft = self.cx.hir.field_ty(&bt, name);
                // B-1857: a field read through a `borrow` base (a `borrow` parameter, a call or method that returns `borrow[p] T`, or a block,
                // `if` or `match` of those) is a view of the lender's field: it is typed `borrow F`, so a `let` of it is a borrow local with no
                // drop and never a call-result owner. A `Result` or `Option` field keeps its type (the checker reads its `let` as a take-out).
                let ft = match (bt, ft) {
                    (Some(b), Some(f)) if b.name == "borrow" && f.name != "borrow" && !matches!(strip(&f).name.as_str(), "Result" | "Option") && class_of(&Some(f.clone()), &self.cx.hir).owned() => {
                        Some(Rc::new(crate::parser::Type { name: "borrow".into(), args: vec![(*f).clone()], source: None, region: None }))
                    }
                    (_, f) => f,
                };
                self.typed(ft, r)
            }
            ExprKind::Method { recv, name, args, .. } => self.method(e, recv, name, args),
            ExprKind::Arena { name, budget, block } => {
                let later_mark = self.later.len();
                self.later.push(Later::NamedBlock(name, block, self.scopes.len()));
                let b = budget.as_ref().map(|b| self.expr(b, false));
                self.later.truncate(later_mark);
                self.push_scope();
                self.tick(2); // NewArena, Bind of the arena name
                let v = self.assign(Rvalue::NewArena { budget: b });
                let at = Some(self.cx.hir.arena());
                self.bind_value(name, Operand::Move(v), at);
                let arena_local = self.lookup(name);
                self.scopes.last_mut().expect("the arena scope").arena = arena_local;
                let r = self.block_with(block, true);
                let rt = self.ty.take();
                let r = self.settle(r);
                let idx = self.scopes.len() - 1;
                let mut carried: Vec<(&'a str, LocalId)> = Vec::new();
                if idx > 0 && self.may_view(&r) {
                    for k in (0..self.scopes[idx].names.len()).rev() {
                        let (n, l) = self.scopes[idx].names[k];
                        if n == KEPT {
                            self.scopes[idx].names.remove(k);
                            carried.push((KEPT, l));
                        }
                    }
                }
                let lent: Vec<LocalId> = self.scopes[idx].names.iter().filter(|(n, _)| *n == LENT).map(|&(_, l)| l).collect();
                for t in lent {
                    self.unlend(t);
                }
                self.drop_scope_at(idx);
                self.pop_scope();
                for (n, t) in carried.into_iter().rev() {
                    self.scopes.last_mut().expect("a scope").names.push((n, t));
                }
                self.tick(1); // PopEnv of the arena name
                self.typed(rt, r)
            }
            ExprKind::NewIn { ty, region, fields } => {
                let fs = self.field_operands(fields);
                self.tick(1); // MkRecord
                let rec = self.assign(Rvalue::Record { name: ty.clone(), fields: fs });
                self.tick(1); // Load of the arena
                let arena = self.use_local(region, false);
                self.tick(1); // ArenaCharge
                let plan = self
                    .cx
                    .plans
                    .get(ty)
                    .cloned()
                    .unwrap_or(crate::layout::Plan { fixed: crate::layout::HEADER, texts: Vec::new() });
                let r = Operand::Move(self.assign(Rvalue::ArenaCharge { plan, arena, value: Operand::Move(rec) }));
                let t = self.cx.hir.named(ty);
                self.typed(Some(t), r)
            }
            ExprKind::Decode { target, arg } => {
                let a = self.expr(arg, false);
                let fields = self.cx.decls.get(target.name.as_str()).cloned().unwrap_or_default();
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Decode { target: target.name.clone(), fields, arg: a }));
                let t = Rc::new(crate::parser::Type {
                    name: "Result".into(),
                    args: vec![crate::parser::Type { name: "DecodeError".into(), args: vec![], source: None, region: None }, target.clone()],
                    source: None,
                    region: None,
                });
                self.typed(Some(t), r)
            }
            ExprKind::Spawn { name, args } => {
                let a = self.arg_operands(args);
                if a.iter().any(|o| self.may_view(o)) {
                    self.unlend_scopes(0);
                }
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Spawn { name: name.clone(), args: a }));
                let t = match self.cx.hir.fns.get(name.as_str()) {
                    Some((i, f, cell)) => {
                        self.facts.callees.push(*i);
                        let ret = self.cx.hir.ret_of(cell, f);
                        Some(Rc::new(crate::parser::Type { name: "Handle".into(), args: vec![(*ret).clone()], source: None, region: None }))
                    }
                    None => None,
                };
                self.typed(t, r)
            }
            ExprKind::Index { base, index } => {
                let mark = self.pending_temps.len();
                let later_mark = self.later.len();
                self.later.push(Later::Expr(index, self.scopes.len()));
                let b = self.expr(base, false);
                self.later.truncate(later_mark);
                let bt = self.ty.take();
                let mut lent_temp = None;
                let b = match self.lent_root(&b) {
                    Some(ty) if may_change_root(self.cx, index) => {
                        let (v, t) = self.lend_view(b, ty);
                        lent_temp = Some(t);
                        v
                    }
                    _ => b,
                };
                self.push_pending_temp(&b);
                let i = self.expr(index, false);
                self.pending_temps.truncate(mark);
                self.tick(1);
                let vname = match &base.kind {
                    ExprKind::Var(n) if !n.contains('#') => n.clone(),
                    _ => "Vec".to_string(),
                };
                if let (ExprKind::Var(buf), ExprKind::Var(idx_name)) = (&base.kind, &index.kind) {
                    if self.loop_vars.iter().any(|v| *v == idx_name.as_str()) {
                        self.facts.ranges.push(RangeFact::ByteIndex { line: e.line, buf: buf.clone(), index: idx_name.clone() });
                    }
                }
                let checked = !(matches!(b, Operand::Copy(_) | Operand::Move(_)) && self.split_bounds(BoundsOp::Get, as_copy(&b), &i, None));
                let r = Operand::Move(self.assign(Rvalue::Builtin {
                    name: "vec_index".into(),
                    args: vec![b, i, Operand::Const(Const::Str(vname))],
                    checked,
                }));
                if let Some(lt) = lent_temp {
                    self.push(StmtKind::Assign(lt, Rvalue::Use(Operand::Const(Const::Unit))));
                }
                let et = bt.and_then(|t| {
                    let s = strip(&t);
                    if matches!(s.name.as_str(), "Vec" | "Slice") {
                        s.args.first().filter(|a| a.name != crate::mir_hir::HOLE).map(|a| Rc::new(a.clone()))
                    } else {
                        None
                    }
                });
                self.typed(et, r)
            }
            ExprKind::VecLit(elems) => {
                let mark = self.pending_temps.len();
                let mut a = Vec::with_capacity(elems.len());
                let later_scope = self.scopes.len();
                let mut elem_ty: Option<Ty> = None;
                let any_write = elems.iter().any(|x| expr_may_write_any(self.cx, x));
                for (i, elem) in elems.iter().enumerate() {
                    if self.check_budget() {
                        break;
                    }
                    let later_mark = self.later.len();
                    if i + 1 < elems.len() {
                        self.later.push(Later::ExprSlice(&elems[i + 1..], later_scope));
                    }
                    let o = self.mv(elem);
                    self.later.truncate(later_mark);
                    let et = self.ty.take();
                    elem_ty = match elem_ty {
                        None => et,
                        Some(prev) => self.cx.hir.join(Some(prev), et),
                    };
                    let p = if any_write {
                        self.pin_late(elem, o, elems[i + 1..].iter(), false)
                    } else {
                        o
                    };
                    self.push_pending_temp(&p);
                    a.push(p);
                }
                self.pending_temps.truncate(mark);
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Builtin { name: "vec_lit".into(), args: a, checked: true }));
                let elem = elem_ty.unwrap_or_else(|| self.cx.hir.k.hole.clone());
                let t = Rc::new(crate::parser::Type { name: "Vec".into(), args: vec![(*elem).clone()], source: None, region: None });
                self.typed(Some(t), r)
            }
            ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
            ExprKind::With { name, value, body, conv } => {
                // R-OWN-12: the resource's scope closes it at every exit: the end here, `break`, `continue` and `return` by
                // `with_closes`, `?` in `leave_with_err`.
                let later_mark = self.later.len();
                self.later.push(Later::NamedBlock(name, body, self.scopes.len()));
                let v = self.mv(value);
                self.later.truncate(later_mark);
                let vt = self.ty.take();
                self.push_scope();
                self.tick(1); // BindWith
                let local = self.bind_value(name, v, vt);
                let tries = self.tries.len();
                self.scopes.last_mut().expect("the with scope").with = Some(WithCtx { local, conv: conv.borrow().clone(), tries });
                let r = self.block_with(body, true);
                let rt = self.ty.take();
                let r = self.settle(r);
                let idx = self.scopes.len() - 1;
                let held = match &r {
                    Operand::Copy(l) | Operand::Move(l) => Some(*l),
                    _ => None,
                };
                self.with_close(idx, None, held);
                let mut carried: Vec<(&'a str, LocalId)> = Vec::new();
                if idx > 0 && self.may_view(&r) {
                    for k in (0..self.scopes[idx].names.len()).rev() {
                        let (n, l) = self.scopes[idx].names[k];
                        if n == KEPT || n == LENT {
                            self.scopes[idx].names.remove(k);
                            carried.push((n, l));
                        }
                    }
                } else {
                    let lent: Vec<LocalId> = self.scopes[idx].names.iter().filter(|(n, _)| *n == LENT).map(|&(_, l)| l).collect();
                    for t in lent {
                        self.unlend(t);
                    }
                }
                self.drop_scope_at(idx);
                self.pop_scope();
                for (n, t) in carried.into_iter().rev() {
                    self.scopes.last_mut().expect("a scope").names.push((n, t));
                }
                self.typed(rt, r)
            }
            ExprKind::Match { scrut, arms } => self.match_expr(scrut, arms),
            ExprKind::Select { arms, .. } => self.select_expr(arms),
            ExprKind::Call { name, args, .. } => self.call(name, args, e.line, crate::tailcall::key(e)),
        }
    }

    fn try_expr(&mut self, inner: &'a Expr, conv: Option<String>) -> Operand {
        // `r?` consumes a named Result (lane 038), as `expr_move` does in the AST executor.
        let v = if matches!(inner.kind, ExprKind::Var(_)) { self.mv(inner) } else { self.expr(inner, false) };
        let it = self.ty.take();
        let s = self.assign(Rvalue::Use(v));
        let ok_bb = self.new_block();
        let err_bb = self.new_block();
        self.tick(1); // Unwrap
        self.end_to(Terminator::Switch { scrut: s, arms: vec![(Some("Ok".into()), ok_bb), (None, err_bb)] }, err_bb);
        // Err path: convert the error if the checker chose a `convert` (R-RES-3), then leave.
        let mut e = Operand::Move(self.assign(Rvalue::Payload { of: s, idx: 0 }));
        if let Some(conv) = conv {
            self.tick(1); // Call of the conversion
            e = self.call_user_or_builtin(&conv, vec![e], false);
        }
        self.tick(1); // EarlyErr
        self.exit_with_err(e);
        self.cur = ok_bb;
        let r = Operand::Move(self.assign(Rvalue::Payload { of: s, idx: 0 }));
        let t = it.and_then(|t| if strip(&t).name == "Result" { strip(&t).args.get(1).map(|a| Rc::new(a.clone())) } else { None });
        self.typed(t, r)
    }

    fn invalid(&mut self, why: String) -> Operand {
        let r = self.assign(Rvalue::Invalid(why));
        Operand::Move(r)
    }

    fn method(&mut self, e: &'a Expr, recv: &'a Expr, name: &str, _args: &'a [Expr]) -> Operand {
        match name {
            "close" => {
                let r = self.mv(recv);
                self.tick(1);
                let o = Operand::Move(self.assign(Rvalue::Close(r)));
                let t = self.cx.hir.result_unit();
                self.typed(Some(t), o)
            }
            "join" => {
                // R-SCP-1: `join` consumes the handle.
                let h = self.mv(recv);
                let ht = self.ty.take();
                self.tick(1); // Join
                self.unlend_inflight();
                let dest = self.temp();
                let next = self.new_block();
                self.end_to(
                    Terminator::Suspend { kind: SuspendKind::Join, dest, callee: "join".into(), args: vec![h], target: next },
                    next,
                );
                let t = ht.and_then(|t| strip(&t).args.first().map(|a| Rc::new(a.clone())));
                self.typed(t, Operand::Move(dest))
            }
            "set" => {
                let mut done = false;
                if let (Some((var, path)), ExprKind::Method { args, .. }) = (crate::parser::field_path(recv), &e.kind) {
                    if let Some(v) = args.first() {
                        let v = self.mv(v);
                        if self.may_view(&v) {
                            self.unlend_scopes(0);
                        }
                        self.tick(1); // SetPath
                        if let Some(l) = self.lookup(&var) {
                            self.push(StmtKind::SetPath { local: l, path, value: v });
                            done = true;
                        }
                    }
                }
                if !done {
                    return self.invalid("`Cell.set` on a receiver that is not a field path".into());
                }
                self.tick(1); // Push of ()
                let t = self.cx.hir.unit();
                self.typed(Some(t), Operand::Const(Const::Unit))
            }
            "get" => {
                let r = self.expr(recv, false);
                let rt = self.ty.take();
                self.tick(1);
                let o = Operand::Move(self.assign(Rvalue::CellGet(r)));
                let t = rt.and_then(|t| strip(&t).args.first().map(|a| Rc::new(a.clone())));
                self.typed(t, o)
            }
            // `clone` of a counted value is the value itself in this prototype (values are shared or copied at run time).
            "clone" => self.expr(recv, false),
            _ => {
                self.expr(recv, false);
                self.invalid(format!("method `{}` is not lowered", name))
            }
        }
    }

    /// Whether every arm of a generated dispatch match (its binder is `dyn#N`, see mono.rs `lower_dyn`) passes the
    /// payload to a `borrow` parameter. Such a match reads the scrutinee: it is not moved, and the payload is a borrow.
    /// A user `match` never has these binders, so its move rule (R-MAT-3) is unchanged.
    fn dispatch_borrows(&self, arms: &[crate::parser::Arm]) -> bool {
        !arms.is_empty()
            && arms.iter().all(|a| match (&a.pat, &a.body.kind) {
                (Pat::Variant { binds, .. }, ExprKind::Call { name, args, .. }) if binds.len() == 1 && binds[0].starts_with("dyn#") => {
                    matches!(args.first().map(|x| &x.kind), Some(ExprKind::Var(v)) if *v == binds[0])
                        && self.cx.hir.fns.get(name.as_str()).map_or(false, |(_, f, _)| f.params.first().map_or(false, |p| p.ty.name == "borrow"))
                }
                _ => false,
            })
    }

    /// Lane 543 (D1): the type under a `borrow T` scrutinee type when its class is Plain or Counted (a value the whole binder of a
    /// `match` arm keeps as a retained copy), else `None`.
    fn under_borrow(&self, st: &Option<Ty>) -> Option<Option<Ty>> {
        let t = st.as_ref().filter(|t| t.name == "borrow" && t.args.len() == 1)?;
        let inner = Some(Rc::new(t.args[0].clone()));
        matches!(class_of(&inner, &self.cx.hir), Class::Plain | Class::Counted).then_some(inner)
    }

    fn match_expr(&mut self, scrut: &'a Expr, arms: &'a [crate::parser::Arm]) -> Operand {
        let later_mark = self.later.len();
        self.later.push(Later::MatchArms(arms, self.scopes.len()));
        let sv = self.expr(scrut, false);
        self.later.truncate(later_mark);
        // An arm that binds a payload of an owned scrutinee name consumes the name (lane 038): the read is a move, as the
        // AST executor empties the name. A tag-only test (no binder, the lowering of `x is p` without one) only reads.
        let binds = arms.iter().any(|a| match &a.pat {
            Pat::Bind(_) => true,
            Pat::Variant { binds, .. } => binds.iter().any(|b| b != "_"),
            Pat::Wild | Pat::Lit(..) => false,
            Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
        });
        // A generated dispatch match that only lends its payloads (lane 035 S3) borrows the scrutinee instead.
        let borrowing = self.dispatch_borrows(arms);
        let sv = match sv {
            Operand::Copy(l) if binds && !borrowing && matches!(scrut.kind, ExprKind::Var(_)) && self.class(l).owned() => Operand::Move(l),
            o => o,
        };
        let st = self.ty.take();
        self.tick(1); // Bind of the hidden scrutinee
        // The scrutinee lives in a hidden local for the whole match, like `#matchN` in the AST interpreter. It has the
        // scrutinee's type and class, and a scope of its own, so every exit drops it (lane 194): an owned scrutinee is
        // followed by the verifier. A read of a name only aliases the name, which stays its owner.
        let alias = matches!(&sv, Operand::Copy(l) if self.class(*l).owned());
        self.push_scope();
        let s = self.bind_user("#match", st.clone());
        if alias {
            self.locals[s].class = Class::Borrow;
        }
        self.push(StmtKind::Assign(s, Rvalue::Use(sv)));
        let res = self.temp();
        let end = self.new_block();
        let mut targets = Vec::with_capacity(arms.len() + 1);
        let mut arm_blocks = Vec::with_capacity(arms.len());
        for arm in arms {
            let bb = self.new_block();
            let key = match &arm.pat {
                Pat::Variant { name, .. } => Some(name.clone()),
                _ => None,
            };
            targets.push((key, bb));
            arm_blocks.push(bb);
        }
        // A catch-all arm ends the list (`None` matches anything); otherwise the exhaustiveness check says the rest is
        // unreachable, and the list ends in a block that fails.
        let fail = if targets.iter().any(|(k, _)| k.is_none()) {
            None
        } else {
            let f = self.new_block();
            targets.push((None, f));
            Some(f)
        };
        let after = fail.unwrap_or(end);
        self.end_to(Terminator::Switch { scrut: s, arms: targets }, after);
        if fail.is_some() {
            self.end_to(Terminator::Unreachable, end);
        }
        let mut out_ty: Option<Option<Ty>> = None;
        let mut arm_records: Vec<(BlockId, usize, Option<Ty>)> = Vec::with_capacity(arms.len());
        for (ai, (arm, bb)) in arms.iter().zip(arm_blocks).enumerate() {
            self.cur = bb;
            self.line = arm.line as u32;
            self.push_scope();
            // The AST executor tests the arms in order, one operation each, up to the one that matches.
            self.tick(ai as u16 + 1);
            let mut bound = 0;
            match &arm.pat {
                Pat::Wild => {}
                Pat::Lit(..) => unreachable!("a literal pattern is lowered to `if` before this pass (lower.rs)"),
                Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
                Pat::Bind(b) => {
                    bound = 1;
                    // Lane 543 (D1): the whole binder of a match on `borrow T` is a retained copy of the value under the borrow: the
                    // type `T` and its class (Plain or Counted), dropped at the arm's end like a payload binder. A Counted copy is made
                    // by the builtin `own` (the identity in every engine, as `own(t)` in the source), not by a `Use`, which the verifier
                    // reads as a view of the scrutinee (`mir_verify::views`): the arm value is then no view, so a join of it with a
                    // payload binder that is dropped verifies. Any other type keeps the borrow-class binder.
                    let kept = self.under_borrow(&st);
                    let counted = kept.as_ref().is_some_and(|t| class_of(t, &self.cx.hir) == Class::Counted);
                    let l = self.bind_user(b, kept.unwrap_or_else(|| st.clone()));
                    let copy = if counted { Rvalue::Builtin { name: "own".into(), args: vec![Operand::Copy(s)], checked: true } } else { Rvalue::Use(Operand::Copy(s)) };
                    self.push(StmtKind::Assign(l, copy));
                }
                Pat::Variant { ty, name, binds } => {
                    let payload = syncx_payload_types(ty, name, &st, binds.len())
                        .unwrap_or_else(|| self.cx.hir.payload_types(ty, name, &st, binds.len()));
                    for (i, (b, pt)) in binds.iter().zip(payload).enumerate() {
                        if b != "_" {
                            bound += 1;
                            let l = self.bind_user(b, pt);
                            if borrowing {
                                self.locals[l].class = Class::Borrow;
                            }
                            self.push(StmtKind::Assign(l, Rvalue::Payload { of: s, idx: i }));
                        }
                    }
                }
            }
            let v = self.value(&arm.body);
            if self.may_view(&v) {
                let top = self.scopes.len() - 1;
                self.unlend_scopes(top);
            }
            let at = self.ty.take();
            out_ty = Some(match out_ty {
                None => at.clone(),
                Some(prev) => self.cx.hir.join(prev, at.clone()),
            });
            let arm_end = self.cur;
            let arm_stmt = self.blocks[arm_end].stmts.len();
            arm_records.push((arm_end, arm_stmt, at));
            self.push(StmtKind::Assign(res, Rvalue::Use(v)));
            let idx = self.scopes.len() - 1;
            self.drop_scope_at(idx);
            self.pop_scope();
            if bound > 0 {
                self.tick(1); // PopEnv of the arm's names
            }
            self.tick(1); // Jump to the end of the match
            self.end_to(Terminator::Goto(end), end);
        }
        self.cur = end;
        self.tick(1); // PopEnv of the hidden scrutinee
        let idx = self.scopes.len() - 1;
        self.drop_scope_at(idx);
        self.pop_scope();
        self.mixed_ty = None;
        let mut t = out_ty.flatten();
        let mut mixed_out = None;
        if t.is_none() && !arm_records.is_empty() {
            let mut acc: Option<Ty> = None;
            let mut ok = true;
            for (_, _, at) in &arm_records {
                let Some(ty) = at else {
                    ok = false;
                    break;
                };
                if ty.name == "Never" {
                    continue;
                }
                acc = Some(match acc {
                    None => if ty.name == "borrow" && ty.args.len() == 1 { Rc::new(ty.args[0].clone()) } else { ty.clone() },
                    Some(ref prev) => match self.unborrow_join(prev, ty) {
                        Some(j) => j,
                        None => {
                            ok = false;
                            break;
                        }
                    },
                });
            }
            if ok {
                if let Some(joined) = acc {
                    if class_of(&Some(joined.clone()), &self.cx.hir) == Class::Counted {
                        for (bb, stmt_idx, at) in arm_records {
                            if at.as_ref().is_some_and(|x| x.name == "borrow") {
                                if let StmtKind::Assign(_, Rvalue::Use(op)) = &self.blocks[bb].stmts[stmt_idx].kind {
                                    let op = op.clone();
                                    self.blocks[bb].stmts[stmt_idx].kind = StmtKind::Assign(res, Rvalue::Builtin { name: "own".into(), args: vec![op], checked: true });
                                }
                            }
                        }
                        t = Some(joined);
                    } else {
                        mixed_out = Some(joined);
                    }
                }
            }
        }
        let out = self.typed(t, Operand::Move(res));
        self.mixed_ty = mixed_out;
        out
    }

    fn select_expr(&mut self, arms: &'a [crate::parser::SelectArm]) -> Operand {
        let mut mir_arms = Vec::with_capacity(arms.len());
        let mut args = Vec::new();
        let has_default = arms.iter().any(|a| matches!(a.kind, SelectArmKind::Default));
        for arm in arms {
            self.line = arm.line as u32;
            let kind = match &arm.kind {
                SelectArmKind::Recv { chan, .. } => {
                    let ch = self.expr(chan, false);
                    let ch_ty = self.ty.take();
                    let bind_ty = ch_ty.and_then(|t| {
                        let s = strip(&t);
                        s.args.first().map(|el| Rc::new(el.clone()))
                    });
                    args.push(ch.clone());
                    MirSelectArmKind::Recv { chan: ch, bind_ty }
                }
                SelectArmKind::Send { chan, val } => {
                    let ch = self.expr(chan, false);
                    let _ = self.ty.take();
                    let v = self.mv(val);
                    let _ = self.ty.take();
                    args.push(ch.clone());
                    args.push(v.clone());
                    MirSelectArmKind::Send { chan: ch, val: v }
                }
                SelectArmKind::CtxDone { ctx, .. } => {
                    let cv = self.expr(ctx, false);
                    let _ = self.ty.take();
                    args.push(cv.clone());
                    MirSelectArmKind::CtxDone { ctx: cv }
                }
                SelectArmKind::After(ms) => {
                    let mv = self.expr(ms, false);
                    let _ = self.ty.take();
                    args.push(mv.clone());
                    MirSelectArmKind::After { ms: mv }
                }
                SelectArmKind::Default => MirSelectArmKind::Default,
            };
            mir_arms.push(MirSelectArm { kind, bind: None, line: arm.line });
        }
        let sel_idx = self.selects.len();
        self.tick(1);
        let dispatch_bb = self.new_block();
        let win_idx = if has_default {
            let d = self.temp();
            self.locals[d].ty = Some(self.cx.hir.named("Int"));
            self.locals[d].class = Class::Plain;
            self.push(StmtKind::Assign(d, Rvalue::Builtin { name: format!("__select_poll_{}", sel_idx), args, checked: true }));
            self.end_to(Terminator::Goto(dispatch_bb), dispatch_bb);
            d
        } else {
            let d = self.temp();
            self.locals[d].ty = Some(self.cx.hir.named("Int"));
            self.locals[d].class = Class::Plain;
            self.unlend_inflight();
            self.end_to(
                Terminator::Suspend { kind: SuspendKind::Select, dest: d, callee: format!("__select_{}", sel_idx), args, target: dispatch_bb },
                dispatch_bb,
            );
            d
        };

        let res = self.temp();
        let end = self.new_block();
        let mut arm_blocks = Vec::with_capacity(arms.len());
        for _ in arms {
            arm_blocks.push(self.new_block());
        }
        if arms.len() == 1 {
            self.end_to(Terminator::Goto(arm_blocks[0]), end);
        } else {
            for i in 0..arms.len() - 1 {
                let then_bb = arm_blocks[i];
                let els_bb = if i + 2 == arms.len() { arm_blocks[i + 1] } else { self.new_block() };
                let cond = self.assign(Rvalue::Bin { op: BinOp::Eq, ty: IntTy::Int, l: Operand::Copy(win_idx), r: Operand::Const(Const::Int(i as i64)), checked: false });
                self.end_to(Terminator::Branch { cond: Operand::Copy(cond), then: then_bb, els: els_bb }, els_bb);
            }
        }

        let mut out_ty: Option<Option<Ty>> = None;
        let mut arm_records: Vec<(BlockId, usize, Option<Ty>)> = Vec::with_capacity(arms.len());
        for (ai, (arm, bb)) in arms.iter().zip(arm_blocks).enumerate() {
            self.cur = bb;
            self.line = arm.line as u32;
            self.push_scope();
            let mut bound = 0usize;
            match &arm.kind {
                SelectArmKind::Recv { bind, .. } if bind != "_" => {
                    bound = 1;
                    let bty = match &mir_arms[ai].kind {
                        MirSelectArmKind::Recv { bind_ty, .. } => bind_ty.clone(),
                        _ => None,
                    };
                    let l = self.bind_user(bind, bty);
                    mir_arms[ai].bind = Some(l);
                    self.push(StmtKind::Assign(l, Rvalue::Builtin { name: format!("__select_take_{}_{}", sel_idx, ai), args: Vec::new(), checked: true }));
                }
                SelectArmKind::CtxDone { bind, .. } if bind != "_" => {
                    bound = 1;
                    let bty = Some(local_type("CtxErr", Vec::new()));
                    let l = self.bind_user(bind, bty);
                    mir_arms[ai].bind = Some(l);
                    self.push(StmtKind::Assign(l, Rvalue::Builtin { name: format!("__select_take_{}_{}", sel_idx, ai), args: Vec::new(), checked: true }));
                }
                _ => {}
            }
            let v = self.value(&arm.body);
            if self.may_view(&v) {
                let top = self.scopes.len() - 1;
                self.unlend_scopes(top);
            }
            let at = self.ty.take();
            out_ty = Some(match out_ty {
                None => at.clone(),
                Some(prev) => self.cx.hir.join(prev, at.clone()),
            });
            let arm_end = self.cur;
            let arm_stmt = self.blocks[arm_end].stmts.len();
            arm_records.push((arm_end, arm_stmt, at));
            self.push(StmtKind::Assign(res, Rvalue::Use(v)));
            let idx = self.scopes.len() - 1;
            self.drop_scope_at(idx);
            self.pop_scope();
            if bound > 0 {
                self.tick(1);
            }
            self.tick(1);
            self.end_to(Terminator::Goto(end), end);
        }
        self.selects.push(MirSelectSpec { arms: mir_arms, has_default, line: arms.first().map_or(0, |a| a.line) });
        self.cur = end;
        let t = out_ty.flatten();
        let _ = arm_records;
        self.typed(t, Operand::Move(res))
    }

    /// A name passed as a string (an overflow policy or a race branch), else an ordinary expression.
    fn name_or_expr(&mut self, e: &'a Expr) -> Operand {
        match &e.kind {
            ExprKind::Var(n) => {
                self.tick(1);
                Operand::Const(Const::Str(n.clone()))
            }
            _ => self.expr(e, false),
        }
    }

    fn call(&mut self, name: &str, args: &'a [Expr], line: usize, key: usize) -> Operand {
        let cx = self.cx;
        let user = cx.hir.fns.get(name);
        let is_builtin = user.is_none() && crate::checker::is_builtin_name(name);
        if is_builtin {
            // Lane 342 (D1): the Classified wrapper is erased; `classify(x)` and `__cls_unwrap(c)` are the operand itself, so the
            // MIR has no call and no builtin for either. The tick is the one the interpreter spends on the builtin.
            if matches!(name, "classify" | "__cls_unwrap") && args.len() == 1 {
                let a = self.expr(&args[0], false);
                self.tick(1);
                return a;
            }
            if name == "channel" && args.len() == 2 {
                let a0 = self.expr(&args[0], false);
                let a1 = self.name_or_expr(&args[1]);
                self.tick(1);
                let r = Operand::Move(self.assign(Rvalue::Builtin { name: name.into(), args: vec![a0, a1], checked: true }));
                let t = cx.hir.channel();
                return self.typed(Some(t), r);
            }
            if name == "race" {
                let a: Vec<Operand> = args.iter().map(|a| self.name_or_expr(a)).collect();
                self.tick(1);
                let r = self.suspend(SuspendKind::Race, name, a);
                return self.typed(None, r);
            }
            if name == "retry" {
                // `retry(f)` runs `f` once (R-SND-5).
                if let Some(Expr { kind: ExprKind::Var(f), .. }) = args.first() {
                    self.tick(1);
                    let r = self.call_user_or_builtin(f, Vec::new(), false);
                    let t = cx.hir.fns.get(f.as_str()).map(|(_, fd, cell)| cx.hir.ret_of(cell, fd));
                    return self.typed(t, r);
                }
                let r = self.assign(Rvalue::Invalid("retry of something other than a function name".into()));
                return self.typed(None, Operand::Move(r));
            }
            if let Some(bi) = crate::interp::mutator_buffer(name) {
                let mut a = Vec::new();
                // Lane 534 (D2): every argument but the in-place buffer is a position the checker lends; the views are cleared after the statement.
                let mut lent_temps: Vec<LocalId> = Vec::new();
                let mark = self.pending_temps.len();
                for (i, x) in args.iter().enumerate() {
                    if i != bi {
                        let later_mark = self.later.len();
                        let later_scope = self.scopes.len();
                        if i + 1 < args.len() {
                            self.later.push(Later::ExprSlice(&args[i + 1..], later_scope));
                        }
                        let o = self.expr(x, false);
                        self.later.truncate(later_mark);
                        let arg = match self.lent_root(&o) {
                            Some(ty) if args[i + 1..].iter().any(|y| may_change_root(cx, y)) => {
                                let (v, t) = self.lend_view(o, ty);
                                lent_temps.push(t);
                                v
                            }
                            _ => self.pin_late(x, o, args[i + 1..].iter(), false),
                        };
                        self.push_pending_temp(&arg);
                        a.push(arg);
                    }
                }
                self.pending_temps.truncate(mark);
                let (var_local, vec_path) = match args.get(bi).and_then(crate::parser::field_path) {
                    Some((var, path)) => (self.lookup(&var), path),
                    None => (None, Vec::new()),
                };
                let t = if name == "vec_pop" {
                    var_local
                        .and_then(|l| {
                            let mut cur = self.locals[l].ty.clone();
                            for seg in &vec_path {
                                cur = cx.hir.field_ty(&cur, seg);
                            }
                            cur
                        })
                        .and_then(|vt| {
                            let s = strip(&vt);
                            matches!(s.name.as_str(), "Vec" | "Slice").then(|| s.args.first().filter(|a| a.name != crate::mir_hir::HOLE)).flatten().cloned()
                        })
                        .map(|elem| Rc::new(crate::parser::Type { name: "Option".into(), args: vec![elem], source: None, region: None }))
                        .or_else(|| cx.hir.builtin_ret(name, None))
                } else {
                    cx.hir.builtin_ret(name, None)
                };
                let mut result = None;
                if let Some(l) = var_local {
                    if let Some(sk) = suspend_kind(name).filter(|_| vec_path.is_empty()) {
                        let mut full_args = Vec::with_capacity(args.len());
                        let mut it = a.into_iter();
                        for i in 0..args.len() {
                            if i == bi {
                                full_args.push(Operand::Copy(l));
                            } else if let Some(op) = it.next() {
                                full_args.push(op);
                            }
                        }
                        self.tick(1);
                        result = Some(self.suspend(sk, name, full_args));
                    } else {
                        let dest = self.temp();
                        self.tick(1);
                        let checked = !match (name, a.as_slice()) {
                            ("bytes_set", [idx, _]) => vec_path.is_empty() && self.split_bounds(BoundsOp::Set, Operand::Copy(l), idx, None),
                            ("bytes_put_be", [idx, w @ Operand::Const(Const::Int(nw)), _]) if vec_path.is_empty() && (1..=8).contains(nw) => {
                                self.split_bounds(BoundsOp::Set, Operand::Copy(l), idx, Some(w))
                            }
                            _ => false,
                        };
                        self.push(StmtKind::Mutate { dest, local: l, path: vec_path, name: name.into(), args: a, checked });
                        result = Some(Operand::Move(dest));
                    }
                }
                let r = result.unwrap_or_else(|| Operand::Move(self.assign(Rvalue::Invalid(format!("`{}` on a buffer that is not a variable", name)))));
                for l in lent_temps {
                    self.push(StmtKind::Assign(l, Rvalue::Use(Operand::Const(Const::Unit))));
                }
                return self.typed(t, r);
            }
        }
        // `raw_line` only reads its argument (R-OUT-1, B-1276), so a named local given to it is lent, as for `eprint`.
        let reads_only = is_builtin
            && (matches!(name, "print" | "eprint" | "raw_line" | "__bench" | "__unit" | "log" | "net_call" | "disk_write" | "decode")
                || name.starts_with("__rt_ctx_")
                || name.starts_with("__rt_drain_")
                || crate::checker::is_bytes_builtin(name)
                || crate::checker::is_vec_builtin(name)
                || crate::checker::is_host_builtin(name));
        let syncx_borrow_arg0 = is_builtin
            && matches!(
                name,
                "__syncx_vault_take"
                    | "__syncx_vault_put"
                    | "__syncx_vault_wait_chan"
                    | "__syncx_guard_make"
                    | "__syncx_guard_get"
                    | "__syncx_guard_set"
                    | "__syncx_rcu_load"
                    | "__syncx_rcu_snap"
                    | "__syncx_rcu_sub"
                    | "__syncx_rcu_publish"
                    | "__syncx_rcu_seq"
                    | "__syncx_rcu_seen_seq"
                    | "__syncx_rcu_mark_seen"
                    | "__syncx_rcu_wait_chan"
                    | "__syncx_oneshot_try_recv"
                    | "__syncx_oneshot_wait_chan"
                    | "__syncx_once_get"
                    | "__syncx_once_start"
                    | "__syncx_once_wait_chan"
                    | "__syncx_bcast_sub"
                    | "__syncx_bcast_send"
                    | "__syncx_bcast_close"
                    | "__syncx_bcast_try_recv"
                    | "__syncx_bcast_wait_chan"
                    | "__syncx_pool_acquire"
                    | "__syncx_pool_wait_chan"
                    | "__syncx_lease_get"
                    | "__syncx_sf_enter_int"
                    | "__syncx_sf_enter_bytes"
                    | "__syncx_sf_forget_int"
                    | "__syncx_sf_forget_bytes"
                    | "__syncx_eg_new"
                    | "__syncx_eg_ctx"
                    | "__syncx_eg_checkout"
                    | "__syncx_eg_sem_chan"
                    | "__syncx_eg_wait_chan"
                    | "__syncx_eg_wait"
            );
        let mut a: Vec<Option<Operand>> = Vec::with_capacity(args.len());
        let mut first = None;
        let mut second = None;
        let mut third = None;
        // Lane 446: the Borrow-class temps of lent owned locals; cleared after the call so they hold no second reference to the buffer.
        let mut lent_temps: Vec<LocalId> = Vec::new();
        // Lane 889 (C3, B-1895): the Counted pin temps of this call (`pin_late`), dropped after the call returns (no tick: the drop is not an AST operation).
        let mut pins: Vec<LocalId> = Vec::new();
        // Lane 895 (B-1881): a tail call never lends (it reverts the lent temporaries instead); `lent_here` are the arguments lent by this call.
        let tail_site = user.is_some() && self.tail.contains(&key);
        let mut lent_here: Vec<(usize, LocalId)> = Vec::new();
        // A `var` argument is taken after every other argument is evaluated, so a pure read of the same buffer in a
        // later argument sees it (R-VAR-4, lane 126).
        let mut taken: Vec<(usize, usize)> = Vec::new();
        let mark = self.pending_temps.len();
        for (i, x) in args.iter().enumerate() {
            let (borrowed_param, var_param) = match user {
                Some((_, f, _)) => match f.params.get(i) {
                    Some(p) => (p.ty.name == "borrow", p.ty.name == "var"),
                    None => (false, false),
                },
                None => (false, false),
            };
            // The channel of `send`, `recv` and `try_recv`, and the handle of `cancel`, is only read (R-CHN-3): a receiver end stays its owner's.
            let channel_arg = i == 0 && is_builtin && matches!(name, "send" | "__cls_audit_send" | "recv" | "try_recv" | "cancel");
            let borrowed = reads_only || borrowed_param || channel_arg || (i == 0 && syncx_borrow_arg0);
            // Lane 534 (D2): the positions the checker lends to a view: a user function's `borrow` parameter, and a bytes or host builtin's argument.
            let lent_pos = borrowed_param || (is_builtin && (crate::checker::is_bytes_builtin(name) || crate::checker::is_host_builtin(name)));
            let var_local = match (var_param, &x.kind) {
                (true, ExprKind::Var(n)) => self.lookup(n),
                _ => None,
            };
            if let Some(l) = var_local {
                taken.push((i, l));
                a.push(None);
                if i == 0 {
                    first = self.locals[l].ty.clone();
                }
                continue;
            }
            if var_param && matches!(x.kind, ExprKind::Var(_)) {
                let o = self.expr(x, false);
                self.push_pending_temp(&o);
                a.push(Some(o));
            } else if borrowed {
                let later_mark = self.later.len();
                let later_scope = self.scopes.len();
                if i + 1 < args.len() {
                    self.later.push(Later::ExprSlice(&args[i + 1..], later_scope));
                }
                let o = self.expr(x, false);
                self.later.truncate(later_mark);
                // B-1298 (lane 512): a `var` parameter of the caller is a Borrow-class local, so the arm below does not see it (`var_content`).
                let var_content = self.var_content(&o);
                // B-908: a call among the later arguments may change a local that this argument only names, and the
                // Call reads its operands after all of them ran. Plain and counted locals are copied into a temp now.
                let arg = match o {
                    Operand::Copy(l) if var_content.is_some() && args[i + 1..].iter().any(|x| has_call(cx, x)) => {
                        let (ty, class) = var_content.expect("checked");
                        let t = self.assign(Rvalue::Use(Operand::Copy(l)));
                        self.locals[t].ty = Some(ty);
                        self.locals[t].class = class;
                        Operand::Copy(t)
                    }
                    // Lane 552 (D1): a late-typed local (class Unknown, no type) is copied like a Counted one.
                    // Lane 889 (C4, B-1961): a late-typed local is copied only when a later argument may write it (`may_write`), not for any call.
                    Operand::Copy(l) if self.locals[l].user && ((matches!(self.locals[l].class, Class::Plain | Class::Counted) && args[i + 1..].iter().any(|x| has_call(cx, x))) || (self.locals[l].class == Class::Unknown && self.locals[l].ty.is_none() && matches!(&x.kind, ExprKind::Var(n) if args[i + 1..].iter().any(|y| may_write(cx, y, n))))) => {
                        let (ty, class) = (self.locals[l].ty.clone(), self.locals[l].class);
                        let t = self.assign(Rvalue::Use(Operand::Copy(l)));
                        self.locals[t].ty = ty;
                        self.locals[t].class = class;
                        Operand::Copy(t)
                    }
                    // Lane 446 (B-909), lane 534 (D1, D2, D3): an owned root (a local, or a `var` parameter that holds an owned value) lent to a
                    // `borrow` parameter or to a bytes or host builtin is copied into a Borrow-class temp when a later argument can run code or change
                    // a buffer, so the verifier sees the lend begin before that argument (a view of the root, R-VAR-4).
                    o if lent_pos && self.lent_root(&o).is_some() && args[i + 1..].iter().any(|x| may_change_root(cx, x)) => {
                        let ty = self.lent_root(&o).expect("checked");
                        let (v, t) = self.lend_view(o, ty);
                        lent_temps.push(t);
                        v
                    }
                    o => o,
                };
                // Lane 895 (B-1881): a join or block value passed to a `borrow` parameter whose result borrows that parameter is lent (a copy
                // into the call, one drop at the early points). `owner_fed` keeps it to an owned temporary; a flag or an escape is left to `unlend`.
                if self.cx.lend && !tail_site {
                    if let (Operand::Move(t), Some((_, f, _))) = (&arg, user) {
                        let t = *t;
                        let views = f.params.get(i).is_some_and(|p| p.ty.name == "borrow" && f.ret.as_ref().is_some_and(|r| r.name == "borrow" && r.source.as_deref() == Some(p.name.as_str())));
                        if views && self.owner_fed(t, 0) {
                            self.lend(t, i);
                            lent_here.push((i, t));
                        }
                    }
                }
                self.push_pending_temp(&arg);
                a.push(Some(arg));
            } else {
                // Lane 527 (D1): a later argument that may write the local this one names is read first.
                let later_mark = self.later.len();
                let later_scope = self.scopes.len();
                if i + 1 < args.len() {
                    self.later.push(Later::ExprSlice(&args[i + 1..], later_scope));
                }
                let o = self.mv(x);
                self.later.truncate(later_mark);
                // Lane 889 (C2, B-1839): every `var` argument of the call is taken after all the arguments are read (`taken` below), so a read
                // of a local that one of them names is copied where it stands, whether the `var` argument comes before or after it.
                let taken_here = matches!(&x.kind, ExprKind::Var(n) if args.iter().enumerate().any(|(j, y)| {
                    j != i && matches!(&y.kind, ExprKind::Var(m) if m == n) && user.is_some_and(|(_, f, _)| f.params.get(j).is_some_and(|p| p.ty.name == "var"))
                }));
                let p = self.pin_late(x, o, args[i + 1..].iter(), taken_here);
                if let Operand::Copy(t) = p {
                    if !self.locals[t].user && self.locals[t].class == Class::Counted {
                        pins.push(t);
                        self.pending_temps.push(PendingTemp {
                            local: t,
                            tries: self.tries.len(),
                            scope: self.scopes.len(),
                        });
                    }
                }
                self.push_pending_temp(&p);
                a.push(Some(p));
            }
            if i == 0 {
                first = self.ty.take();
            } else if i == 1 {
                second = self.ty.take();
            } else if i == 2 {
                third = self.ty.take();
            }
        }
        self.pending_temps.truncate(mark);
        for (i, l) in taken {
            // B-2107: the AST engine charges `Op::TakeVar` after every argument, so the tick is paid where the take runs.
            self.tick(1);
            a[i] = Some(Operand::Move(self.assign(Rvalue::TakeVar(l))));
        }
        let mut a: Vec<Operand> = a.into_iter().map(|o| o.expect("every argument is filled")).collect();
        if is_builtin && name.starts_with("bytes_") && args.len() >= 2 {
            if let (ExprKind::Var(buf), ExprKind::Var(i)) = (&args[0].kind, &args[1].kind) {
                if self.loop_vars.iter().any(|v| *v == i.as_str()) {
                    self.facts.ranges.push(RangeFact::ByteIndex { line, buf: buf.clone(), index: i.clone() });
                }
            }
        }
        self.tick(1);
        let t = match user {
            Some((i, f, cell)) => {
                self.facts.callees.push(*i);
                Some(cx.hir.ret_of(cell, f))
            }
            None => match name {
                "vec_fill" => second
                    .map(|et| Rc::new(crate::parser::Type { name: "Vec".into(), args: vec![(*et).clone()], source: None, region: None }))
                    .or_else(|| cx.hir.builtin_ret(name, first)),
                "__arvec_fill_in" => third
                    .map(|et| Rc::new(crate::parser::Type { name: "Vec".into(), args: vec![(*et).clone()], source: None, region: None }))
                    .or_else(|| cx.hir.builtin_ret(name, first)),
                "slice" => first
                    .as_ref()
                    .filter(|t| strip(t).name == "Vec")
                    .map(|t| Rc::new(crate::parser::Type { name: "borrow".into(), args: vec![strip(t).clone()], source: None, region: None }))
                    .or_else(|| cx.hir.builtin_ret(name, first)),
                _ => local_builtin_ret(&cx.hir, name, first.clone(), second)
                    .or_else(|| cx.hir.builtin_ret(name, first)),
            },
        };
        let tail = user.is_some() && self.tail.contains(&key);
        if tail {
            self.unlend_scopes(0);
        }
        // Lane 895: the lent arguments are passed as copies, and the call is recorded so `unlend` can restore the move. A lent argument that a
        // later argument reverted is not in `self.lent` any more and keeps its move.
        let call_bb = self.cur;
        for (i, t) in lent_here {
            if let Some(rec) = self.lent.iter_mut().find(|r| r.local == t) {
                rec.call = call_bb;
                rec.pre_drops = self
                    .blocks
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| b.stmts.iter().any(|s| s.kind == StmtKind::Drop(t)))
                    .map(|(bi, _)| bi)
                    .collect();
                a[i] = Operand::Copy(t);
            }
        }
        let r = self.call_user_or_builtin(name, a, tail);
        // Lane 889 (C3, B-1895): a pin temp is dropped once the call that read it has returned, on the normal path.
        // B-2143: emit the pin drops in the post-call block even on a tail call so `cgen_mir::post_call_drops` releases them before jumping.
        for t in pins {
            let line = self.line;
            self.blocks[self.cur].stmts.push(Stmt { kind: StmtKind::Drop(t), line, ticks: 0 });
        }
        // A Borrow-class local is never dropped: the executor would keep the buffer shared, and the next write to it copies all of it.
        if !tail {
            for l in lent_temps {
                self.push(StmtKind::Assign(l, Rvalue::Use(Operand::Const(Const::Unit))));
            }
        }
        self.typed(t, r)
    }

    fn call_user_or_builtin(&mut self, name: &str, args: Vec<Operand>, tail: bool) -> Operand {
        if self.cx.is_user(name) || !crate::checker::is_builtin_name(name) {
            let dest = self.temp();
            let next = self.new_block();
            self.end_to(Terminator::Call { dest, callee: name.to_string(), args, target: next, tail }, next);
            return Operand::Move(dest);
        }
        match suspend_kind(name) {
            Some(k) => self.suspend(k, name, args),
            None => {
                let split = match (name, args.as_slice()) {
                    ("bytes_get", [b, i]) => self.split_bounds(BoundsOp::Get, as_copy(b), i, None),
                    ("bytes_get_i8", [b, i]) => self.split_bounds(BoundsOp::Get, as_copy(b), i, Some(&Operand::Const(Const::Int(1)))),
                    ("bytes_get_u16", [b, i]) => self.split_bounds(BoundsOp::Get, as_copy(b), i, Some(&Operand::Const(Const::Int(2)))),
                    ("bytes_get_u32", [b, i]) => self.split_bounds(BoundsOp::Get, as_copy(b), i, Some(&Operand::Const(Const::Int(4)))),
                    ("bytes_get_u64", [b, i]) => self.split_bounds(BoundsOp::Get, as_copy(b), i, Some(&Operand::Const(Const::Int(8)))),
                    ("bytes_get_be", [b, i, w @ Operand::Const(Const::Int(nw))]) if (1..=8).contains(nw) => {
                        self.split_bounds(BoundsOp::Get, as_copy(b), i, Some(w))
                    }
                    ("slice", [b, off, n]) if !self.is_vec_operand(b) => self.split_bounds(BoundsOp::Slice, as_copy(b), off, Some(n)),
                    _ => false,
                };
                let checked = !split && !matches!(name, "wrapping_add" | "wrapping_sub" | "wrapping_mul");
                Operand::Move(self.assign(Rvalue::Builtin { name: name.to_string(), args, checked }))
            }
        }
    }

    fn is_vec_operand(&self, o: &Operand) -> bool {
        match o {
            Operand::Copy(l) | Operand::Move(l) => self.locals[*l].ty.as_ref().is_some_and(|t| matches!(strip(t).name.as_str(), "Vec" | "Slice")),
            Operand::Const(_) => false,
        }
    }

    /// Emits the `Check(Overflow)` of an arithmetic operation on integers (it takes the pending ticks of the operation,
    /// so a failing check spends what the failing operation spent). Returns false, emitting nothing, when an operand is
    /// known not to be an integer (a Float): the operation then keeps its own behaviour.
    fn split_overflow(&mut self, op: BinOp, ty: IntTy, l: &Operand, r: Option<&Operand>) -> bool {
        if !self.int_operand(l) || !r.map_or(true, |r| self.int_operand(r)) {
            return false;
        }
        let c = Check::Overflow { op, ty, l: as_copy(l), r: r.map(as_copy) };
        self.push(StmtKind::Check(c));
        true
    }

    fn split_bounds(&mut self, op: BoundsOp, buf: Operand, idx: &Operand, n: Option<&Operand>) -> bool {
        if matches!(buf, Operand::Const(_)) || !self.int_operand(idx) || !n.map_or(true, |n| self.int_operand(n)) {
            return false;
        }
        self.push(StmtKind::Check(Check::Bounds { op, buf, idx: as_copy(idx), n: n.map(as_copy) }));
        true
    }

    fn record_loop_bounds(&mut self, cond: &'a Expr, line: usize) {
        match &cond.kind {
            ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
                self.record_loop_bounds(lhs, line);
                self.record_loop_bounds(rhs, line);
            }
            ExprKind::Binary { op: BinOp::Lt | BinOp::Le, lhs, rhs, .. } => {
                if let ExprKind::Var(v) = &lhs.kind {
                    self.facts.ranges.push(RangeFact::LoopBound { line, var: v.clone(), bound: mir_hir::render(rhs) });
                    self.loop_vars.push(v.as_str());
                }
            }
            ExprKind::Binary { op: BinOp::Gt | BinOp::Ge, lhs, rhs, .. } => {
                if let ExprKind::Var(v) = &rhs.kind {
                    self.facts.ranges.push(RangeFact::LoopBound { line, var: v.clone(), bound: mir_hir::render(lhs) });
                    self.loop_vars.push(v.as_str());
                }
            }
            _ => {}
        }
    }

    /// Whether the operand may be an integer: not a non-integer constant and not a local the facts typed otherwise.
    fn int_operand(&self, o: &Operand) -> bool {
        match o {
            Operand::Const(c) => matches!(c, Const::Int(_)),
            Operand::Copy(l) | Operand::Move(l) => self.locals[*l].ty.as_ref().map_or(true, |t| crate::mir_verify::is_int_type(&t.name)),
        }
    }

    /// Reverts only in-flight lent call arguments whose `Call` terminator has not been emitted yet (`rec.call == usize::MAX`).
    /// Already-called lent temporaries (e.g. `s03`: a view kept across a suspension) remain lent and are dropped at scope exit
    /// (and freed by the state machine's cancel drop table on cancellation).
    fn unlend_inflight(&mut self) {
        let inflight: Vec<LocalId> = self.lent.iter().filter(|r| r.call == usize::MAX).map(|r| r.local).collect();
        for t in inflight {
            self.unlend(t);
        }
    }

    fn suspend(&mut self, kind: SuspendKind, callee: &str, args: Vec<Operand>) -> Operand {
        self.unlend_inflight();
        let dest = self.temp();
        let next = self.new_block();
        self.end_to(Terminator::Suspend { kind, dest, callee: callee.to_string(), args, target: next }, next);
        Operand::Move(dest)
    }
}

/// An operand read as a copy: a check reads the same operands as the operation after it, and must not empty a local.
fn as_copy(o: &Operand) -> Operand {
    match o {
        Operand::Move(l) => Operand::Copy(*l),
        o => o.clone(),
    }
}

/// Lane 502 (D1): the class every tail of a `let` value must have for `FnLower::call_field_tails`.
#[derive(Clone, Copy)]
enum Tails {
    /// Lane 490: a field (through fields) of a call result: of a call of a user function (`Try` of one included); lane 502: or of a
    /// block, `if`, `match`, `arena` or `with` whose every tail is `Call`, or the bare name of a block-local `let` of this class.
    CallField,
    /// Lane 490: the bare name of a `call_owned` local bound outside the value.
    Name,
    /// Lane 443 (D2), lane 502: a field (through fields) of a name bound in this function outside the value (a place, not a call result).
    PlaceField,
    /// Lane 502: the base of a `CallField`: a call of a user function (`Try` of one included) or a field of a call result, never a name.
    Call,
    /// B-2165: every tail is either a `CallField` or a `PlaceField` (mixed owned/lent field arms, `r?.buf` beside `x0.buf`).
    MixedField,
}

/// Lane 885: what a name bound on the way to a tail is, for `FnLower::call_field_tails`.
#[derive(Clone, Copy, PartialEq)]
enum Bind {
    Plain,
    /// B-1800: a block-local call-result binding (`let f = mkn(1);`, `let g = f;`).
    Call,
    /// A block-local call-result field binding (lane 502 D1 d).
    Owner,
    /// B-1800: a block-local binding initialized from an outer `call_owned` local (`let m = n0;`).
    OuterCopy,
    /// B-2224: a block-local `PlaceField` borrow (`let y = h.n;` or a copy of one).
    PlaceBorrow,
    /// A block-local copy of a place or of a `borrow` call result: a field of it is a field of a place.
    Alias,
}

/// B-1800 / Lane 490: whether `e` mentions the variable `n` (ignoring arms/blocks that rebind `n`).
fn expr_mentions(e: &Expr, n: &str) -> bool {
    let any = |v: &[Expr]| v.iter().any(|a| expr_mentions(a, n));
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => false,
        ExprKind::Var(v) => v == n,
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => any(args),
        ExprKind::VecLit(elems) => any(elems),
        ExprKind::Binary { lhs, rhs, .. } => expr_mentions(lhs, n) || expr_mentions(rhs, n),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => expr_mentions(x, n),
        ExprKind::Field { base, .. } => expr_mentions(base, n),
        ExprKind::Index { base, index } => expr_mentions(base, n) || expr_mentions(index, n),
        ExprKind::If { cond, then, els } => expr_mentions(cond, n) || block_mentions_from(then, 0, n) || els.as_ref().is_some_and(|b| block_mentions_from(b, 0, n)),
        ExprKind::Block(b) | ExprKind::TryBlock(b) => block_mentions_from(b, 0, n),
        ExprKind::With { name, value, body, .. } => expr_mentions(value, n) || (name != n && block_mentions_from(body, 0, n)),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, f)| expr_mentions(f, n)),
        ExprKind::Arena { name, budget, block } => budget.as_ref().is_some_and(|b| expr_mentions(b, n)) || (name != n && block_mentions_from(block, 0, n)),
        ExprKind::Decode { arg, .. } => expr_mentions(arg, n),
        ExprKind::Method { recv, args, .. } => expr_mentions(recv, n) || any(args),
        // An arm whose pattern binds the name reads its binder, not the outer local (Opus validator 490o BLOCKING 2).
        ExprKind::Match { scrut, arms } => {
            expr_mentions(scrut, n)
                || arms.iter().any(|a| {
                    let mut b = Vec::new();
                    pat_names(&a.pat, &mut b);
                    !b.contains(&n) && expr_mentions(&a.body, n)
                })
        }
        ExprKind::Select { arms, .. } => arms.iter().any(|a| {
            let hdr = match &a.kind {
                SelectArmKind::Recv { chan, .. } | SelectArmKind::CtxDone { ctx: chan, .. } | SelectArmKind::After(chan) => expr_mentions(chan, n),
                SelectArmKind::Send { chan, val } => expr_mentions(chan, n) || expr_mentions(val, n),
                SelectArmKind::Default => false,
            };
            hdr || (a.kind.bind() != Some(n) && expr_mentions(&a.body, n))
        }),
        ExprKind::Is { scrut, .. } => expr_mentions(scrut, n),
    }
}

/// `n` is named in the statements of `b` from index `i` on, or in its tail.
fn block_mentions_from(b: &AstBlock, i: usize, n: &str) -> bool {
    for s in b.stmts.iter().skip(i) {
        let (named, rebinds) = match s {
            AstStmt::Let { name, value, .. } | AstStmt::Var { name, value, .. } => (expr_mentions(value, n), name == n),
            AstStmt::LetPair { tx, rx, value, .. } => (expr_mentions(value, n), tx == n || rx == n),
            AstStmt::LetFields { fields, value, .. } => (expr_mentions(value, n), fields.iter().any(|f| f == n)),
            AstStmt::Expr(e) | AstStmt::Discard(e) | AstStmt::Return(e, _) => (expr_mentions(e, n), false),
            AstStmt::Assign { base, value, .. } | AstStmt::SetVar { name: base, value, .. } => (base == n || expr_mentions(value, n), false),
            AstStmt::IndexAssign { base, index, value, .. } => (base == n || expr_mentions(index, n) || expr_mentions(value, n), false),
            AstStmt::While { cond, body, .. } => (expr_mentions(cond, n) || block_mentions_from(body, 0, n), false),
            AstStmt::Break(_) | AstStmt::Continue(_) => (false, false),
        };
        if named {
            return true;
        }
        if rebinds {
            return false;
        }
    }
    b.tail.as_ref().is_some_and(|t| expr_mentions(t, n))
}

/// Lane 490: the names a `match` pattern binds.
fn pat_names<'p>(p: &'p Pat, out: &mut Vec<&'p str>) {
    match p {
        Pat::Wild | Pat::Lit(..) => {}
        Pat::Bind(b) => out.push(b),
        Pat::Variant { binds, .. } => out.extend(binds.iter().map(|b| b.as_str())),
        Pat::Or(ps) | Pat::Nest { subs: ps, .. } => ps.iter().for_each(|q| pat_names(q, out)),
    }
}

#[cfg(test)]
mod b692_tests {
    fn check_mir_parity(src: &str) {
        let (prog, _) = crate::front_end(src).unwrap_or_else(|d| panic!("front end rejected: {:?}", d));
        let rep = crate::checker::check(&prog);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let (base, stats) = super::lower(&prog, &rep.inferred);
        assert!(stats.unsupported.is_empty(), "unsupported: {:?}", stats.unsupported);
        assert_eq!(crate::mir_verify::verify(&base), Vec::<String>::new());
        let mut opt = base.clone();
        crate::mir_opt::optimize(&mut opt);
        assert_eq!(crate::mir_verify::verify(&opt), Vec::<String>::new());
        let ast = crate::interp::run(&prog);
        let mir0 = crate::interp::run_mir(&prog, &base, None, Vec::new());
        let mir1 = crate::interp::run_mir(&prog, &opt, None, Vec::new());
        assert_eq!(mir0.trace, ast.trace, "MIR-O0 trace");
        assert_eq!(mir0.error, ast.error, "MIR-O0 error");
        assert_eq!(mir0.ops, ast.ops, "MIR-O0 ops");
        assert_eq!(mir1.trace, ast.trace, "MIR-O1 trace");
        assert_eq!(mir1.error, ast.error, "MIR-O1 error");
        assert_eq!(mir1.ops, ast.ops, "MIR-O1 ops");
    }

    #[test]
    fn vec_lit_index_and_index_assign_lower_verify_and_agree() {
        check_mir_parity("pub fn main() { var v = [1, 2]; v[0] = 5; print(v[0], v[1]); }");
    }

    #[test]
    fn vec_builtins_and_slice_lower_verify_and_agree() {
        check_mir_parity(
            "fn sum(x: borrow Vec[Int]): Int { x[0] + x[1] }\n\
             pub fn main() {\n\
               var v: Vec[Int] = vec_new();\n\
               vec_push(v, 10);\n\
               vec_push(v, 20);\n\
               vec_push(v, 30);\n\
               vec_swap(v, 0, 2);\n\
               print(vec_len(v), sum(slice(v, 0, 2)));\n\
               match vec_pop(v) { Some(x) => print(x), None => print(-1) }\n\
               vec_clear(v);\n\
               print(vec_len(v));\n\
               var w = vec_fill(3, 7);\n\
               w[1] = 9;\n\
               print(w[0], w[1], w[2]);\n\
             }",
        );
    }

    #[test]
    fn vec_field_path_index_assign_and_oob_agree() {
        check_mir_parity(
            "struct Cell { f: Int, g: Int }\n\
             pub fn main() {\n\
               var v = [Cell { f: 1, g: 2 }, Cell { f: 3, g: 4 }];\n\
               v[1].f = 99;\n\
               print(v[0].f, v[1].f, v[1].g);\n\
               print(v[5].f);\n\
             }",
        );
    }
}
