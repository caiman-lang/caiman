//! The MIR interpreter (lane 017): runs a `MirProgram` on the AST interpreter's scheduler.
//!
//! This file is a child module of `interp` (declared there with `#[path]`), so it uses the scheduler, the channels, the
//! builtins and the value type as they are: only the instruction executor differs. That is the point of the
//! differential test (every corpus program must print the same trace through either executor): the two share
//! everything except lowering and execution of the code. The MIR is flattened here into one instruction vector per
//! function; a frame's `env` holds the locals (indexed by `LocalId`) and its `stack` carries call arguments and the
//! result of a call from the callee back to the caller's `Recv`.

use super::*;
use crate::mir::{BoundsOp, Check, Const, MirProgram, Operand, Rvalue, StmtKind, SuspendKind, Terminator};

pub(super) enum FOp {
    S(StmtKind),
    /// Clears the unnamed `Borrow`-class copies (`block_clears`) that are dead where their block begins (lane 890, B-1583): a copy
    /// the lowering made before a later argument, when that argument leaves the call by `continue` or `break`, is never cleared on that
    /// edge, and it would share the owner's buffer for the next write. Costs no operation.
    Clear(Vec<usize>),
    Push(Operand),
    Goto(usize),
    Branch { cond: Operand, then: usize, els: usize },
    Switch { scrut: usize, arms: Vec<(Option<String>, usize)> },
    Ret(Operand),
    /// Pops `argc` operands and calls. A user callee pushes a frame (the caller resumes at the next op, a `Recv`); a
    /// builtin leaves its value on the stack for the `Recv`, or parks the riverflow and is retried from here.
    /// `func` is the callee's index in `Flat::fns` (`usize::MAX` when no function has the name): a call does not search by
    /// name (lane 194, B-218).
    /// `owed`: for a call marked `tail`, the operations the plain call runs after its callee returns (the costs of the ops
    /// from its `Recv` to the function's `Ret`), when those ops only pass the result on (lane 354, B-801); `None` when
    /// the call is not a tail call or the ops after it do more than that. A frame that can be replaced pays them through
    /// `Frame::owed`, as `Op::TailCall` does.
    CallTop { callee: String, argc: usize, user: bool, tail: bool, func: usize, owed: Option<u16> },
    JoinTop,
    Recv { dest: usize, target: usize },
    Fail,
}

pub(super) struct FFn {
    pub name: String,
    pub borrowed: Vec<bool>,
    /// The `Borrow`-class locals that a plain copy or move of local `l` assigns (`views[l]`): the non-owning copies a tag test of an
    /// `if` or `match` makes of an owner (lane 890, B-2030). They hold the owner's record, so they are released with it.
    pub views: Vec<Vec<usize>>,
    pub names: Vec<String>,
    pub nparams: usize,
    pub ops: Vec<FOp>,
    /// AST operations each op stands for (`Stmt::ticks`).
    pub costs: Vec<u16>,
    /// Arm specs for each `select` lowered in this function.
    pub selects: Vec<Vec<OpSelectArm>>,
}

pub struct Flat {
    pub(super) fns: Vec<FFn>,
}

fn term_len(t: &Terminator) -> usize {
    match t {
        Terminator::Call { args, .. } | Terminator::Suspend { args, .. } => args.len() + 2,
        _ => 1,
    }
}

