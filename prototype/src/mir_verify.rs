//! The MIR verifier (lane 017). Two layers:
//!
//! 1. Well-formedness of every function, reachable or not: block and local ids in range, a terminator target exists,
//!    calls name a function with that many parameters, a suspend terminator names a suspending callee, parameters come
//!    first.
//! 2. Ownership over the reachable blocks, for locals whose class is owned (`unique` values and resources): a use after
//!    a move is an error on any path that moved it ("maybe moved"), and a `Return` reached with an owned local still
//!    initialised is a missing drop ("maybe initialised"). Drop-flag semantics (lane 194, M1): a `Drop` of a local that
//!    is moved on some path is a no-op on those paths, and a `Drop` of a local initialised on every path ends it exactly
//!    once, so the verifier allows a `Drop` of a moved local, and the run-time flag is the local's own state. Lane 519 (B-212,
//!    DECISIONS 117.519 D1) amends the never-set half: a `Drop` of an owned local, or a read of one, on a path that never
//!    assigned it is an error (`State::unset`, a may-unassigned bit per slot; a parameter is assigned at entry).
//!    The MIR executor enforces the rest: a `Drop` of a local an earlier `Drop` ended, with no assignment between, is an
//!    `internal:` error. Which locals are owned is the class the facts give (`mir_hir::class_of`): `Bytes`, `Vec`, a
//!    `unique` type, a `Result` or `Option` that holds one, a receiver end, a resource. An expression the facts cannot
//!    type has class `Unknown` and is not followed (`--mir-stats` counts them; the causes are in DECISIONS 117.194), with one exception
//!    (lane 519, D2 and D3, `fed_locals`): an `Unknown` local that an owned value reaches through `move` definitions is followed for
//!    moves (a read on a path that moved it is an error) and for D1, nothing else, and a `Drop` of such a local that a lent value
//!    (a copy of a `borrow` local or of an owner, a place read) also reaches is an error. An owned temporary still set at a `Suspend` terminator (other than the suspend point's own
//!    operands) is an error when its type is in the checker's E0119 set (`held_owned`: no `Cell`, `Sender`, `Receiver`,
//!    `Channel`, `Handle` or `borrow` at its top or in a `Result` or `Option` argument): a cancel there could not free
//!    it (R-CAN-1, the backstop of the checker's E0119; lanes 165 and 292).
//!    B-952 (lane 352, DECISIONS 117.352 D5) adds four errors on the same state: an owned local assigned while it still holds a value
//!    (a leak); a field copied out of a live owned record into an owned local that is not a place read; a payload moved out of an owned
//!    scrutinee twice, or the scrutinee moved whole after one was moved out. A payload binder plus the `Drop` of its scrutinee, and a
//!    `Drop` of a place read, stay accepted: the binder owns the payload, a `Drop` of the scrutinee frees the rest, and a place read
//!    (`place_field_reads`) owns nothing; the C emitter follows those two rules.
//! 3. Views over the reachable blocks (lane 165, `views`): a root changed, moved, assigned, passed as `var` or dropped
//!    while a view of it (a `slice`, a lending `Cell.get`, a `borrow[p]` call result, a copy of one) is live on some
//!    path is an error (R-VAR-4, R-SLC-2, the backstop of the checker's E0118). A root may be a field path (`r.buf`).
//!    An owned local lent to a `borrow` parameter next to a later argument that can run code is a copy into a borrow-class temporary, so a lent call argument is a view (lane 446, B-909).

use crate::mir::*;
use std::collections::{HashMap, HashSet};

type Bits = Vec<u64>;

fn set(b: &mut [u64], i: usize) {
    b[i / 64] |= 1 << (i % 64);
}
fn clear(b: &mut [u64], i: usize) {
    b[i / 64] &= !(1 << (i % 64));
}
fn has(b: &[u64], i: usize) -> bool {
    b[i / 64] >> (i % 64) & 1 == 1
}
fn union(into: &mut [u64], from: &[u64]) -> bool {
    let mut changed = false;
    for (a, b) in into.iter_mut().zip(from) {
        let n = *a | *b;
        changed |= n != *a;
        *a = n;
    }
    changed
}

#[derive(Clone, PartialEq)]
struct State {
    init: Bits,
    moved: Bits,
    /// Slots some path to this point has not assigned (lane 519, D1): set at entry for every slot that is not a parameter, cleared
    /// by each definition, joined by union. A `Drop` or a read of such a slot is an error: no path may end or read what it never set.
    unset: Bits,
    /// The payloads moved out of an owned scrutinee on some path, as (slot of the scrutinee, payload index) (B-952,
    /// DECISIONS 117.352 D5): the binder owns that part, so a `Drop` of the scrutinee frees the rest only.
    taken: std::collections::BTreeSet<(usize, usize)>,
}

/// Deterministic per-function MIR complexity ceilings preventing unbounded dataflow / codegen memory growth (OOM guard).
pub const MAX_MIR_LOCALS: usize = 65_536;
pub const MAX_MIR_BLOCKS: usize = 32_768;
pub const MAX_MIR_STATE_CELLS: usize = 32_000_000;

pub fn complexity_guard_violation(f: &MirFn) -> Option<String> {
    let nb = f.blocks.len();
    let nl = f.locals.len();
    let cells = nb.saturating_mul(nl);
    if nl > MAX_MIR_LOCALS || nb > MAX_MIR_BLOCKS || cells > MAX_MIR_STATE_CELLS {
        Some(format!(
            "fn {}: MIR complexity guard exceeded ({} blocks, {} locals, {} state cells; limits: {} blocks, {} locals, {} cells)",
            f.name, nb, nl, cells, MAX_MIR_BLOCKS, MAX_MIR_LOCALS, MAX_MIR_STATE_CELLS
        ))
    } else {
        None
    }
}

pub fn verify(p: &MirProgram) -> Vec<String> {
    let mut errs = Vec::new();
    let arity: HashMap<&str, usize> = p.fns.iter().map(|f| (f.name.as_str(), f.nparams)).collect();
    let mut seen = HashSet::new();
    let names = owned_names(p);
    let mut over_budget: HashSet<usize> = HashSet::new();
    for (fi, f) in p.fns.iter().enumerate() {
        if !seen.insert(f.name.as_str()) {
            errs.push(format!("fn {}: defined twice", f.name));
        }
        if let Some(msg) = complexity_guard_violation(f) {
            errs.push(msg);
            over_budget.insert(fi);
            continue;
        }
        wellformed(f, &arity, &mut errs);
        ownership(f, &names, &mut errs);
    }
    let sources = borrow_sources(p);
    for (fi, f) in p.fns.iter().enumerate() {
        if f.blocks.is_empty() || over_budget.contains(&fi) {
            continue;
        }
        let v = views(f, &sources);
        view_check(f, &v, &mut errs);
    }
    errs
}

/// The integer type names of the facts pass (`Float` is not one).
pub fn is_int_type(name: &str) -> bool {
    matches!(name, "Int" | "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64")
}

fn op_local(o: &Operand) -> Option<LocalId> {
    match o {
        Operand::Copy(l) | Operand::Move(l) => Some(*l),
        Operand::Const(_) => None,
    }
}

fn rvalue_operands(r: &Rvalue) -> Vec<&Operand> {
    r.operands()
}