/// Lane 284: the bindings a failing op at `failed` (an index into `func`'s ops, or the call a frame waits on) has already moved in the AST engine's and C's
/// left-to-right order, though MIR moves them only when the call's argument pushes run. The failing op feeds a chain of
/// temporaries; the first argument push that reads one of them is the argument being evaluated; every `Move` of a named local
/// pushed before it was evaluated already, in that call and in each enclosing call its result feeds within the block.
pub(super) fn moved_before(flat: &Flat, func: usize, failed: usize) -> Vec<usize> {
    use crate::mir::Operand;
    let f = &flat.fns[func];
    let local = |o: &Operand| match o {
        Operand::Copy(l) | Operand::Move(l) => Some(*l),
        Operand::Const(_) => None,
    };
    let mut fed: Vec<usize> = Vec::new();
    let mut from = failed + 1;
    match f.ops.get(failed) {
        Some(FOp::S(StmtKind::Assign(d, rv))) => {
            fed.push(*d);
            fed.extend(rv.operands().into_iter().filter_map(local));
        }
        Some(FOp::S(StmtKind::Check(c))) => fed.extend(c.operands().into_iter().filter_map(local)),
        // A frame waiting on the call that failed further up: the call's result lands in the `Recv` that follows it.
        Some(FOp::CallTop { .. }) => match f.ops.get(failed + 1) {
            Some(FOp::Recv { dest, .. }) => {
                fed.push(*dest);
                from = failed + 2;
            }
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    }
    // Each call the chain reaches: the moves pushed before the argument that reads the chain; the call's result (its `Recv`)
    // continues the chain into an enclosing call of the same block.
    let mut moved = Vec::new();
    let mut pushes: Vec<&Operand> = Vec::new();
    let mut i = from;
    while let Some(op) = f.ops.get(i) {
        i += 1;
        match op {
            FOp::S(StmtKind::Assign(d, rv)) if pushes.is_empty() => {
                if rv.operands().into_iter().filter_map(local).any(|l| fed.contains(&l)) {
                    fed.push(*d);
                }
            }
            FOp::S(_) if pushes.is_empty() => {}
            FOp::Clear(_) => {}
            FOp::Push(o) => pushes.push(o),
            FOp::CallTop { .. } => {
                let j = match pushes.iter().position(|o| local(o).map_or(false, |l| fed.contains(&l))) {
                    Some(j) => j,
                    None => break,
                };
                moved.extend(pushes[..j].iter().filter_map(|o| match o {
                    Operand::Move(l) if !f.names[*l].is_empty() => Some(*l),
                    _ => None,
                }));
                pushes.clear();
                match f.ops.get(i) {
                    Some(FOp::Recv { dest, .. }) => {
                        fed = vec![*dest];
                        i += 1;
                    }
                    _ => break,
                }
            }
            _ => break,
        }
    }
    moved
}

/// The operations the plain call at `ops[call]` runs after its callee returns, up to the function's `Ret`, when the ops on
/// the way only pass the call's result on (a copy or move of it into another local, a `goto`, a `drop` of another local)
/// and the `Ret` returns it
/// (or the unit). `None` otherwise: the call then keeps its frame (lane 354, B-801; `tail_extra` is the AST engine's).
fn tail_owed(ops: &[FOp], costs: &[u16], call: usize) -> Option<u16> {
    let (mut holders, mut j) = match ops.get(call + 1) {
        Some(FOp::Recv { dest, target }) => (vec![*dest], *target),
        _ => return None,
    };
    let mut n = costs[call + 1] as u32;
    for _ in 0..=ops.len() {
        n += *costs.get(j)? as u32;
        match ops.get(j)? {
            FOp::S(StmtKind::Assign(t, Rvalue::Use(Operand::Copy(l) | Operand::Move(l)))) if holders.contains(l) => {
                holders.push(*t);
                j += 1;
            }
            // The drop of a local the frame holds: bookkeeping only (a resource in the frame keeps it from being replaced).
            FOp::S(StmtKind::Drop(l)) if !holders.contains(l) => j += 1,
            FOp::Clear(_) => j += 1,
            FOp::Goto(t) => j = *t,
            FOp::Ret(Operand::Copy(l) | Operand::Move(l)) if holders.contains(l) => return u16::try_from(n).ok(),
            FOp::Ret(Operand::Const(Const::Unit)) => return u16::try_from(n).ok(),
            _ => return None,
        }
    }
    None
}

/// Per block, the unnamed `Borrow`-class copies of a function's own locals that are not live on entry to the block (lane 890, B-1583).
/// Their liveness is the verifier's view liveness (`mir_verify::views`); the copies a call's arguments make are views.
fn block_clears(f: &crate::mir::MirFn, sources: &std::collections::HashMap<&str, usize>) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); f.blocks.len()];
    let candidate = |l: usize| f.locals[l].class == crate::mir::Class::Borrow && l >= f.nparams && f.locals[l].name.is_empty();
    if !(0..f.locals.len()).any(candidate) {
        return out;
    }
    let v = crate::mir_verify::views(f, sources);
    for (b, live) in v.live_in.iter().enumerate() {
        if live.is_empty() {
            continue; // an unreachable block
        }
        for (i, &l) in v.views.iter().enumerate() {
            if candidate(l) && !crate::mir_verify::Views::live(live, i) {
                out[b].push(l);
            }
        }
    }
    out
}

pub fn flatten(mp: &MirProgram) -> Flat {
    // Name to index, the first definition winning like the scan it replaces (`enter`).
    let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::with_capacity(mp.fns.len());
    for (i, f) in mp.fns.iter().enumerate() {
        index.entry(f.name.as_str()).or_insert(i);
    }
    let sources = crate::mir_verify::borrow_sources(mp);
    let fns = mp
        .fns
        .iter()
        .map(|f| {
            let clears = block_clears(f, &sources);
            let mut start = Vec::with_capacity(f.blocks.len());
            let mut n = 0;
            for (bi, b) in f.blocks.iter().enumerate() {
                start.push(n);
                n += usize::from(!clears[bi].is_empty()) + b.stmts.len() + term_len(&b.term);
            }
            let mut ops = Vec::with_capacity(n);
            let mut costs: Vec<u16> = Vec::with_capacity(n);
            for (bi, b) in f.blocks.iter().enumerate() {
                if !clears[bi].is_empty() {
                    ops.push(FOp::Clear(clears[bi].clone()));
                    costs.push(0);
                }
                for s in &b.stmts {
                    ops.push(FOp::S(s.kind.clone()));
                    costs.push(s.ticks);
                }
                let at = ops.len();
                match &b.term {
                    Terminator::Goto(t) => ops.push(FOp::Goto(start[*t])),
                    Terminator::Branch { cond, then, els } => {
                        ops.push(FOp::Branch { cond: cond.clone(), then: start[*then], els: start[*els] })
                    }
                    Terminator::Switch { scrut, arms } => ops.push(FOp::Switch {
                        scrut: *scrut,
                        arms: arms.iter().map(|(k, t)| (k.clone(), start[*t])).collect(),
                    }),
                    Terminator::Return(o) => ops.push(FOp::Ret(o.clone())),
                    Terminator::Unreachable => ops.push(FOp::Fail),
                    Terminator::Call { dest, callee, args, target, tail } => {
                        for a in args {
                            ops.push(FOp::Push(a.clone()));
                        }
                        ops.push(FOp::CallTop { callee: callee.clone(), argc: args.len(), user: true, tail: *tail, func: index.get(callee.as_str()).copied().unwrap_or(usize::MAX), owed: None });
                        ops.push(FOp::Recv { dest: *dest, target: start[*target] });
                    }
                    Terminator::Suspend { kind, dest, callee, args, target } => {
                        for a in args {
                            ops.push(FOp::Push(a.clone()));
                        }
                        if *kind == SuspendKind::Join {
                            ops.push(FOp::JoinTop);
                        } else {
                            ops.push(FOp::CallTop { callee: callee.clone(), argc: args.len(), user: false, tail: false, func: usize::MAX, owed: None });
                        }
                        ops.push(FOp::Recv { dest: *dest, target: start[*target] });
                    }
                }
                // Costs of the terminator's ops: the call op itself is one operation (and the one a retry runs again);
                // everything before it (operand reads) is charged to the first op of the group.
                let n_new = ops.len() - at;
                let t = b.ticks;
                match &b.term {
                    Terminator::Call { .. } | Terminator::Suspend { .. } => {
                        let mut group = vec![0u16; n_new];
                        let call_at = n_new - 2;
                        group[call_at] = 1.min(t);
                        group[0] += t - group[call_at];
                        costs.extend(group);
                    }
                    _ => {
                        costs.push(t);
                    }
                }
            }
            for i in 0..ops.len() {
                if matches!(ops[i], FOp::CallTop { tail: true, user: true, .. }) {
                    let o = tail_owed(&ops, &costs, i);
                    if let FOp::CallTop { owed, .. } = &mut ops[i] {
                        *owed = o;
                    }
                }
            }
            let mut views: Vec<Vec<usize>> = vec![Vec::new(); f.locals.len()];
            for b in &f.blocks {
                for s in &b.stmts {
                    if let StmtKind::Assign(d, Rvalue::Use(Operand::Copy(l) | Operand::Move(l))) = &s.kind {
                        if *d != *l && f.locals[*d].class == crate::mir::Class::Borrow {
                            views[*l].push(*d);
                        }
                    }
                }
            }
            let selects = f
                .selects
                .iter()
                .map(|sp| {
                    sp.arms
                        .iter()
                        .map(|a| match a.kind {
                            crate::mir::MirSelectArmKind::Recv { .. } => OpSelectArm::Recv,
                            crate::mir::MirSelectArmKind::Send { .. } => OpSelectArm::Send,
                            crate::mir::MirSelectArmKind::CtxDone { .. } => OpSelectArm::CtxDone,
                            crate::mir::MirSelectArmKind::After { .. } => OpSelectArm::After,
                            crate::mir::MirSelectArmKind::Default => OpSelectArm::Default,
                        })
                        .collect()
                })
                .collect();
            FFn {
                name: f.name.clone(),
                borrowed: f.borrowed.clone(),
                views,
                names: f.locals.iter().map(|l| l.name.clone()).collect(),
                nparams: f.nparams,
                ops,
                costs,
                selects,
            }
        })
        .collect();
    Flat { fns }
}

/// The stub the scheduler's name tables read (`Sched.code` is consulted for function names only when MIR runs).
pub(super) fn stubs(flat: &Flat) -> Vec<Code> {
    flat.fns
        .iter()
        .map(|f| Code {
            name: f.name.clone(),
            nparams: f.nparams,
            nslots: f.names.len(),
            ops: Vec::new(),
        })
        .collect()
}

pub(super) fn enter(flat: &Flat, frames: &mut Vec<Frame>, name: &str, args: Vec<Value>, depth: usize) -> Result<(), String> {
    match flat.fns.iter().position(|c| c.name == name) {
        Some(i) => enter_at(flat, frames, i, name, args, depth),
        None => Err(format!("unknown function `{}`", name)),
    }
}

/// The environment and the `var` write-backs of a frame for function `func` called with `args`.
fn new_env(flat: &Flat, func: usize, name: &str, args: Vec<Value>) -> Result<(Vec<Value>, Vec<(usize, usize)>), String> {
    if func >= flat.fns.len() {
        return Err(format!("unknown function `{}`", name));
    }
    let f = &flat.fns[func];
    if f.nparams != args.len() {
        return Err(format!("`{}` takes {} argument(s), got {}", name, f.nparams, args.len()));
    }
    let mut var_back = Vec::new();
    let mut env = vec![Value::Unit; f.names.len()];
    for (i, a) in args.into_iter().enumerate() {
        match a {
            Value::VarArg(caller_env, v) => {
                var_back.push((i, caller_env));
                env[i] = *v;
            }
            other => env[i] = other,
        }
    }
    Ok((env, var_back))
}

/// `enter` for a callee whose index is known.
fn enter_at(flat: &Flat, frames: &mut Vec<Frame>, func: usize, name: &str, args: Vec<Value>, depth: usize) -> Result<(), String> {
    let (env, var_back) = new_env(flat, func, name, args)?;
    frames.push(Frame { func, pc: 0, env, stack: Vec::new(), tries: Vec::new(), loops: Vec::new(), var_back, owed: 0, arenas: Vec::new(), depth, withs: Vec::new() });
    Ok(())
}

/// Whether the top frame can be replaced by a tail call's callee (lane 354, B-801; DECISIONS 117.354): nothing of it is
/// needed after the call. It has no open `try`, `with` or arena, no `var` parameter to write back, and holds no resource;
/// the call passes no `var` argument.
fn replaceable(f: &Frame, args: &[Value]) -> bool {
    f.tries.is_empty()
        && f.withs.is_empty()
        && f.arenas.is_empty()
        && f.var_back.is_empty()
        && !args.iter().any(|a| matches!(a, Value::VarArg(..)))
        && !f.env.iter().any(holds_serial)
}

fn cval(c: &Const) -> Value {
    match c {
        Const::Int(n) => Value::Int(*n as i128),
        Const::Float(x) => Value::Float(*x),
        Const::Str(s) => Value::Str(s.clone()),
        Const::Bool(b) => Value::Bool(*b),
        Const::Unit => Value::Unit,
    }
}

/// Reads an operand. A `Move` of a resource record empties the local unless it is a borrowed parameter (R-OWN-9), the
/// same rule as `Op::Move` in the AST executor.
fn read(f: &mut Frame, func: &FFn, o: &Operand) -> Result<Value, String> {
    match o {
        Operand::Const(c) => Ok(cval(c)),
        Operand::Copy(l) => Ok(f.env[*l].clone()),
        Operand::Move(l) => {
            let is_borrow = func.borrowed.get(*l).copied().unwrap_or(false);
            let slot = &mut f.env[*l];
            let v = slot.clone();
            // A resource, or a Result that holds one (lane 038), leaves its local. So does a `var` argument in flight
            // (`TakeVar`, read once by its call): left behind, it shares the callee's buffer, and the callee's first
            // write would copy all of it, on every call (lane 194, B-218; k1 std took over 45 minutes).
            if (holds_serial(&v) || holds_handle(&v) || matches!(v, Value::VarArg(..))) && !is_borrow {
                *slot = Value::Unit;
                if holds_serial(&v) {
                    release_views(f, func, *l, &v);
                }
            }
            Ok(v)
        }
    }
}