fn wellformed(f: &MirFn, arity: &HashMap<&str, usize>, errs: &mut Vec<String>) {
    let nb = f.blocks.len();
    let nl = f.locals.len();
    let mut e = |m: String| errs.push(format!("fn {}: {}", f.name, m));
    if nb == 0 {
        e("no blocks".into());
        return;
    }
    if f.nparams > nl {
        e(format!("{} params but {} locals", f.nparams, nl));
    }
    let chk_l = |l: LocalId, what: &str, bb: usize, e: &mut dyn FnMut(String)| {
        if l >= nl {
            e(format!("bb{}: {} uses local _{} out of range", bb, what, l));
        }
    };
    for (bi, b) in f.blocks.iter().enumerate() {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Assign(d, r) => {
                    chk_l(*d, "assign", bi, &mut e);
                    for o in rvalue_operands(r) {
                        if let Some(l) = op_local(o) {
                            chk_l(l, "operand", bi, &mut e);
                        }
                    }
                    match r {
                        Rvalue::Payload { of, .. } => chk_l(*of, "payload", bi, &mut e),
                        Rvalue::TakeVar(l) => chk_l(*l, "take_var", bi, &mut e),
                        Rvalue::WithClose { local, .. } => chk_l(*local, "with close", bi, &mut e),
                        Rvalue::Invalid(why) => e(format!("bb{}: invalid rvalue: {}", bi, why)),
                        _ => {}
                    }
                }
                StmtKind::SetPath { local, value, .. } => {
                    chk_l(*local, "set", bi, &mut e);
                    if let Some(l) = op_local(value) {
                        chk_l(l, "operand", bi, &mut e);
                    }
                }
                StmtKind::Mutate { dest, local, args, .. } => {
                    chk_l(*dest, "mutate", bi, &mut e);
                    chk_l(*local, "mutate", bi, &mut e);
                    for a in args {
                        if let Some(l) = op_local(a) {
                            chk_l(l, "operand", bi, &mut e);
                        }
                    }
                }
                StmtKind::Drop(l) => chk_l(*l, "drop", bi, &mut e),
                StmtKind::ArenaEnd(l) => chk_l(*l, "arena end", bi, &mut e),
                StmtKind::Check(c) => {
                    // B-434: every operand is an integer constant or a local that is not typed as something else;
                    // an overflow check has the operand count of its operation (one for a negation).
                    let int_ops: Vec<&Operand> = match c {
                        Check::Bounds { buf, .. } => {
                            if let Some(l) = op_local(buf) {
                                chk_l(l, "check buffer", bi, &mut e);
                            } else {
                                e(format!("bb{}: check bounds on a constant buffer", bi));
                            }
                            c.operands().into_iter().skip(1).collect()
                        }
                        Check::Overflow { op, r, .. } => {
                            use crate::parser::BinOp::*;
                            if !matches!(op, Add | Sub | Mul | Div | Rem) {
                                e(format!("bb{}: check overflow of a `{:?}`, which does not trap by overflow", bi, op));
                            }
                            c.operands().into_iter().take(1 + r.is_some() as usize).collect()
                        }
                    };
                    if let Check::Bounds { op, n, .. } = c {
                        if *op == BoundsOp::Slice && n.is_none() {
                            e(format!("bb{}: check bounds {:?} has the wrong operand count", bi, op));
                        }
                    }
                    for o in int_ops {
                        match o {
                            Operand::Const(Const::Int(_)) => {}
                            Operand::Const(k) => e(format!("bb{}: check operand {:?} is not an integer", bi, k)),
                            Operand::Copy(l) | Operand::Move(l) => {
                                chk_l(*l, "check operand", bi, &mut e);
                                if let Some(t) = f.locals.get(*l).and_then(|x| x.ty.as_ref()) {
                                    if !is_int_type(&t.name) {
                                        e(format!("bb{}: check operand _{} has type {}, not an integer", bi, l, t.name));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        for t in b.term.successors() {
            if t >= nb {
                e(format!("bb{}: target bb{} does not exist", bi, t));
            }
        }
        match &b.term {
            Terminator::Branch { cond, .. } => {
                if let Some(l) = op_local(cond) {
                    chk_l(l, "branch", bi, &mut e);
                }
            }
            Terminator::Switch { scrut, arms } => {
                chk_l(*scrut, "switch", bi, &mut e);
                if arms.is_empty() {
                    e(format!("bb{}: switch without arms", bi));
                }
            }
            Terminator::Return(o) => {
                if let Some(l) = op_local(o) {
                    chk_l(l, "return", bi, &mut e);
                }
            }
            Terminator::Call { dest, callee, args, .. } => {
                chk_l(*dest, "call", bi, &mut e);
                match arity.get(callee.as_str()) {
                    None => e(format!("bb{}: call of unknown function `{}`", bi, callee)),
                    Some(n) if *n != args.len() => {
                        e(format!("bb{}: `{}` takes {} argument(s), the call passes {}", bi, callee, n, args.len()))
                    }
                    _ => {}
                }
            }
            Terminator::Suspend { kind, dest, callee, .. } => {
                chk_l(*dest, "suspend", bi, &mut e);
                let ok = (*kind == SuspendKind::Join && callee == "join")
                    || (*kind == SuspendKind::Select && callee.starts_with("__select_"))
                    || crate::mir_lower::suspend_kind(callee) == Some(*kind);
                if !ok {
                    e(format!("bb{}: `{}` is not a {:?} suspend point", bi, callee, kind));
                }
            }
            Terminator::Goto(_) | Terminator::Unreachable => {}
        }
    }
}

fn reachable(f: &MirFn) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    let mut stack = vec![0usize];
    while let Some(b) = stack.pop() {
        if b >= seen.len() || seen[b] {
            continue;
        }
        seen[b] = true;
        stack.extend(f.blocks[b].term.successors());
    }
    seen
}

/// Which user type names are owned (`unique` records and resources), read off the locals of the whole program: a local
/// whose type is exactly that name carries the class the facts pass gave it. When a `Result` or `Option` local is owned
/// and no bare local of its non-builtin payload/error type exists (for instance `Result[UErr, Handle[Int]]` returning `Ok(h)`),
/// a single unknown user type inside it must be the owned part (`mir_hir::class_of_type` skips `Handle[T]` and `_`).
type Owned = HashMap<String, bool>;

fn is_known_non_owned(name: &str) -> bool {
    is_int_type(name)
        || matches!(
            name,
            "Float"
                | "Bool"
                | "Unit"
                | "Channel"
                | "Sender"
                | "Arena"
                | "Never"
                | "Str"
                | "String"
                | "borrow"
                | "Mutex"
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
        )
}

fn collect_owned_candidates(t: &crate::parser::Type, names: &Owned, out: &mut Vec<String>) -> bool {
    if t.name == crate::mir_hir::HOLE || (t.name == "Handle" && t.args.len() == 1) || is_known_non_owned(&t.name) {
        return true;
    }
    if matches!(
        t.name.as_str(),
        "Bytes"
            | "Vec"
            | "Slice"
            | "File"
            | "Conn"
            | "Listener"
            | "Receiver"
            | "unique"
            | "MutexGuard"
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
    ) || (t.name == "Lease" && !t.args.is_empty())
    {
        return false;
    }
    if matches!(t.name.as_str(), "Result" | "Option" | "Classified" | "Cell") {
        return t.args.iter().all(|a| collect_owned_candidates(a, names, out));
    }
    match names.get(&t.name).copied() {
        Some(true) => false,
        Some(false) => true,
        None => {
            if !out.contains(&t.name) {
                out.push(t.name.clone());
            }
            true
        }
    }
}

fn owned_names(p: &MirProgram) -> Owned {
    let mut names = Owned::new();
    for l in p.fns.iter().flat_map(|f| f.locals.iter()) {
        if let Some(t) = l.ty.as_ref().filter(|t| t.args.is_empty()) {
            *names.entry(t.name.clone()).or_insert(false) |= l.class.owned();
        }
    }
    loop {
        let mut changed = false;
        for l in p.fns.iter().flat_map(|f| f.locals.iter()).filter(|l| l.class.owned()) {
            if let Some(t) = l.ty.as_ref().filter(|t| matches!(t.name.as_str(), "Result" | "Option")) {
                let mut candidates = Vec::new();
                if collect_owned_candidates(t, &names, &mut candidates) && candidates.len() == 1 {
                    names.insert(candidates.pop().unwrap(), true);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    names
}

/// A type a match can move, as the checker's `movable_unique` sees it: no `Cell`, `Sender`, `Receiver`, `Channel`, `Handle`
/// or `borrow` at its top or inside a `unique`, `Result` or `Option` argument.
fn movable(t: &crate::parser::Type) -> bool {
    match t.name.as_str() {
        "Cell" | "Sender" | "Receiver" | "Channel" | "borrow" => false,
        "Handle" if !t.args.is_empty() => false,
        "unique" | "Result" | "Option" => t.args.iter().all(movable),
        _ => true,
    }
}

/// Whether some part of `t`, at any depth through `Result` and `Option`, is an owned value a match can move (the
/// checker's `owned_part`, lane 441 D3): a `Bytes`, a `Vec`, a resource, a `unique` value, a unique record.
fn owned_part(t: &crate::parser::Type, names: &Owned) -> bool {
    match t.name.as_str() {
        "Result" | "Option" => t.args.iter().any(|a| owned_part(a, names)),
        "unique" => t.args.first().is_some_and(movable),
        _ => owned_leaf(t, names) && movable(t),
    }
}

fn owned_leaf(t: &crate::parser::Type, names: &Owned) -> bool {
    matches!(
        t.name.as_str(),
        "Bytes"
            | "Vec"
            | "Slice"
            | "File"
            | "Conn"
            | "Listener"
            | "MutexGuard"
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
    ) || (t.name == "Lease" && !t.args.is_empty())
        || names.get(&t.name).copied().unwrap_or(false)
}

/// (Shared with the C emitter, DECISIONS 117.352 D5: a `Drop` of such a local frees nothing.) The temporaries of `f` that are a place read: defined once, by a field read of a named local or parameter, or of a place read. R-OWN-11 makes
/// such a read a borrow of the place, which the cancel unwind frees, so the buffer in the temporary is not owned by it
/// (lane 441 D5, B-858). A field read of another temporary is not one: that temporary owns what it holds.
pub fn place_field_reads(f: &MirFn) -> HashMap<LocalId, LocalId> {
    let mut defs: HashMap<LocalId, usize> = HashMap::new();
    let mut fields: Vec<(LocalId, LocalId)> = Vec::new();
    for b in &f.blocks {
        for st in &b.stmts {
            if let Some(d) = stmt_def(&st.kind) {
                *defs.entry(d).or_insert(0) += 1;
                if let StmtKind::Assign(_, Rvalue::Field(o, _)) = &st.kind {
                    if let Some(x) = op_local(o) {
                        fields.push((d, x));
                    }
                }
            }
        }
        if let Some(d) = term_def(&b.term) {
            *defs.entry(d).or_insert(0) += 1;
        }
    }
    // A field read of a named place, or of another place read (`o.inner.buf` reads `o.inner` into a temporary first): chains of
    // reads end in a named local.
    // Each read maps to the named local at the end of its chain (the place it borrows from).
    let mut reads: HashMap<LocalId, LocalId> = HashMap::new();
    loop {
        let before = reads.len();
        for &(d, x) in &fields {
            if defs.get(&d) == Some(&1) {
                if f.locals[x].user {
                    reads.insert(d, x);
                } else if let Some(&root) = reads.get(&x) {
                    reads.insert(d, root);
                }
            }
        }
        if reads.len() == before {
            return reads;
        }
    }
}

/// E0119's set as the MIR sees it (DECISIONS 117.292 A2, widened by 117.441 D3): a local of an owned class (`unique` values
/// and resources) that a match can move. A `Result` or `Option` is in the set when some part of it is such a value, whatever
/// the other parts are (a `Cell` or a channel end next to an owned error is a leak all the same). A `Result` or `Option` whose only
/// owned parts are channel ends is outside the set (`owned_part` counts none: a channel end is not `movable`; DECISIONS 117.442 D3).
fn held_owned(l: &Local, names: &Owned) -> bool {
    l.class.owned()
        && l.ty.as_ref().is_some_and(|t| match t.name.as_str() {
            "Result" | "Option" => owned_part(t, names),
            _ => movable(t),
        })
}

/// Lane 519 (B-212, DECISIONS 117.519 D2 and D3): which locals of class `Unknown` an owned value reaches (`owned`) and which a lent
/// value reaches (`lent`), by the definitions of the reachable blocks (a flow-insensitive fixpoint over `Use` and `Field`).
/// A local is owned-fed when a definition is `Use(Move(s))` or `Field(Move(s), _)` with `s` of an owned class that is not a place read,
/// or with `s` owned-fed. It is lent-fed when a definition is `Use(_(s))` with `s` of class `Borrow` or a place read, `Use(Copy(s))` with `s`
/// of an owned class or owned-fed (an alias of an owner), `Field(Copy(s), _)` with `s` a named local or a place read, or any `Use` or `Field`
/// of a lent-fed `s`. Every other definition (a call, a payload, a constant, a builtin) feeds neither.
fn fed_locals(f: &MirFn, place_reads: &HashMap<LocalId, LocalId>) -> (Vec<bool>, Vec<bool>) {
    let n = f.locals.len();
    let reach = reachable(f);
    // (defined local, source local, source is moved, definition is a field read)
    let mut defs: Vec<(LocalId, LocalId, bool, bool)> = Vec::new();
    for (_, blk) in f.blocks.iter().enumerate().filter(|&(bi, _)| reach[bi]) {
        for st in &blk.stmts {
            if let StmtKind::Assign(d, r) = &st.kind {
                let (o, field) = match r {
                    Rvalue::Use(o) => (o, false),
                    Rvalue::Field(o, _) => (o, true),
                    _ => continue,
                };
                if let Some(s) = op_local(o) {
                    if *d < n && s < n && f.locals[*d].class == Class::Unknown {
                        defs.push((*d, s, matches!(o, Operand::Move(_)), field));
                    }
                }
            }
        }
    }
    let (mut owned, mut lent) = (vec![false; n], vec![false; n]);
    loop {
        let mut changed = false;
        for &(d, s, mv, field) in &defs {
            let sc = f.locals[s].class;
            let place = place_reads.contains_key(&s);
            if !owned[d] && mv && ((sc.owned() && !place) || owned[s]) {
                owned[d] = true;
                changed = true;
            }
            let lends = lent[s]
                || (!field && (sc == Class::Borrow || place))
                || (!field && !mv && (sc.owned() || owned[s]))
                || (field && !mv && (f.locals[s].user || place));
            if !lent[d] && lends {
                lent[d] = true;
                changed = true;
            }
        }
        if !changed {
            return (owned, lent);
        }
    }
}

fn ownership(f: &MirFn, names: &Owned, errs: &mut Vec<String>) {
    if f.blocks.is_empty() || f.locals.iter().any(|_| false) {
        return;
    }
    // Every local of an owned class is tracked, temporaries included (lane 026; lane 017 tracked user locals only).
    // Lane 519 D2: a local of class `Unknown` that an owned value reaches by a move is followed for moves and for D1 only; `strict`
    // is the full rule set (a missing drop, an assignment while set, the B-952 shapes), which only a local of an owned class gets
    // (the `?` temporary would refuse 119 tracked files under the full set).
    let place_reads = place_field_reads(f);
    let (owned_fed, lent_fed) = fed_locals(f, &place_reads);
    let mut slot: HashMap<LocalId, usize> = HashMap::new();
    for (i, l) in f.locals.iter().enumerate() {
        if l.class.owned() || owned_fed[i] {
            let n = slot.len();
            slot.insert(i, n);
        }
    }
    if slot.is_empty() {
        return;
    }
    let strict = |l: LocalId| slot.get(&l).filter(|_| f.locals[l].class.owned());
    let words = slot.len().div_ceil(64);
    let empty = || vec![0u64; words];
    let mut entry: Vec<Option<State>> = vec![None; f.blocks.len()];
    let mut init0 = empty();
    for p in 0..f.nparams {
        if let Some(&s) = slot.get(&p) {
            set(&mut init0, s);
        }
    }
    let mut unset0 = empty();
    for (&l, &s) in &slot {
        if l >= f.nparams {
            set(&mut unset0, s);
        }
    }
    entry[0] = Some(State { init: init0, moved: empty(), unset: unset0, taken: Default::default() });
    let reach = reachable(f);
    // B-2205: an unnamed temporary lent to an already-completed call (e.g. `s03`: a view kept across a suspension) is never
    // moved after being built (`has_move == false`) and is cleaned up solely by `Drop(l)` (`has_drop == true`), which puts
    // it in the state machine's cancel drop table as well. In-flight `E0119` temporaries still move into their later consumer.
    let mut has_drop = vec![false; f.locals.len()];
    let mut has_move = vec![false; f.locals.len()];
    for (bi, blk) in f.blocks.iter().enumerate() {
        if !reach[bi] {
            continue;
        }
        for s in &blk.stmts {
            match &s.kind {
                StmtKind::Drop(l) => has_drop[*l] = true,
                StmtKind::Assign(_, r) => {
                    for o in rvalue_operands(r) {
                        if let Operand::Move(l) = o {
                            has_move[*l] = true;
                        }
                    }
                    match r {
                        Rvalue::Payload { of, .. } | Rvalue::TakeVar(of) => has_move[*of] = true,
                        _ => {}
                    }
                }
                StmtKind::SetPath { local, value, .. } => {
                    has_move[*local] = true;
                    if let Operand::Move(l) = value {
                        has_move[*l] = true;
                    }
                }
                StmtKind::Mutate { args, .. } => {
                    for o in args {
                        if let Operand::Move(l) = o {
                            has_move[*l] = true;
                        }
                    }
                }
                StmtKind::Check(c) => {
                    for o in c.operands() {
                        if let Operand::Move(l) = o {
                            has_move[*l] = true;
                        }
                    }
                }
                StmtKind::ArenaEnd(_) => {}
            }
        }
        match &blk.term {
            Terminator::Branch { cond, .. } => {
                if let Operand::Move(l) = cond {
                    has_move[*l] = true;
                }
            }
            Terminator::Call { args, .. } | Terminator::Suspend { args, .. } => {
                for o in args {
                    if let Operand::Move(l) = o {
                        has_move[*l] = true;
                    }
                }
            }
            Terminator::Return(o) => {
                if let Operand::Move(l) = o {
                    has_move[*l] = true;
                }
            }
            Terminator::Switch { .. } | Terminator::Goto(_) | Terminator::Unreachable => {}
        }
    }
    let mut work: Vec<usize> = vec![0];
    let name = |l: LocalId| format!("_{} ({})", l, f.locals[l].name);
    let mut reported: HashSet<String> = HashSet::new();
    let mut report = |m: String, errs: &mut Vec<String>| {
        let full = format!("fn {}: {}", f.name, m);
        if reported.insert(full.clone()) {
            errs.push(full);
        }
    };
    let step_block = |b: usize, st: &mut State, errs: &mut Vec<String>, report: &mut dyn FnMut(String, &mut Vec<String>)| {
        let blk = &f.blocks[b];
        let use_local = |l: LocalId, mv: bool, st: &mut State, errs: &mut Vec<String>, report: &mut dyn FnMut(String, &mut Vec<String>)| {
            if let Some(&s) = slot.get(&l) {
                if has(&st.moved, s) {
                    report(format!("bb{}: use of moved local {}", b, name(l)), errs);
                } else if !has(&st.init, s) {
                    // No path assigned it (the message of lane 017, kept: prototype/src/mir_tests.rs pins it).
                    report(format!("bb{}: use of local {} before it is initialised", b, name(l)), errs);
                } else if has(&st.unset, s) {
                    // Lane 519, D1: some path assigned it and some path did not.
                    report(format!("bb{}: use of local {} on a path that never assigned it (B-212)", b, name(l)), errs);
                }
                if mv {
                    clear(&mut st.init, s);
                    set(&mut st.moved, s);
                }
            }
        };
        let read_op = |o: &Operand, st: &mut State, errs: &mut Vec<String>, report: &mut dyn FnMut(String, &mut Vec<String>)| match o {
            Operand::Copy(l) => use_local(*l, false, st, errs, report),
            Operand::Move(l) => {
                // B-952 shape 3: the whole of an owned scrutinee moved after a payload was moved out of it has two owners.
                if let Some(&sl) = slot.get(l) {
                    if st.taken.iter().any(|&(s2, _)| s2 == sl) {
                        report(format!("bb{}: owned local {} is moved whole after a payload was moved out of it (two owners)", b, name(*l)), errs);
                    }
                }
                use_local(*l, true, st, errs, report)
            }
            Operand::Const(_) => {}
        };
        for s in &blk.stmts {
            match &s.kind {
                StmtKind::Assign(d, r) => {
                    for o in rvalue_operands(r) {
                        read_op(o, st, errs, report);
                    }
                    // B-952 shape 2: a unique field copied out of a live unique record gives the field two owners. A read of a
                    // place (R-OWN-11, `place_reads`: defined once, from a field read of a named place) is a borrow and owns
                    // nothing. Only a named local is checked: a temporary that is not a place read is what MIR-O1 copy
                    // propagation makes of an alias that was moved along (`_5 = field; _4 = move _5`), which the verifier cannot
                    // tell from an owner (16 programs of the corpus would change verdict); the emitter follows aliases itself (D5).
                    // B-1699 (DECISIONS 117.497 D1): a destructure takes its owning fields after it copied its plain ones, so a field read
                    // of a record after a take reads a field that may have a second owner now (the take owns it, the read aliases it).
                    if let Rvalue::Field(Operand::Copy(rec) | Operand::Move(rec), fld) = r {
                        if let Some(&sr) = slot.get(rec) {
                            if st.taken.iter().any(|&(s2, _)| s2 == sr) {
                                report(format!("bb{}: field `{}` of owned local {} is read after a field was taken out of it (two owners)", b, fld, name(*rec)), errs);
                            }
                        }
                    }
                    if let Rvalue::Field(Operand::Copy(rec), fld) = r {
                        if let (Some(&sd), Some(&sr)) = (strict(*d), strict(*rec)) {
                            if f.locals[*d].user && !place_reads.contains_key(d) && has(&st.init, sr) && sd != sr {
                                report(format!("bb{}: owned field `{}` of live owned local {} is copied into owned local {} (two owners)", b, fld, name(*rec), name(*d)), errs);
                            }
                        }
                    }
                    // B-952 shape 1: assigning over an owned local that still holds a value leaks it (lowering drops first).
                    if let Some(&sl) = strict(*d) {
                        if has(&st.init, sl) && !matches!(r, Rvalue::Payload { of, .. } if of == d) {
                            report(format!("bb{}: owned local {} is assigned while it still holds a value (a leak)", b, name(*d)), errs);
                        }
                    }
                    match r {
                        Rvalue::Payload { of, idx } => {
                            use_local(*of, false, st, errs, report);
                            // B-952 shape 3: a payload moved into an owned binder leaves the scrutinee owning the rest only.
                            if let (Some(&sd), Some(&so)) = (strict(*d), strict(*of)) {
                                if !st.taken.insert((so, *idx)) {
                                    report(format!("bb{}: payload {} of owned local {} is moved out twice (two owners)", b, idx, name(*of)), errs);
                                }
                                let _ = sd;
                            }
                        }
                        Rvalue::TakeVar(l) => use_local(*l, false, st, errs, report),
                        // A `with` close is the local's drop: allowed when it was moved or closed (the run-time flag).
                        Rvalue::WithClose { local, .. } => {
                            if let Some(&sl) = slot.get(local) {
                                clear(&mut st.init, sl);
                                set(&mut st.moved, sl);
                            }
                        }
                        _ => {}
                    }
                    if let Some(&sl) = slot.get(d) {
                        set(&mut st.init, sl);
                        clear(&mut st.moved, sl);
                        clear(&mut st.unset, sl);
                        st.taken.retain(|&(s2, _)| s2 != sl);
                    }
                }
                StmtKind::SetPath { local, value, .. } => {
                    read_op(value, st, errs, report);
                    use_local(*local, false, st, errs, report);
                }
                StmtKind::Mutate { dest, local, name: op_name, args, .. } => {
                    for a in args {
                        read_op(a, st, errs, report);
                    }
                    use_local(*local, false, st, errs, report);
                    if crate::mir_lower::suspend_kind(op_name).is_some() {
                        let mut held: Vec<LocalId> = slot
                            .iter()
                            .filter(|&(&l, &sl)| !f.locals[l].user && !place_reads.contains_key(&l) && !(has_drop[l] && !has_move[l]) && held_owned(&f.locals[l], names) && has(&st.init, sl) && l != *local && !args.iter().any(|a| op_local(a) == Some(l)))
                            .map(|(&l, _)| l)
                            .collect();
                        held.sort_unstable();
                        for l in held {
                            report(format!("bb{}: owned temporary _{} is live across the suspension `{}`", b, l, op_name), errs);
                        }
                    }
                    if let Some(&sl) = slot.get(dest) {
                        if has(&st.init, sl) && dest != local && strict(*dest).is_some() {
                            report(format!("bb{}: owned local {} is assigned while it still holds a value (a leak)", b, name(*dest)), errs);
                        }
                        set(&mut st.init, sl);
                        clear(&mut st.moved, sl);
                        clear(&mut st.unset, sl);
                        st.taken.retain(|&(s2, _)| s2 != sl);
                    }
                }
                StmtKind::Check(c) => {
                    for o in c.operands() {
                        read_op(o, st, errs, report);
                    }
                }
                StmtKind::ArenaEnd(_) => {}
                StmtKind::Drop(l) => {
                    if let Some(&sl) = slot.get(l) {
                        // Lane 519, D1: a `Drop` of a moved local stays the drop flag of M1; a `Drop` of a local some path never assigned is a bug.
                        if has(&st.unset, sl) {
                            report(format!("bb{}: owned local {} is dropped on a path that never assigned it (B-212)", b, name(*l)), errs);
                        }
                        // Lane 519 D3: an untyped local that holds an owned value on one path and a lent value on another has no
                        // owner to say which drop is the buffer's own (typed locals, and mixed locals never dropped, are not refused here).
                        if owned_fed[*l] && lent_fed[*l] {
                            report(format!("bb{}: local {} is dropped while it holds an owned value on one path and a lent value on another (B-212)", b, name(*l)), errs);
                        }
                        clear(&mut st.init, sl);
                        set(&mut st.moved, sl);
                    }
                }
            }
        }
        match &blk.term {
            Terminator::Branch { cond, .. } => read_op(cond, st, errs, report),
            Terminator::Switch { scrut, .. } => use_local(*scrut, false, st, errs, report),
            Terminator::Call { args, dest, .. } | Terminator::Suspend { args, dest, .. } => {
                for a in args {
                    read_op(a, st, errs, report);
                }
                if let Terminator::Suspend { callee, .. } = &blk.term {
                    // Lane 165 (R-CAN-1): an owned temporary still set here is held across the suspension, where a cancel
                    // could not free it; the suspend point's own operands are its to consume. Lane 292: only a temporary in
                    // E0119's set (`held_owned`) is reported, the set the checker tests at the same positions.
                    let mut held: Vec<LocalId> = slot
                        .iter()
                        .filter(|&(&l, &sl)| !f.locals[l].user && !place_reads.contains_key(&l) && !(has_drop[l] && !has_move[l]) && held_owned(&f.locals[l], names) && has(&st.init, sl) && !args.iter().any(|a| op_local(a) == Some(l)))
                        .map(|(&l, _)| l)
                        .collect();
                    held.sort_unstable();
                    for l in held {
                        report(format!("bb{}: owned temporary _{} is live across the suspension `{}`", b, l, callee), errs);
                    }
                }
                if let Some(&sl) = slot.get(dest) {
                    if has(&st.init, sl) && strict(*dest).is_some() {
                        report(format!("bb{}: owned local {} is assigned while it still holds a value (a leak)", b, name(*dest)), errs);
                    }
                    set(&mut st.init, sl);
                    clear(&mut st.moved, sl);
                    clear(&mut st.unset, sl);
                    st.taken.retain(|&(s2, _)| s2 != sl);
                }
            }
            Terminator::Return(o) => {
                read_op(o, st, errs, report);
                for (&l, &sl) in &slot {
                    if has(&st.init, sl) && f.locals[l].class.owned() {
                        report(format!("bb{}: owned local {} is neither moved nor dropped on a path to this return", b, name(l)), errs);
                    }
                }
            }
            Terminator::Goto(_) | Terminator::Unreachable => {}
        }
    };
    let mut iterations = 0usize;
    let mut noop_report = |_: String, _: &mut Vec<String>| {};
    while let Some(b) = work.pop() {
        iterations += 1;
        if iterations > 50 * f.blocks.len() + 1000 {
            report("ownership analysis did not converge".into(), errs);
            return;
        }
        let mut st = entry[b].clone().expect("queued blocks have a state");
        step_block(b, &mut st, errs, &mut noop_report);
        for t in f.blocks[b].term.successors() {
            if t >= entry.len() {
                continue;
            }
            match &mut entry[t] {
                None => {
                    entry[t] = Some(st.clone());
                    work.push(t);
                }
                Some(e) => {
                    let a = union(&mut e.init, &st.init);
                    let c = union(&mut e.moved, &st.moved);
                    let u = union(&mut e.unset, &st.unset);
                    let n = e.taken.len();
                    e.taken.extend(st.taken.iter().copied());
                    if a || c || u || e.taken.len() != n {
                        work.push(t);
                    }
                }
            }
        }
    }
    // B-1963: evaluate ownership diagnostics (especially anti-monotone `!init`) once on the converged
    // fixpoint state rather than on partial intermediate states during worklist iteration.
    for b in 0..f.blocks.len() {
        if let Some(mut st) = entry[b].clone() {
            step_block(b, &mut st, errs, &mut report);
        }
    }
    let _ = reach;
}

// ---- Lane 165: views and their roots (R-VAR-4, R-SLC-2) ----

/// A root of a view: a local that is not a view, and the field path inside it (empty for the whole local).
pub type Root = (LocalId, Vec<String>);

/// For each function whose result is `borrow[p]`, the index of the parameter `p`: a call of it yields a view of that
/// argument.
pub fn borrow_sources(p: &MirProgram) -> HashMap<&str, usize> {
    p.fns
        .iter()
        .filter_map(|f| {
            let t = f.facts.ret.as_ref().filter(|t| t.name == "borrow")?;
            let src = t.source.as_deref()?;
            let i = f.locals.iter().take(f.nparams).position(|l| l.name == src)?;
            Some((f.name.as_str(), i))
        })
        .collect()
}

/// The views of one function and where each is live (lane 165). A view is a local made by `slice`, by a `Cell.get` into a
/// borrow-class local (it lends, 111.288), by a call of a function that returns `borrow[p]`, or by copying a view, or
/// any local into a borrow-class one. Its roots are what it was made from, through copies, slices of slices and field
/// reads (a temporary set once by `r.buf` names the root `r` with the path `buf`). Only reachable blocks count.
/// Callable from outside the verifier (lane 172 reads the CFG facts).
pub struct Views {
    /// The view locals, ascending; bit `i` of a live set is `views[i]`.
    pub views: Vec<LocalId>,
    /// The roots of each view, sorted.
    pub roots: Vec<Vec<Root>>,
    /// Per block, the views live on entry and on exit (empty for an unreachable block).
    pub live_in: Vec<Vec<u64>>,
    pub live_out: Vec<Vec<u64>>,
}

impl Views {
    /// Whether view `i` is in the live set `set`.
    pub fn live(set: &[u64], i: usize) -> bool {
        has(set, i)
    }
}

/// How a definition makes its destination a view of its source local.
#[derive(Clone, Copy, PartialEq)]
enum Make {
    /// `slice(x, ..)`, or a call that returns `borrow[p]` of the argument `x`: always a view.
    Always,
    /// `Cell.get`: a view when the destination is borrow-class.
    IfBorrow,
    /// A copy: a view when the destination is borrow-class or the source is a view.
    Copy,
}

fn stmt_reads(s: &StmtKind) -> Vec<LocalId> {
    match s {
        StmtKind::Assign(_, r) => {
            let mut v: Vec<LocalId> = r.operands().into_iter().filter_map(op_local).collect();
            if let Rvalue::Payload { of, .. } | Rvalue::WithClose { local: of, .. } = r {
                v.push(*of);
            }
            v
        }
        StmtKind::SetPath { value, .. } => op_local(value).into_iter().collect(),
        StmtKind::Mutate { args, .. } => args.iter().filter_map(op_local).collect(),
        StmtKind::Check(c) => c.operands().into_iter().filter_map(op_local).collect(),
        StmtKind::Drop(_) | StmtKind::ArenaEnd(_) => Vec::new(),
    }
}

fn stmt_def(s: &StmtKind) -> Option<LocalId> {
    match s {
        StmtKind::Assign(d, _) | StmtKind::Mutate { dest: d, .. } => Some(*d),
        _ => None,
    }
}

fn term_reads(t: &Terminator) -> Vec<LocalId> {
    let mut v: Vec<LocalId> = t.operands().into_iter().filter_map(op_local).collect();
    if let Terminator::Switch { scrut, .. } = t {
        v.push(*scrut);
    }
    v
}

fn term_def(t: &Terminator) -> Option<LocalId> {
    match t {
        Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } => Some(*dest),
        _ => None,
    }
}

/// One backward step of view liveness: `live` after the instruction becomes `live` before it.
fn step_back(live: &mut [u64], idx: &[Option<usize>], def: Option<LocalId>, reads: &[LocalId]) {
    if let Some(i) = def.and_then(|d| idx[d]) {
        clear(live, i);
    }
    for &l in reads {
        if let Some(i) = idx[l] {
            set(live, i);
        }
    }
}

pub fn views(f: &MirFn, sources: &HashMap<&str, usize>) -> Views {
    let nl = f.locals.len();
    let nb = f.blocks.len();
    let reach = reachable(f);
    let live_blocks = || f.blocks.iter().enumerate().filter(|(b, _)| reach[*b]).map(|(_, b)| b);
    // Field temporaries (set once, by a field read) and the definitions that may make a view.
    let mut ndefs = vec![0u32; nl];
    let mut field: Vec<Option<(LocalId, &str)>> = vec![None; nl];
    let mut makes: Vec<(LocalId, Option<LocalId>, Make)> = Vec::new();
    // Lane 517 (D1 b): the field reads (`d = field copy y.name`); one into a borrow-class local is a view of `y` at the path `name`,
    // as the same read through a temporary and a `Use` is (CAIMAN_MIR_OPT=1 removes that `Use`).
    let mut field_reads: Vec<(LocalId, LocalId, &str)> = Vec::new();
    // Lane 517 (D1 a): the locals whose every definition is a `Use` of another local or a read of a field of one that is copied
    // (`joined[l]` lists the sources and the field name), and those with any other definition (`other_def`). A join temporary written in
    // two arms (`_4 = move _5` and `_4 = move _6`, or after copy propagation `_4 = field copy _0.buf` in each) is the first kind.
    // A source of a join: the local, the field read from it (`None` for a plain `Use`) and whether the operand moves it.
    type Join<'a> = (LocalId, Option<&'a str>, bool);
    let mut joined: Vec<Vec<Join>> = vec![Vec::new(); nl];
    let mut other_def = vec![false; nl];
    for p in other_def.iter_mut().take(f.nparams) {
        *p = true;
    }
    for b in live_blocks() {
        for s in &b.stmts {
            if let Some(d) = stmt_def(&s.kind) {
                ndefs[d] += 1;
                match &s.kind {
                    StmtKind::Assign(_, Rvalue::Use(o)) => match op_local(o) {
                        // Lane 888 (B-1883): the copy flag counts for `Use` too (a plain copy of an owner is a lent copy, a move is not).
                        Some(x) => joined[d].push((x, None, matches!(o, Operand::Move(_)))),
                        None => other_def[d] = true,
                    },
                    StmtKind::Assign(_, Rvalue::Field(o, name)) => match op_local(o) {
                        Some(y) => joined[d].push((y, Some(name.as_str()), matches!(o, Operand::Move(_)))),
                        None => other_def[d] = true,
                    },
                    _ => other_def[d] = true,
                }
            }
            if let StmtKind::Assign(d, r) = &s.kind {
                match r {
                    Rvalue::Field(o, name) => {
                        field[*d] = op_local(o).map(|y| (y, name.as_str()));
                        if let Some(y) = op_local(o) {
                            field_reads.push((*d, y, name.as_str()));
                        }
                    }
                    Rvalue::Builtin { name, args, .. } if name == "slice" => makes.push((*d, args.first().and_then(op_local), Make::Always)),
                    Rvalue::CellGet(o) => makes.push((*d, op_local(o), Make::IfBorrow)),
                    Rvalue::Use(o) => makes.push((*d, op_local(o), Make::Copy)),
                    _ => {}
                }
            }
        }
        if let Some(d) = term_def(&b.term) {
            ndefs[d] += 1;
            other_def[d] = true;
        }
        if let Terminator::Call { dest, callee, args, .. } = &b.term {
            if let Some(&p) = sources.get(callee.as_str()) {
                makes.push((*dest, args.get(p).and_then(op_local), Make::Always));
            }
        }
    }
    for l in 0..nl {
        if ndefs[l] != 1 || f.locals[l].user {
            field[l] = None;
        }
    }
    // A parameter is never a view here: a `var` parameter is borrow-class (it is never dropped) but `n = n + 1` assigns it.
    makes.retain(|&(d, _, _)| d >= f.nparams);
    field_reads.retain(|&(d, _, _)| d >= f.nparams);
    let borrow = |l: LocalId| f.locals[l].class == Class::Borrow;
    let mut is_view = vec![false; nl];
    loop {
        let mut changed = false;
        for &(d, src, how) in &makes {
            let v = match how {
                Make::Always => true,
                Make::IfBorrow => borrow(d),
                Make::Copy => borrow(d) || src.is_some_and(|x| is_view[x]),
            };
            if v && !is_view[d] {
                is_view[d] = true;
                changed = true;
            }
        }
        for &(d, _, _) in &field_reads {
            if borrow(d) && !is_view[d] {
                is_view[d] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // Roots: a view keeps the roots of its source; a field temporary extends the path; a temporary that only copies or moves other
    // locals (a join of arms, lane 517 D1 a) takes the union of their roots, so the shape of the copies does not decide the root;
    // any other local is its own root. A user local or an owned local that is only assigned from others is its own root: it holds
    // the value itself (a move into it makes it the owner).
    type Roots = std::collections::BTreeSet<Root>;
    struct Ctx<'a> {
        is_view: &'a [bool],
        field: &'a [Option<(LocalId, &'a str)>],
        joined: Vec<&'a [(LocalId, Option<&'a str>, bool)]>,
    }
    fn rootset(x: LocalId, c: &Ctx, roots: &[Roots], seen: &mut Vec<LocalId>, depth: usize) -> Roots {
        if c.is_view[x] {
            return roots[x].clone();
        }
        if let Some((y, name)) = c.field[x] {
            if depth < 16 {
                return rootset(y, c, roots, &mut Vec::new(), depth + 1)
                    .into_iter()
                    .map(|(r, mut p)| {
                        p.push(name.to_string());
                        (r, p)
                    })
                    .collect();
            }
        }
        if !c.joined[x].is_empty() && depth < 64 && !seen.contains(&x) {
            seen.push(x);
            let mut u = Roots::new();
            for &(y, name, _) in c.joined[x] {
                let rs = rootset(y, c, roots, seen, depth + 1);
                match name {
                    None => u.extend(rs),
                    Some(n) => u.extend(rs.into_iter().map(|(r, mut p)| {
                        p.push(n.to_string());
                        (r, p)
                    })),
                }
            }
            if !u.is_empty() {
                return u;
            }
        }
        Roots::from([(x, Vec::new())])
    }
    // The locals that join: set only by `Use` of other locals, not a user local, not a view and not a field temporary. An owned
    // temporary joins only when every source is a view, a field temporary or another such join (an `arena` or block tail
    // `if c { n.buf } else { n.buf }` reads the field in each arm and moves the read into the join); an owned temporary that
    // takes over another owner is its own root, because it holds the value (a move into it makes it the owner); a field moved out
    // of a view or a field temporary (`_5 = field move _6.buf` after `_6 = field copy _0.r`) reads through the lent copy.
    let mut ok: Vec<bool> = (0..nl).map(|l| !(other_def[l] || f.locals[l].user || is_view[l] || field[l].is_some()) && !joined[l].is_empty()).collect();
    loop {
        let mut changed = false;
        for l in 0..nl {
            if ok[l] && f.locals[l].class.owned() && !joined[l].iter().all(|&(s, name, moved)| if name.is_some() || !moved { !moved || is_view[s] || field[s].is_some() } else { is_view[s] || field[s].is_some() || ok[s] }) {
                ok[l] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let joined: Vec<&[Join]> = (0..nl).map(|l| if ok[l] { joined[l].as_slice() } else { &[][..] }).collect();
    let ctx = Ctx { is_view: &is_view, field: &field, joined };
    let mut roots: Vec<std::collections::BTreeSet<Root>> = vec![Default::default(); nl];
    loop {
        let mut changed = false;
        for &(d, y, name) in &field_reads {
            if is_view[d] {
                for (r, mut p) in rootset(y, &ctx, &roots, &mut Vec::new(), 0) {
                    p.push(name.to_string());
                    changed |= roots[d].insert((r, p));
                }
            }
        }
        for &(d, src, _) in &makes {
            if let (true, Some(x)) = (is_view[d], src) {
                for r in rootset(x, &ctx, &roots, &mut Vec::new(), 0) {
                    changed |= roots[d].insert(r);
                }
            }
        }
        if !changed {
            break;
        }
    }
    let view_list: Vec<LocalId> = (0..nl).filter(|&l| is_view[l]).collect();
    let mut idx = vec![None; nl];
    for (i, &l) in view_list.iter().enumerate() {
        idx[l] = Some(i);
    }
    let words = view_list.len().div_ceil(64);
    let mut live_in = vec![vec![0u64; words]; nb];
    let mut live_out = vec![vec![0u64; words]; nb];
    if words > 0 {
        loop {
            let mut changed = false;
            for b in (0..nb).rev().filter(|&b| reach[b]) {
                let blk = &f.blocks[b];
                let mut live = vec![0u64; words];
                for s in blk.term.successors() {
                    if s < nb {
                        union(&mut live, &live_in[s]);
                    }
                }
                if live != live_out[b] {
                    live_out[b] = live.clone();
                    changed = true;
                }
                step_back(&mut live, &idx, term_def(&blk.term), &term_reads(&blk.term));
                for s in blk.stmts.iter().rev() {
                    step_back(&mut live, &idx, stmt_def(&s.kind), &stmt_reads(&s.kind));
                }
                if live != live_in[b] {
                    live_in[b] = live;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }
    let roots = view_list.iter().map(|&l| roots[l].iter().cloned().collect()).collect();
    Views { views: view_list, roots, live_in, live_out }
}

/// R-VAR-4 over the CFG: an event on a root of a view that is live after the instruction (and not defined by it), or read
/// by the instruction itself, is an error. A root path conflicts with an event path when one is a prefix of the other.
fn view_check(f: &MirFn, v: &Views, errs: &mut Vec<String>) {
    if v.views.is_empty() {
        return;
    }
    let reach = reachable(f);
    let mut idx = vec![None; f.locals.len()];
    for (i, &l) in v.views.iter().enumerate() {
        idx[l] = Some(i);
    }
    let show = |l: LocalId, path: &[String]| {
        let n = if f.locals[l].name.is_empty() { "temporary" } else { f.locals[l].name.as_str() };
        if path.is_empty() {
            format!("_{} ({})", l, n)
        } else {
            format!("_{} ({}.{})", l, n, path.join("."))
        }
    };
    let mut reported: HashSet<String> = HashSet::new();
    for (b, blk) in f.blocks.iter().enumerate().filter(|(b, _)| reach[*b]) {
        let mut live = v.live_out[b].clone();
        let mut check = |live: &[u64], def: Option<LocalId>, reads: &[LocalId], events: &mut dyn FnMut(&mut dyn FnMut(LocalId, &[String], RootEvent))| {
            let mut at = live.to_vec();
            step_back(&mut at, &idx, def, &[]);
            for &l in reads {
                if let Some(i) = idx[l] {
                    set(&mut at, i);
                }
            }
            events(&mut |x, path, e| {
                if idx[x].is_some() {
                    return;
                }
                let verb = match e {
                    RootEvent::Assigned => "assigned".to_string(),
                    RootEvent::Moved => "moved".to_string(),
                    RootEvent::Var => "passed as `var`".to_string(),
                    RootEvent::Changed(name) => format!("changed by `{}`", name),
                    RootEvent::Dropped => "dropped".to_string(),
                };
                for (i, rs) in v.roots.iter().enumerate() {
                    if !Views::live(&at, i) {
                        continue;
                    }
                    for (r, q) in rs {
                        if *r == x && (q.starts_with(path) || path.starts_with(q)) {
                            let m = format!("fn {}: bb{}: root {} is {} while the view {} of it is live (R-VAR-4)", f.name, b, show(*r, q), verb, show(v.views[i], &[]));
                            if reported.insert(m.clone()) {
                                errs.push(m);
                            }
                        }
                    }
                }
            });
        };
        check(&live, term_def(&blk.term), &term_reads(&blk.term), &mut |g| blk.term.root_events(g));
        step_back(&mut live, &idx, term_def(&blk.term), &term_reads(&blk.term));
        for s in blk.stmts.iter().rev() {
            check(&live, stmt_def(&s.kind), &stmt_reads(&s.kind), &mut |g| s.kind.root_events(g));
            step_back(&mut live, &idx, stmt_def(&s.kind), &stmt_reads(&s.kind));
        }
        debug_assert_eq!(live, v.live_in[b], "fn {}: bb{}: view liveness is not a fixed point", f.name, b);
    }
}

#[cfg(test)]
mod tests {
    fn verify_rewritten_unchecked(src: &str) -> Vec<String> {
        let mut prog = crate::parser::parse(src).expect("parses");
        crate::types::normalise_modes(&mut prog).expect("parameter modes");
        crate::mono::lower_registries(&mut prog).expect("registries");
        crate::mono::insert_coercions(&mut prog);
        let rep = crate::checker::check(&prog);
        let (_, _, rets) = crate::types::check_infer(&prog, &rep.inferred);
        for (name, ty) in rets {
            if let Some(f) = prog.fns.iter_mut().find(|f| f.name == name) {
                f.ret = Some(ty);
            }
        }
        crate::mono::monomorphize(&mut prog);
        crate::lower::lower_is(&mut prog);
        let inferred = crate::checker::check(&prog).inferred;
        super::verify(&crate::mir_lower::lower(&prog, &inferred).0)
    }

    #[test]
    fn b1712_result_with_unique_error_and_handle_agrees_with_e0119() {
        let tail = "fn helper(n: Int): Int { n * 2 }\n";
        let unique = format!(
            "unique type UErr {{ b: Bytes }}\nimpl Error for UErr {{ code: \"E_U\", retryable: false, personal: false }}\n{tail}\
             fn mk(): Result[UErr, Handle[Int]] with Spawn {{ let h = spawn helper(2); Ok(h) }}\n\
             fn use2(r: Result[UErr, Handle[Int]], n: Int): Int with Suspend {{ discard r; n }}\n\
             pub fn main() with Spawn, Suspend {{\n    let (tx, rx) = channel(1, Block);\n    discard send(tx, 5);\n    print(use2(mk(), recv(rx)));\n}}\n"
        );
        let e0119 = matches!(crate::front_end(&unique), Err(errs) if errs.iter().any(|m| m.starts_with("error[E0119]")));
        let backstop_errs = verify_rewritten_unchecked(&unique);
        let backstop = backstop_errs.iter().any(|m| m.contains("is live across the suspension"));
        assert!(e0119, "checker must refuse Result[UErr, Handle[Int]] with E0119");
        assert!(backstop, "MIR suspend backstop must refuse Result[UErr, Handle[Int]]: {:?}", backstop_errs);

        let unique_enum = format!(
            "unique enum UErrEnum {{ Big(Bytes), Small }}\nimpl Error for UErrEnum {{ code: \"E_UE\", retryable: false, personal: false }}\n{tail}\
             fn mk(): Result[UErrEnum, Handle[Int]] with Spawn {{ let h = spawn helper(2); Ok(h) }}\n\
             fn use2(r: Result[UErrEnum, Handle[Int]], n: Int): Int with Suspend {{ discard r; n }}\n\
             pub fn main() with Spawn, Suspend {{\n    let (tx, rx) = channel(1, Block);\n    discard send(tx, 5);\n    print(use2(mk(), recv(rx)));\n}}\n"
        );
        let e0119_enum = matches!(crate::front_end(&unique_enum), Err(errs) if errs.iter().any(|m| m.starts_with("error[E0119]")));
        let backstop_enum_errs = verify_rewritten_unchecked(&unique_enum);
        let backstop_enum = backstop_enum_errs.iter().any(|m| m.contains("is live across the suspension"));
        assert!(e0119_enum, "checker must refuse Result[UErrEnum, Handle[Int]] with E0119");
        assert!(backstop_enum, "MIR suspend backstop must refuse Result[UErrEnum, Handle[Int]]: {:?}", backstop_enum_errs);

        let plain = format!(
            "enum AppError {{ Refused }}\nimpl Error for AppError {{ code: \"E_A\", retryable: false, personal: false }}\n{tail}\
             fn mk(): Result[AppError, Handle[Int]] with Spawn {{ let h = spawn helper(2); Ok(h) }}\n\
             fn use2(r: Result[AppError, Handle[Int]], n: Int): Int with Suspend {{ discard r; n }}\n\
             pub fn main() with Spawn, Suspend {{\n    let (tx, rx) = channel(1, Block);\n    discard send(tx, 5);\n    print(use2(mk(), recv(rx)));\n}}\n"
        );
        assert!(crate::front_end(&plain).is_ok(), "checker must accept plain Result[AppError, Handle[Int]]");
        let plain_errs = verify_rewritten_unchecked(&plain);
        assert!(!plain_errs.iter().any(|m| m.contains("is live across the suspension")), "backstop must accept plain Result[AppError, Handle[Int]]: {:?}", plain_errs);

        let join_unique = format!(
            "unique type UErr {{ b: Bytes }}\nimpl Error for UErr {{ code: \"E_U\", retryable: false, personal: false }}\n{tail}\
             fn mk(): Result[UErr, Handle[Int]] with Spawn {{ let h = spawn helper(2); Ok(h) }}\n\
             fn use2(r: Result[UErr, Handle[Int]], n: Int): Int with Suspend {{ discard r; n }}\n\
             pub fn main() with Spawn, Suspend {{\n    let h2 = spawn helper(3);\n    print(use2(mk(), h2.join()));\n}}\n"
        );
        let e0119_join = matches!(crate::front_end(&join_unique), Err(errs) if errs.iter().any(|m| m.starts_with("error[E0119]")));
        let backstop_join_errs = verify_rewritten_unchecked(&join_unique);
        let backstop_join = backstop_join_errs.iter().any(|m| m.contains("is live across the suspension"));
        assert!(e0119_join && backstop_join, "join suspension: e0119={e0119_join}, backstop={backstop_join_errs:?}");
    }
}