/// The owner local `owner` has given up its value `gone` (a move or a drop; lane 890, B-2030). The `Borrow`-class copies of it that
/// the lowering made for a tag test (`func.views`) hold the same record, and nothing ends them: left behind, they keep the record
/// alive for the unwind, which would run the `on_unwind` of a resource already closed. A copy that holds another value is kept.
fn release_views(f: &mut Frame, func: &FFn, owner: usize, gone: &Value) {
    if func.views.get(owner).is_none_or(|v| v.is_empty()) {
        return;
    }
    let mut found = Vec::new();
    records_in(gone, &mut found);
    let serials: Vec<i64> = found
        .iter()
        .filter_map(|r| match r {
            Value::Record(_, fs) => Some(serial_of(fs)),
            _ => None,
        })
        .collect();
    if serials.is_empty() {
        return;
    }
    for &d in &func.views[owner] {
        let held = {
            let mut inner = Vec::new();
            records_in(&f.env[d], &mut inner);
            inner.iter().any(|r| matches!(r, Value::Record(_, fs) if serials.contains(&serial_of(fs))))
        };
        if held {
            f.env[d] = Value::Unit;
        }
    }
}

/// `Check(..)` (B-434): the failure of the check it was split from, with the same text, or nothing.
fn run_check(f: &mut Frame, func: &FFn, c: &Check) -> Result<(), String> {
    match c {
        Check::Overflow { op, ty, l, r } => {
            let l = read(f, func, l)?;
            let r = match r {
                Some(r) => Some(read(f, func, r)?),
                None => None,
            };
            let (a, b) = match (&l, &r) {
                (Value::Int(a), None) => return checked_int(-a, *ty, "integer overflow").map(|_| ()),
                (Value::Int(a), Some(Value::Int(b))) => (*a, *b),
                // A Float or a Str (the facts could not tell): the operation has no integer check.
                _ => return Ok(()),
            };
            binary(*op, *ty, Value::Int(a), Value::Int(b)).map(|_| ())
        }
        Check::Bounds { op, buf, idx, n } => {
            let off = match read(f, func, idx)? {
                Value::Int(i) => i,
                other => return Err(format!("bounds check expects an Int index, got {}", other)),
            };
            let n = match n {
                Some(n) => match read(f, func, n)? {
                    Value::Int(n) => n,
                    other => return Err(format!("bounds check expects an Int length, got {}", other)),
                },
                None => 1,
            };
            let slot = match buf {
                Operand::Copy(l) | Operand::Move(l) => &f.env[*l],
                Operand::Const(_) => return Err("bounds check on a constant".to_string()),
            };
            match slot {
                Value::Bytes(b) => match op {
                    BoundsOp::Get | BoundsOp::Slice => span("", b.data.len(), off, n).map(|_| ()),
                    BoundsOp::Set => write_check(b, off, n).map(|_| ()),
                },
                Value::Vec(items) if matches!(op, BoundsOp::Get | BoundsOp::Slice) => {
                    if *op == BoundsOp::Get {
                        let vname = func.ops[f.pc..]
                            .iter()
                            .take_while(|fop| matches!(fop, FOp::S(_) | FOp::Clear(_)))
                            .find_map(|fop| match fop {
                                FOp::S(StmtKind::Assign(_, Rvalue::Builtin { name, args, .. })) if name == "vec_index" => {
                                    match args.get(2) {
                                        Some(Operand::Const(Const::Str(s))) => Some(s.as_str()),
                                        _ => None,
                                    }
                                }
                                _ => None,
                            })
                            .unwrap_or_else(|| match buf {
                                Operand::Copy(l) | Operand::Move(l) => {
                                    let n = func.names[*l].as_str();
                                    if n.is_empty() || n.contains('#') { "Vec" } else { n }
                                }
                                _ => "Vec",
                            });
                        vec_index(slot, &Value::Int(off), vname).map(|_| ())
                    } else {
                        span("", items.len(), off, n).map(|_| ())
                    }
                }
                other => return Err(format!("`bytes access` expects a Bytes buffer, got {}", other)),
            }
        }
    }
}

/// The operations whose own check a `Check` replaced. They keep the range test as a guard that fails with an `internal:`
/// text: a check a pass removed without proof shows up as a different output, never as a silently wrong value.
fn internal<T>(r: Result<T, String>) -> Result<T, String> {
    r.map_err(|e| format!("internal: unchecked operation failed: {}", e))
}

fn binary_unchecked(op: crate::parser::BinOp, ty: crate::parser::IntTy, l: Value, r: Value) -> Result<Value, String> {
    use crate::parser::BinOp::*;
    match (op, &l, &r) {
        (Add | Sub | Mul | Div | Rem, Value::Int(_), Value::Int(_)) => internal(binary(op, ty, l, r)),
        _ => binary(op, ty, l, r),
    }
}

fn unchecked_builtin(name: &str, args: &[Value]) -> Result<Value, String> {
    if name == "slice" && matches!(args.first(), Some(Value::Vec(_))) {
        return internal(vec_slice(args));
    }
    if name == "vec_index" {
        let (base, idx, vname) = match args {
            [base, idx, Value::Str(vname)] => (base, idx, vname.as_str()),
            _ => return Err("internal: vec_index expects (base, idx, name)".to_string()),
        };
        return internal(vec_index(base, idx, vname));
    }
    internal(bytes_value(name, args))
}

fn unchecked_mutate(slot: &mut Value, name: &str, args: Vec<Value>) -> Result<(), String> {
    internal(bytes_mutate(slot, name, args))
}

fn read_all(f: &mut Frame, func: &FFn, os: &[Operand]) -> Result<Vec<Value>, String> {
    os.iter().map(|o| read(f, func, o)).collect()
}

enum Flow {
    Next,
    /// The run halted or the riverflow parked: hand control back to the scheduler.
    Stop,
}

impl Sched {
    pub(super) fn exec_mir(&mut self, me: usize, frames: &mut Vec<Frame>) -> Step {
        let flat = std::rc::Rc::clone(self.mir.as_ref().expect("a MIR run"));
        loop {
            // With no frame left the AST executor still pays one operation before it notices (so a deadline spent to the
            // last operation abandons even a function that has just returned).
            let cost = match frames.last() {
                Some(f) => flat.fns[f.func].costs[f.pc] as i64,
                None => 1,
            };
            // The deadline of a running `on_unwind` (R-OWN-9). An instruction that stands for `cost` AST operations
            // runs only if the budget covers all of them; the one that does not abandons the unwind, as the AST
            // executor does at the first operation it cannot pay for. An instruction that stands for none is free.
            let mut paid = 0;
            let expired = match self.tasks[me].unwinding.as_mut() {
                Some(u) if cost > 0 => match u.budget {
                    Some(b) if b < cost => {
                        paid = b.max(0) as u64;
                        true
                    }
                    Some(b) => {
                        u.budget = Some(b - cost);
                        false
                    }
                    None => false,
                },
                _ => false,
            };
            if expired {
                // The operations the budget did cover ran before the one it could not pay for.
                if !frames.is_empty() {
                    self.ops += paid;
                }
                self.close_host_in_frames(frames);
                self.close_frames(frames);
                frames.clear();
                self.log(format!("riverflow {} exceeds the deadline of its on_unwind; abandoned", me));
                self.hand_on_woken(); // lane 470 (B-838, BD1)
            }
            let frame = match frames.last_mut() {
                Some(f) => f,
                None => {
                    if self.next_unwind(me, frames) {
                        continue;
                    }
                    return Step::Finished;
                }
            };
            let before = self.ops;
            self.ops += cost as u64;
            // `--run-mir --timeout-ms` (lane 186, B-753): the interpreter's cooperative check, once per 4096 operations.
            if before >> 12 != self.ops >> 12 {
                if let Some(d) = self.deadline {
                    if std::time::Instant::now() >= d {
                        self.timed_out = true;
                        return Step::Failed(crate::interp::timeout_msg(me, &flat.fns[frame.func].name, "the run passed --timeout-ms"));
                    }
                }
            }
            let pc = frame.pc;
            frame.pc = pc + 1;
            let func = &flat.fns[frame.func];
            match &func.ops[pc] {
                FOp::S(k) => match self.run_stmt(me, frames, func, k) {
                    Ok(Flow::Next) => {}
                    Ok(Flow::Stop) => return Step::Suspended,
                    Err(m) => return Step::Failed(m),
                },
                FOp::Clear(ls) => {
                    let f = top(frames);
                    for &l in ls {
                        f.env[l] = Value::Unit;
                    }
                    self.drain_detached(me);
                }
                FOp::Push(o) => {
                    let f = top(frames);
                    match read(f, func, o) {
                        Ok(v) => f.stack.push(v),
                        Err(m) => return Step::Failed(m),
                    }
                }
                FOp::Goto(t) => top(frames).pc = *t,
                FOp::Branch { cond, then, els } => {
                    let f = top(frames);
                    match read(f, func, cond) {
                        Ok(Value::Bool(true)) => f.pc = *then,
                        Ok(Value::Bool(false)) => f.pc = *els,
                        Ok(other) => return Step::Failed(format!("`if` condition is not a Bool: {}", other)),
                        Err(m) => return Step::Failed(m),
                    }
                }
                FOp::Switch { scrut, arms } => {
                    let f = top(frames);
                    let v = f.env[*scrut].clone();
                    let vname = match &v {
                        Value::Variant(_, vn, _) => Some(vn.as_str()),
                        Value::Ok(_) => Some("Ok"),
                        Value::Err(_) => Some("Err"),
                        _ => None,
                    };
                    let mut target = None;
                    for (key, t) in arms {
                        match key {
                            None => {
                                target = Some(*t);
                                break;
                            }
                            Some(k) => match vname {
                                Some(n) if n == k => {
                                    target = Some(*t);
                                    break;
                                }
                                Some(_) => {}
                                None => return Step::Failed(format!("`match` on a non-enum value {}", v)),
                            },
                        }
                    }
                    match target {
                        Some(t) => f.pc = t,
                        None => return Step::Failed("no `match` arm matched".to_string()),
                    }
                }
                FOp::Ret(o) => {
                    let f = top(frames);
                    let v = match read(f, func, o) {
                        Ok(v) => v,
                        Err(m) => return Step::Failed(m),
                    };
                    self.pop_frame(me, frames, v);
                }
                FOp::Recv { dest, target } => {
                    let f = top(frames);
                    let v = pop(f);
                    f.env[*dest] = v;
                    f.pc = *target;
                    self.drain_detached(me);
                }
                FOp::Fail => return Step::Failed("no `match` arm matched".to_string()),
                FOp::JoinTop => {
                    let f = top(frames);
                    let h = pop(f);
                    let (hr, t) = match h {
                        Value::Handle(hr) => {
                            let id = hr.id;
                            (hr, id)
                        }
                        other => return Step::Failed(format!("`join` on {}", other)),
                    };
                    if self.tasks[t].status == Status::Done {
                        if self.tasks[t].cancelled {
                            return Step::Failed(format!("riverflow {} was cancelled and has no result to join", t));
                        }
                        if self.tasks[t].failed {
                            return Step::Failed(format!("riverflow {} failed and has no result to join", t));
                        }
                        self.tasks[t].joined = true;
                        let v = self.tasks[t].result.take().unwrap_or(Value::Unit);
                        drop(hr);
                        self.drain_detached(me);
                        top(frames).stack.push(v);
                    } else {
                        let f = top(frames);
                        f.pc = pc;
                        f.stack.push(Value::Handle(hr));
                        self.suspend_on(me, Wait::Join(t));
                        return Step::Suspended;
                    }
                }
                FOp::CallTop { callee, argc, user, tail, func: callee_idx, owed } => {
                    let args = take_args(top(frames), *argc);
                    if *user {
                        // R-CAN-2: function entry is a cancellation point.
                        if self.forced(me) {
                            self.begin_unwind_with_args(me, frames, &args);
                            continue;
                        }
                        // B-801: a lowered tail call whose frame is not needed afterwards replaces it, as `Op::TailCall`
                        // does; the operations the plain call would run after its callee are paid when the frame returns.
                        if let (true, Some(extra)) = (*tail, owed) {
                            if replaceable(top(frames), &args) {
                                let (env, var_back) = match new_env(&flat, *callee_idx, callee, args) {
                                    Ok(e) => e,
                                    Err(m) => return Step::Failed(m),
                                };
                                let f = top(frames);
                                f.owed += *extra as i64;
                                f.func = *callee_idx;
                                f.env = env;
                                f.pc = 0;
                                f.stack.clear();
                                f.loops.clear();
                                f.var_back = var_back;
                                self.drain_detached(me);
                                continue;
                            }
                        }
                        let entry = if *tail { Entry::Tail } else { Entry::Plain };
                        let depth = match self.depth_of(frames, callee, entry) {
                            Ok(d) => d,
                            Err(m) => return Step::Failed(m),
                        };
                        if let Err(m) = enter_at(&flat, frames, *callee_idx, callee, args, depth) {
                            return Step::Failed(m);
                        }
                        continue;
                    }
                    if let Some(rest) = callee.strip_prefix("__select_") {
                        let idx: usize = rest.parse().map_err(|_| ()).unwrap_or(0);
                        let arms = func.selects[idx].clone();
                        let has_default = arms.contains(&OpSelectArm::Default);
                        if !has_default && self.forced(me) {
                            self.begin_unwind_with_args(me, frames, &args);
                            continue;
                        }
                        match self.eval_select(me, &arms, &args) {
                            Ok(Some((win_idx, payload))) => {
                                self.tasks[me].select_val = Some(payload);
                                top(frames).stack.push(Value::Int(win_idx as i128));
                                self.drain_detached(me);
                                continue;
                            }
                            Ok(None) => {
                                let f = top(frames);
                                f.pc = pc;
                                f.stack.extend(args);
                                return Step::Suspended;
                            }
                            Err(m) => return Step::Failed(m),
                        }
                    }
                    match self.builtin(me, callee, args) {
                        Ok(Builtin::Value(v)) => top(frames).stack.push(v),
                        Ok(Builtin::Crash) => return Step::Suspended,
                        Ok(Builtin::Exit(code)) => {
                            self.exit_status = Some(code);
                            self.halted = true;
                            return Step::Suspended;
                        }
                        Ok(Builtin::Yield) => {
                            top(frames).stack.push(Value::Unit);
                            return Step::Suspended;
                        }
                        Ok(Builtin::Block(args)) => {
                            let f = top(frames);
                            f.pc = pc;
                            f.stack.extend(args);
                            return Step::Suspended;
                        }
                        Ok(Builtin::User(_)) => return Step::Failed(format!("unknown function `{}`", callee)),
                        Err(m) => return Step::Failed(m),
                    }
                }
            }
        }
    }

    fn run_stmt(&mut self, me: usize, frames: &mut Vec<Frame>, func: &FFn, k: &StmtKind) -> Result<Flow, String> {
        match k {
            StmtKind::Drop(l) => {
                // M1 (DECISIONS 194): a drop of a moved or never-set local is a no-op (the flag is the local's value); a
                // drop of a local a drop already ended is a lowering bug.
                let f = top(frames);
                if matches!(f.env[*l], Value::Dropped) {
                    return Err(format!("internal: `{}` is dropped twice (no move or assignment between the drops)", func.names[*l]));
                }
                let gone = std::mem::replace(&mut f.env[*l], Value::Dropped);
                release_views(f, func, *l, &gone);
                drop(gone);
                self.drain_detached(me);
            }
            StmtKind::ArenaEnd(l) => {
                // The arena's block has ended on this exit path (the lowering emits this at every exit, innermost first).
                let f = top(frames);
                if let Value::Arena(a) = f.env[*l] {
                    if let Some(pos) = f.arenas.iter().rposition(|&x| x == a) {
                        close_to(&mut self.arenas, f, pos);
                    }
                }
            }
            StmtKind::SetPath { local, path, value } => {
                let f = top(frames);
                let v = read(f, func, value)?;
                if !set_path(&mut f.env[*local], path, v) {
                    return Err(format!("cannot assign field `{}` of `{}`", path.join("."), func.names[*local]));
                }
                self.drain_detached(me);
            }
            StmtKind::Check(c) => {
                if let Check::Bounds { buf: Operand::Copy(l) | Operand::Move(l), .. } = c {
                    // The guard (ARENA_SOUNDNESS_DESIGN.md section 4) comes before the range test of the access.
                    let f = top(frames);
                    self.check_live(std::slice::from_ref(&f.env[*l]))?;
                }
                let f = top(frames);
                run_check(f, func, c)?;
            }
            StmtKind::Mutate { dest, local, path, name, args, checked } => {
                let f = top(frames);
                let args = read_all(f, func, args)?;
                self.check_live(&args)?;
                self.check_live(std::slice::from_ref(&f.env[*local]))?;
                let slot = crate::interp::mut_field_path(&mut f.env[*local], path)
                    .ok_or_else(|| format!("`{}` has no field `{}`", name, path.join(".")))?;
                let result = if name == "__arvec_push_in" {
                    let a = match args.first() {
                        Some(Value::Arena(a)) => *a,
                        Some(other) => return Err(format!("`__arvec_push_in` expects an arena, got {}", other)),
                        None => return Err("`__arvec_push_in` expects an arena and a value".to_string()),
                    };
                    let elem = args.get(1).cloned().ok_or_else(|| "`__arvec_push_in` expects a value".to_string())?;
                    let cur_len = match slot {
                        Value::Vec(items) => items.len(),
                        other => return Err(format!("`__arvec_push_in` expects a Vec, got {}", other)),
                    };
                    if cur_len == 0 || (cur_len >= 4 && cur_len.is_power_of_two()) {
                        let next_cap = if cur_len == 0 { 4 } else { cur_len * 2 };
                        self.charge(a, (next_cap as u64) * crate::interp::arvec_elem_bytes(&elem))?;
                    }
                    let slot2 = crate::interp::mut_field_path(&mut top(frames).env[*local], path)
                        .ok_or_else(|| format!("`{}` has no field `{}`", name, path.join(".")))?;
                    vec_mutate(slot2, "vec_push", vec![elem])
                } else if !*checked {
                    unchecked_mutate(slot, name, args).map(|()| Value::Unit)
                } else if crate::checker::is_host_builtin(name) {
                    self.host_mutate(me, name, args, slot)
                } else if name == "bytes_put_text_int" {
                    bytes_put_text_int(slot, args)
                } else if name == "vec_set" {
                    let mut it = args.into_iter();
                    let idx = it.next().ok_or_else(|| "internal: vec_set missing index".to_string())?;
                    let val = it.next().ok_or_else(|| "internal: vec_set missing value".to_string())?;
                    let var = match it.next() {
                        Some(Value::Str(s)) => s,
                        _ => return Err("internal: vec_set missing var name".to_string()),
                    };
                    let path: Vec<String> = it
                        .map(|v| match v {
                            Value::Str(s) => Ok(s),
                            _ => Err("internal: vec_set bad path segment".to_string()),
                        })
                        .collect::<Result<_, _>>()?;
                    vec_set(slot, &idx, &var, &path, val).map(|()| Value::Unit)
                } else if matches!(name.as_str(), "vec_push" | "vec_pop" | "vec_swap" | "vec_clear") {
                    vec_mutate(slot, name, args)
                } else {
                    bytes_mutate(slot, name, args).map(|()| Value::Unit)
                };
                let v = result?;
                top(frames).env[*dest] = v;
                self.drain_detached(me);
            }
            StmtKind::Assign(d, rv) => {
                let v = match self.eval_rvalue(me, frames, func, rv)? {
                    Some(v) => v,
                    None => return Ok(Flow::Stop),
                };
                top(frames).env[*d] = v;
                self.drain_detached(me);
            }
        }
        Ok(Flow::Next)
    }

    /// `None` means the run halted inside the rvalue (`exit`, the simulated power cut).
    fn eval_rvalue(&mut self, me: usize, frames: &mut Vec<Frame>, func: &FFn, rv: &Rvalue) -> Result<Option<Value>, String> {
        let f = top(frames);
        Ok(Some(match rv {
            Rvalue::Use(o) => read(f, func, o)?,
            Rvalue::Bin { op, ty, l, r, checked } => {
                let l = read(f, func, l)?;
                let r = read(f, func, r)?;
                if matches!(op, BinOp::Eq | BinOp::NotEq) {
                    self.check_live_deep(&l)?;
                    self.check_live_deep(&r)?;
                }
                if *checked { binary(*op, *ty, l, r)? } else { binary_unchecked(*op, *ty, l, r)? }
            }
            Rvalue::Neg(ty, o, checked) => match read(f, func, o)? {
                Value::Float(x) => Value::Float(-x),
                Value::Int(n) if !*checked => Value::Int(-n),
                Value::Int(n) => Value::Int(checked_int(-n, *ty, "integer overflow")?),
                other => return Err(format!("cannot negate {}", other)),
            },
            Rvalue::Not(o) => match read(f, func, o)? {
                Value::Bool(b) => Value::Bool(!b),
                other => return Err(format!("`!` needs a Bool, found {}", other)),
            },
            Rvalue::BitNot(ty, o) => match read(f, func, o)? {
                Value::Int(a) => Value::Int(bit_not(a, *ty)),
                other => return Err(format!("`~` needs an integer, found {}", other)),
            },
            Rvalue::Field(o, name) => match read(f, func, o)? {
                Value::Record(_, fs) => match fs.into_iter().find(|(k, _)| k == name) {
                    Some((_, x)) => x,
                    None => return Err(format!("no field `{}`", name)),
                },
                other => return Err(format!("field `{}` read from {}", name, other)),
            },
            Rvalue::CellGet(o) => match read(f, func, o)? {
                Value::Unset => return Err("Cell read before it is set".to_string()),
                v => v,
            },
            Rvalue::Record { name, fields } => {
                let vals = fields.iter().map(|(_, o)| read(f, func, o)).collect::<Result<Vec<_>, _>>()?;
                let mut named: Vec<(String, Value)> = fields.iter().map(|(n, _)| n.clone()).zip(vals).collect();
                if let Some(decl) = self.struct_fields.get(name) {
                    let mut ordered = Vec::with_capacity(named.len().max(decl.len()));
                    for k in decl {
                        let v = match named.iter().position(|(n, _)| n == k) {
                            Some(i) => named.remove(i).1,
                            None => Value::Unset,
                        };
                        ordered.push((k.clone(), v));
                    }
                    ordered.append(&mut named);
                    named = ordered;
                }
                if self.resources.contains(name) {
                    self.serial += 1;
                    named.push((SERIAL.to_string(), Value::Int(self.serial as i128)));
                }
                Value::Record(name.clone(), named)
            }
            Rvalue::Variant { ty, name, args } => Value::variant(ty.clone(), name.clone(), read_all(f, func, args)?),
            Rvalue::Payload { of, idx } => {
                let v = match &f.env[*of] {
                    Value::Variant(_, _, ps) => ps.get(*idx).cloned().ok_or_else(|| "variant has no such payload".to_string())?,
                    Value::Ok(p) | Value::Err(p) => (**p).clone(),
                    // A destructure's take of field `idx` (B-1699, DECISIONS 117.497 D1): the binder owns the field, and a resource it
                    // holds leaves the record, which keeps the rest for its `drop`.
                    Value::Record(name, fs) => {
                        let fname = self.struct_fields.get(name.as_str()).and_then(|d| d.get(*idx)).ok_or_else(|| format!("record `{}` has no field {}", name, idx))?;
                        let pos = fs.iter().position(|(k, _)| k == fname).ok_or_else(|| format!("no field `{}`", fname))?;
                        let v = fs[pos].1.clone();
                        if holds_serial(&v) {
                            if let Value::Record(_, fs) = &mut f.env[*of] {
                                fs[pos].1 = Value::Unit;
                            }
                        }
                        return Ok(Some(v));
                    }
                    other => return Err(format!("`match` on a non-enum value {}", other)),
                };
                // A resource moved into a binding leaves the hidden scrutinee (the AST executor's `moved_out`).
                if holds_serial(&v) {
                    f.env[*of] = Value::Unit;
                }
                v
            }
            Rvalue::Decode { target, fields, arg } => {
                let raw = read(f, func, arg)?;
                decode_value(target, fields, &raw)
            }
            Rvalue::NewArena { budget } => {
                let budget = match budget {
                    Some(o) => match read(f, func, o)? {
                        Value::Int(n) => Some(n as u64),
                        other => return Err(format!("arena budget is not an Int: {}", other)),
                    },
                    None => None,
                };
                self.arenas.push(ArenaState { budget, used: 0, closed: false });
                let a = self.arenas.len() - 1;
                f.arenas.push(a);
                Value::Arena(a)
            }
            Rvalue::ArenaCharge { plan, arena, value } => {
                let arena = match read(f, func, arena)? {
                    Value::Arena(a) if self.arenas[a].closed => return Err(crate::interp::ARENA_CLOSED_MSG.to_string()),
                    Value::Arena(a) => a,
                    other => return Err(format!("`new_in` expects an arena, got {}", other)),
                };
                let rec = read(f, func, value)?;
                let size = match &rec {
                    Value::Record(_, fields) => plan.size(|name| match fields.iter().find(|(n, _)| n == name) {
                        Some((_, Value::Str(s))) => s.len() as u64,
                        Some((_, Value::Bytes(b))) => b.data.len() as u64,
                        _ => 0,
                    }),
                    _ => plan.size(|_| 0),
                };
                self.charge(arena, size)?;
                rec
            }
            Rvalue::Close(o) => {
                let v = read(f, func, o)?;
                self.close_value(v)
            }
            Rvalue::WithClose { local, keep } => {
                let kept = match keep {
                    Some(k) => matches!(read(f, func, k)?, Value::Err(_)),
                    None => false,
                };
                let v = std::mem::replace(&mut f.env[*local], Value::Unit);
                let r = if holds_serial(&v) { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };
                if kept {
                    Value::Ok(Box::new(Value::Unit))
                } else {
                    r
                }
            }
            Rvalue::Static(name) => match self.statics.iter().find(|(n, _)| n == name) {
                Some((_, v)) => v.clone(),
                None => return Err(format!("unbound name `{}`", name)),
            },
            Rvalue::Invalid(why) => return Err(format!("invalid MIR: {}", why)),
            Rvalue::TakeVar(l) => {
                let v = std::mem::replace(&mut f.env[*l], Value::Unit);
                Value::VarArg(*l, Box::new(v))
            }
            Rvalue::Spawn { name, args } => {
                let a = read_all(f, func, args)?;
                let id = self.spawn(me, name, a);
                self.spawn_handle(id)
            }
            Rvalue::Builtin { name, args, checked } => {
                let a = read_all(f, func, args)?;
                if name != "__bench" {
                    self.check_live(&a)?;
                }
                if name == "vec_lit" {
                    return Ok(Some(Value::vec(a)));
                }
                if !*checked {
                    return unchecked_builtin(name, &a).map(Some);
                }
                if name == "vec_index" {
                    let (base, idx, vname) = match a.as_slice() {
                        [base, idx, Value::Str(vname)] => (base, idx, vname.as_str()),
                        _ => return Err("internal: vec_index expects (base, idx, name)".to_string()),
                    };
                    return Ok(Some(vec_index(base, idx, vname)?));
                }
                if name.starts_with("__select_poll_") {
                    let idx: usize = name["__select_poll_".len()..].parse().unwrap_or(0);
                    let arms = func.selects[idx].clone();
                    match self.eval_select(me, &arms, &a)? {
                        Some((win_idx, payload)) => {
                            self.tasks[me].select_val = Some(payload);
                            return Ok(Some(Value::Int(win_idx as i128)));
                        }
                        None => return Err("internal: default select poll suspended".to_string()),
                    }
                }
                if name.starts_with("__select_take_") {
                    return Ok(Some(self.tasks[me].select_val.take().unwrap_or(Value::Unit)));
                }
                match self.builtin(me, name, a)? {
                    Builtin::Value(v) => v,
                    Builtin::Crash => return Ok(None),
                    Builtin::Exit(code) => {
                        self.exit_status = Some(code);
                        self.halted = true;
                        return Ok(None);
                    }
                    _ => return Err(format!("internal: builtin `{}` suspended outside a suspend point", name)),
                }
            }
        }))
    }
}
