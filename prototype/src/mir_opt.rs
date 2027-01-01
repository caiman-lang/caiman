//! MIR-O0 passes (lane 017, step 4): dead block removal and copy propagation, then (lane 139) the check elimination of
//! `eliminate_checks`, which deletes the `Check(Bounds)` and `Check(Overflow)` statements it can prove. They exist to prove the plumbing: the
//! lowered program, the passes, the verifier and the executor must compose, and the differential test runs the whole
//! corpus through them (`CAIMAN_MIR_OPT=1`). They are not part of any build: no backend consumes MIR yet, and there is
//! no inliner.
//!
//! Both passes keep the `ticks` of what they delete (they move to the next instruction), so the deadline accounting
//! of an optimised program stays exact.

use crate::mir::*;
use std::collections::HashMap;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct OptStats {
    pub blocks_removed: usize,
    pub copies_removed: usize,
    /// Static checks the range pass proved and deleted, by kind (lane 139).
    pub bounds_removed: usize,
    pub overflow_removed: usize,
}

pub fn optimize(p: &mut MirProgram) -> OptStats {
    let mut st = OptStats::default();
    let mut has_checks = false;
    for f in &mut p.fns {
        st.copies_removed += copy_propagate(f);
        st.copies_removed += retarget_defs(f);
        st.blocks_removed += remove_dead_blocks(f);
        has_checks |= f.blocks.iter().any(|b| b.stmts.iter().any(|s| matches!(s.kind, StmtKind::Check(_))));
    }
    if has_checks {
        let ro = readonly_var_params(p);
        for f in &mut p.fns {
            let (b, o) = eliminate_checks_with(f, Some(&ro));
            st.bounds_removed += b;
            st.overflow_removed += o;
        }
    }
    st
}

/// How many `Check(Bounds)` and `Check(Overflow)` statements the program holds.
pub fn count_checks(p: &MirProgram) -> (usize, usize) {
    let (mut b, mut o) = (0, 0);
    for f in &p.fns {
        for blk in &f.blocks {
            for s in &blk.stmts {
                match &s.kind {
                    StmtKind::Check(Check::Bounds { .. }) => b += 1,
                    StmtKind::Check(Check::Overflow { .. }) => o += 1,
                    _ => {}
                }
            }
        }
    }
    (b, o)
}

/// Removes the blocks no path from the entry reaches and renumbers the rest. Returns how many went.
pub fn remove_dead_blocks(f: &mut MirFn) -> usize {
    let n = f.blocks.len();
    let mut seen = vec![false; n];
    let mut stack = vec![0usize];
    while let Some(b) = stack.pop() {
        if seen[b] {
            continue;
        }
        seen[b] = true;
        stack.extend(f.blocks[b].term.successors());
    }
    let removed = seen.iter().filter(|s| !**s).count();
    if removed == 0 {
        return 0;
    }
    let mut map = vec![usize::MAX; n];
    let mut next = 0;
    for (i, s) in seen.iter().enumerate() {
        if *s {
            map[i] = next;
            next += 1;
        }
    }
    let old = std::mem::take(&mut f.blocks);
    for (i, mut b) in old.into_iter().enumerate() {
        if !seen[i] {
            continue;
        }
        match &mut b.term {
            Terminator::Goto(t) => *t = map[*t],
            Terminator::Branch { then, els, .. } => {
                *then = map[*then];
                *els = map[*els];
            }
            Terminator::Switch { arms, .. } => {
                for (_, t) in arms.iter_mut() {
                    *t = map[*t];
                }
            }
            Terminator::Call { target, .. } | Terminator::Suspend { target, .. } => *target = map[*target],
            Terminator::Return(_) | Terminator::Unreachable => {}
        }
        f.blocks.push(b);
    }
    removed
}

fn operands_mut<'a>(f: &'a mut MirFn, mut g: impl FnMut(&mut Operand)) {
    for b in &mut f.blocks {
        for s in &mut b.stmts {
            match &mut s.kind {
                StmtKind::Assign(_, r) => match r {
                    Rvalue::Use(o)
                    | Rvalue::Neg(_, o, _)
                    | Rvalue::Not(o)
                    | Rvalue::BitNot(_, o)
                    | Rvalue::Field(o, _)
                    | Rvalue::CellGet(o)
                    | Rvalue::Close(o) => g(o),
                    Rvalue::Bin { l, r, .. } => {
                        g(l);
                        g(r);
                    }
                    Rvalue::Record { fields, .. } => fields.iter_mut().for_each(|(_, o)| g(o)),
                    Rvalue::Variant { args, .. } | Rvalue::Builtin { args, .. } | Rvalue::Spawn { args, .. } => {
                        args.iter_mut().for_each(&mut g)
                    }
                    Rvalue::Decode { arg, .. } => g(arg),
                    Rvalue::NewArena { budget } => {
                        if let Some(o) = budget {
                            g(o)
                        }
                    }
                    Rvalue::ArenaCharge { arena, value, .. } => {
                        g(arena);
                        g(value);
                    }
                    Rvalue::WithClose { keep, .. } => {
                        if let Some(o) = keep {
                            g(o)
                        }
                    }
                    Rvalue::Payload { .. } | Rvalue::Static(_) | Rvalue::TakeVar(_) | Rvalue::Invalid(_) => {}
                },
                StmtKind::SetPath { value, .. } => g(value),
                StmtKind::Mutate { args, .. } => args.iter_mut().for_each(&mut g),
                StmtKind::Check(c) => match c {
                    Check::Overflow { l, r, .. } => {
                        g(l);
                        if let Some(r) = r {
                            g(r);
                        }
                    }
                    Check::Bounds { buf, idx, n, .. } => {
                        g(buf);
                        g(idx);
                        if let Some(n) = n {
                            g(n);
                        }
                    }
                },
                StmtKind::Drop(_) | StmtKind::ArenaEnd(_) => {}
            }
        }
        match &mut b.term {
            Terminator::Branch { cond, .. } => g(cond),
            Terminator::Return(o) => g(o),
            Terminator::Call { args, .. } | Terminator::Suspend { args, .. } => args.iter_mut().for_each(&mut g),
            Terminator::Goto(_) | Terminator::Switch { .. } | Terminator::Unreachable => {}
        }
    }
}

/// Locals used as places (not as operands): never replaced.
fn place_uses(f: &MirFn) -> Vec<LocalId> {
    let mut v = Vec::new();
    for b in &f.blocks {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Assign(_, Rvalue::Payload { of, .. }) => v.push(*of),
                StmtKind::Assign(_, Rvalue::TakeVar(l)) => v.push(*l),
                StmtKind::Assign(_, Rvalue::WithClose { local, .. }) => v.push(*local),
                StmtKind::SetPath { local, .. } | StmtKind::Mutate { local, .. } => v.push(*local),
                StmtKind::Drop(l) | StmtKind::ArenaEnd(l) => v.push(*l),
                _ => {}
            }
        }
        match &b.term {
            Terminator::Switch { scrut, .. } => v.push(*scrut),
            Terminator::Suspend { kind: SuspendKind::Io, callee, args, .. } => {
                if let Some(bi) = crate::interp::mutator_buffer(callee) {
                    if let Some(Operand::Copy(l) | Operand::Move(l)) = args.get(bi) {
                        v.push(*l);
                    }
                }
            }
            _ => {}
        }
    }
    v
}

/// Replaces a temp that only forwards another single-assignment temp (or a constant) by its source and deletes the
/// forwarding statement. Only the exact pairs are touched: `a = move b` read once as `move a`, and `a = const`.
pub fn copy_propagate(f: &mut MirFn) -> usize {
    let nl = f.locals.len();
    let mut defs = vec![0usize; nl];
    for d in defs.iter_mut().take(f.nparams) {
        *d += 1;
    }
    for b in &f.blocks {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Assign(d, _) | StmtKind::Mutate { dest: d, .. } => defs[*d] += 1,
                _ => {}
            }
        }
        if let Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } = &b.term {
            defs[*dest] += 1;
        }
    }
    let mut uses = vec![0usize; nl];
    {
        let mut count = |o: &mut Operand| {
            if let Operand::Copy(l) | Operand::Move(l) = o {
                uses[*l] += 1;
            }
        };
        operands_mut(f, &mut count);
    }
    for l in place_uses(f) {
        uses[l] += 2; // never a candidate
    }
    let mut replace: HashMap<LocalId, Operand> = HashMap::new();
    for b in &f.blocks {
        for s in &b.stmts {
            if let StmtKind::Assign(a, Rvalue::Use(src)) = &s.kind {
                if f.locals[*a].user || defs[*a] != 1 {
                    continue;
                }
                match src {
                    Operand::Const(_) if uses[*a] == 1 => {
                        replace.insert(*a, src.clone());
                    }
                    Operand::Move(b) if uses[*a] == 1 && !f.locals[*b].user && defs[*b] == 1 && *b >= f.nparams => {
                        replace.insert(*a, src.clone());
                    }
                    _ => {}
                }
            }
        }
    }
    if replace.is_empty() {
        return 0;
    }
    // Chains (`a = move b`, `b = move c`) resolve to the last source.
    let resolved: HashMap<LocalId, Operand> = replace
        .keys()
        .map(|&a| {
            let mut cur = replace[&a].clone();
            while let Operand::Move(b) = &cur {
                match replace.get(b) {
                    Some(next) => cur = next.clone(),
                    None => break,
                }
            }
            (a, cur)
        })
        .collect();
    operands_mut(f, |o| {
        if let Operand::Copy(l) | Operand::Move(l) = o {
            if let Some(r) = resolved.get(l) {
                // A use is replaced only when it was the exact `move a` / constant read the pair expects.
                match (&*o, r) {
                    (Operand::Move(_), _) | (Operand::Copy(_), Operand::Const(_)) => *o = r.clone(),
                    _ => {}
                }
            }
        }
    });
    // The use may have stayed (a `copy a`): only delete forwarding statements that no longer have a reader.
    let mut still = vec![0usize; nl];
    {
        let mut count = |o: &mut Operand| {
            if let Operand::Copy(l) | Operand::Move(l) = o {
                still[*l] += 1;
            }
        };
        operands_mut(f, &mut count);
    }
    let mut removed = 0;
    for b in &mut f.blocks {
        let mut carry: u16 = 0;
        let mut kept: Vec<Stmt> = Vec::with_capacity(b.stmts.len());
        for mut s in std::mem::take(&mut b.stmts) {
            let dead = matches!(&s.kind, StmtKind::Assign(a, Rvalue::Use(_)) if resolved.contains_key(a) && still[*a] == 0);
            if dead {
                carry += s.ticks;
                removed += 1;
                continue;
            }
            s.ticks += carry;
            carry = 0;
            kept.push(s);
        }
        b.ticks += carry;
        b.stmts = kept;
    }
    removed
}


fn mentions(s: &Stmt, l: LocalId) -> bool {
    let mut ops: Vec<&Operand> = Vec::new();
    let mut places: Vec<LocalId> = Vec::new();
    match &s.kind {
        StmtKind::Assign(d, r) => {
            places.push(*d);
            match r {
                Rvalue::Use(o) | Rvalue::Neg(_, o, _) | Rvalue::Not(o) | Rvalue::BitNot(_, o) | Rvalue::Field(o, _) | Rvalue::CellGet(o) | Rvalue::Close(o) => ops.push(o),
                Rvalue::Bin { l: a, r: b, .. } => {
                    ops.push(a);
                    ops.push(b);
                }
                Rvalue::Record { fields, .. } => ops.extend(fields.iter().map(|(_, o)| o)),
                Rvalue::Variant { args, .. } | Rvalue::Builtin { args, .. } | Rvalue::Spawn { args, .. } => ops.extend(args.iter()),
                Rvalue::Decode { arg, .. } => ops.push(arg),
                Rvalue::NewArena { budget } => ops.extend(budget.iter()),
                Rvalue::ArenaCharge { arena, value, .. } => {
                    ops.push(arena);
                    ops.push(value);
                }
                Rvalue::Payload { of, .. } => places.push(*of),
                Rvalue::TakeVar(x) => places.push(*x),
                Rvalue::WithClose { local, keep } => {
                    places.push(*local);
                    ops.extend(keep.iter());
                }
                Rvalue::Static(_) | Rvalue::Invalid(_) => {}
            }
        }
        StmtKind::SetPath { local, value, .. } => {
            places.push(*local);
            ops.push(value);
        }
        StmtKind::Mutate { dest, local, args, .. } => {
            places.push(*dest);
            places.push(*local);
            ops.extend(args.iter());
        }
        StmtKind::Check(c) => ops.extend(c.operands()),
        StmtKind::Drop(x) | StmtKind::ArenaEnd(x) => places.push(*x),
    }
    places.contains(&l) || ops.iter().any(|o| matches!(o, Operand::Copy(x) | Operand::Move(x) if *x == l))
}

/// `t = <rvalue>; u = move t` (or a call whose result is moved into `u` at the start of its target block) becomes
/// `u = <rvalue>`: the temp that only carried the value is gone. `t` must be a single-assignment temp read exactly here,
/// and nothing between its definition and the copy may touch `u`.
pub fn retarget_defs(f: &mut MirFn) -> usize {
    let nl = f.locals.len();
    let mut defs = vec![0usize; nl];
    for d in defs.iter_mut().take(f.nparams) {
        *d += 1;
    }
    let mut preds = vec![0usize; f.blocks.len()];
    for b in &f.blocks {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Assign(d, _) | StmtKind::Mutate { dest: d, .. } => defs[*d] += 1,
                _ => {}
            }
        }
        if let Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } = &b.term {
            defs[*dest] += 1;
        }
        for t in b.term.successors() {
            preds[t] += 1;
        }
    }
    let mut uses = vec![0usize; nl];
    {
        let mut count = |o: &mut Operand| {
            if let Operand::Copy(l) | Operand::Move(l) = o {
                uses[*l] += 1;
            }
        };
        operands_mut(f, &mut count);
    }
    for l in place_uses(f) {
        uses[l] += 2;
    }
    let ok_temp = |t: LocalId, f: &MirFn| !f.locals[t].user && defs[t] == 1 && uses[t] == 1 && t >= f.nparams;
    let mut removed = 0;
    for bi in 0..f.blocks.len() {
        let mut i = 0;
        while i < f.blocks[bi].stmts.len() {
            let (u, t) = match &f.blocks[bi].stmts[i].kind {
                StmtKind::Assign(u, Rvalue::Use(Operand::Move(t))) if ok_temp(*t, f) && *u != *t => (*u, *t),
                _ => {
                    i += 1;
                    continue;
                }
            };
            // The definition of `t`: an earlier statement of this block with nothing about `u` in between...
            let mut done = false;
            for j in (0..i).rev() {
                let hit_t = matches!(&f.blocks[bi].stmts[j].kind,
                    StmtKind::Assign(d, _) | StmtKind::Mutate { dest: d, .. } if *d == t);
                if hit_t {
                    if let StmtKind::Assign(d, _) | StmtKind::Mutate { dest: d, .. } = &mut f.blocks[bi].stmts[j].kind {
                        *d = u;
                    }
                    done = true;
                    break;
                }
                if mentions(&f.blocks[bi].stmts[j], u) {
                    break;
                }
            }
            // ...or the call that ends the only predecessor block, when the copy opens this block.
            if !done && i == 0 && preds[bi] == 1 {
                for pi in 0..f.blocks.len() {
                    if pi == bi {
                        continue;
                    }
                    if let Terminator::Call { dest, target, .. } | Terminator::Suspend { dest, target, .. } = &mut f.blocks[pi].term {
                        if *target == bi && *dest == t {
                            *dest = u;
                            done = true;
                        }
                    }
                }
            }
            if done {
                let ticks = f.blocks[bi].stmts[i].ticks;
                f.blocks[bi].stmts.remove(i);
                match f.blocks[bi].stmts.get_mut(i) {
                    Some(n) => n.ticks += ticks,
                    None => f.blocks[bi].ticks += ticks,
                }
                removed += 1;
            } else {
                i += 1;
            }
        }
    }
    removed
}

// ---- check elimination (lane 139, DECISIONS 106.139, docs/spec/CHECK_PRIMITIVES.md) -----------------------------------------
//
// Buffer stability per local (`def_count`, `escapes`, `reshaped`) and a flow-sensitive forward must-analysis per block
// tracking `x < rhs`, `nonneg`, and `bytes_len(b)` aliases (with read-only `var` callee summaries). When in doubt the check stays.

/// The comparison kind of a recorded `x + k < rhs` or `x + k <= rhs` fact (with `k >= 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CmpKind {
    Lt,
    Le,
}

/// The right side of a recorded comparison fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rhs {
    Local(LocalId),
    Const(i64),
}

/// `(x, k, cmp, rhs)` means `(x as i128) + (k as i128) < rhs` (for `Lt`) or `<= rhs` (for `Le`), with `k >= 0` and no wrap.
type Facts = Vec<(LocalId, i64, CmpKind, Rhs)>;

#[derive(Clone, PartialEq, Eq)]
struct FlowState {
    /// Comparison facts holding at this point.
    facts: Facts,
    /// Locals currently known to be `>= 0`.
    nonneg: Vec<bool>,
    /// Locals currently known to equal `bytes_len(b)` / `vec_len(b)` / `slice_len(b)`.
    len_of: Vec<Option<LocalId>>,
    /// Locals currently known to equal the `n` argument passed to `bytes_new(n)` for `buf` (allocated only when `has_bounds`).
    new_of: Vec<Option<LocalId>>,
    /// Locals currently known to equal `base + k` (`k >= 0`, exact non-wrapping `Int` sum; allocated only when `has_bounds`).
    add_const: Vec<Option<(LocalId, i64)>>,
    /// Locals currently known to hold integer constant `k` (`has_bounds`).
    const_val: Vec<Option<i64>>,
    /// Proven `k <= local` facts (`has_bounds`).
    const_le: Vec<(i64, LocalId)>,
    /// Root buffer local if this local was copied/moved from another buffer local (`has_bounds`).
    buf_root: Vec<Option<LocalId>>,
}

impl FlowState {
    fn empty(nl: usize, has_bounds: bool) -> Self {
        Self {
            facts: Vec::new(),
            nonneg: if has_bounds { vec![false; nl] } else { Vec::new() },
            len_of: if has_bounds { vec![None; nl] } else { Vec::new() },
            new_of: if has_bounds { vec![None; nl] } else { Vec::new() },
            add_const: if has_bounds { vec![None; nl] } else { Vec::new() },
            const_val: if has_bounds { vec![None; nl] } else { Vec::new() },
            const_le: Vec::new(),
            buf_root: if has_bounds { vec![None; nl] } else { Vec::new() },
        }
    }

    fn meet(&self, other: &Self) -> Self {
        let facts = self.facts.iter().filter(|x| other.facts.contains(x)).cloned().collect();
        let nonneg = self.nonneg.iter().zip(&other.nonneg).map(|(&a, &b)| a && b).collect();
        let len_of = self.len_of.iter().zip(&other.len_of).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let new_of = self.new_of.iter().zip(&other.new_of).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let add_const = self.add_const.iter().zip(&other.add_const).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let const_val = self.const_val.iter().zip(&other.const_val).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let const_le = self.const_le.iter().filter(|x| other.const_le.contains(x)).cloned().collect();
        let buf_root = self.buf_root.iter().zip(&other.buf_root).map(|(&a, &b)| if a == b { a } else { None }).collect();
        Self { facts, nonneg, len_of, new_of, add_const, const_val, const_le, buf_root }
    }
}

/// For each `(bi, si)` statement `t = take_var l`, returns `(callee, arg_idx)` when `t` has one definition and its
/// single use is as argument `arg_idx` of `f.blocks[bi].term` (`Call` or `Suspend`).
fn take_var_call_targets(f: &MirFn) -> HashMap<(usize, usize), (String, usize)> {
    let nl = f.locals.len();
    let mut defs = vec![0usize; nl];
    for d in defs.iter_mut().take(f.nparams) {
        *d += 1;
    }
    let mut uses = vec![0usize; nl];
    let count_ops = |ops: &[&Operand], uses: &mut [usize]| {
        for o in ops {
            if let Operand::Copy(l) | Operand::Move(l) = o {
                uses[*l] += 1;
            }
        }
    };
    for b in &f.blocks {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Assign(d, r) => {
                    defs[*d] += 1;
                    count_ops(&r.operands(), &mut uses);
                }
                StmtKind::SetPath { value, .. } => count_ops(&[value], &mut uses),
                StmtKind::Mutate { dest, args, .. } => {
                    defs[*dest] += 1;
                    for a in args {
                        if let Operand::Copy(l) | Operand::Move(l) = a {
                            uses[*l] += 1;
                        }
                    }
                }
                StmtKind::Check(c) => count_ops(&c.operands(), &mut uses),
                StmtKind::Drop(_) | StmtKind::ArenaEnd(_) => {}
            }
        }
        if let Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } = &b.term {
            defs[*dest] += 1;
        }
        count_ops(&b.term.operands(), &mut uses);
    }
    for l in place_uses(f) {
        uses[l] += 2;
    }
    let mut out = HashMap::new();
    for (bi, b) in f.blocks.iter().enumerate() {
        let (callee, args) = match &b.term {
            Terminator::Call { callee, args, .. } | Terminator::Suspend { callee, args, .. } => (callee, args),
            _ => continue,
        };
        for (si, s) in b.stmts.iter().enumerate() {
            if let StmtKind::Assign(t, Rvalue::TakeVar(_)) = &s.kind {
                if defs[*t] == 1 && uses[*t] == 1 {
                    if let Some(arg_idx) = args.iter().position(|o| matches!(o, Operand::Copy(x) | Operand::Move(x) if x == t)) {
                        out.insert((bi, si), (callee.clone(), arg_idx));
                    }
                }
            }
        }
    }
    out
}

/// Interprocedural summary: for each uniquely-named function, which parameters (`0..nparams`) are never written, moved,
/// mutated, dropped, or forwarded to a non-read-only `var` parameter.
fn readonly_var_params(p: &MirProgram) -> HashMap<String, Vec<bool>> {
    let mut name_to_idx: HashMap<&str, Option<usize>> = HashMap::new();
    for (fi, f) in p.fns.iter().enumerate() {
        name_to_idx.entry(f.name.as_str()).and_modify(|v| *v = None).or_insert(Some(fi));
    }
    let mut written: Vec<Vec<bool>> = p.fns.iter().map(|f| vec![false; f.nparams]).collect();
    let mut edges: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (fi, f) in p.fns.iter().enumerate() {
        let targets = take_var_call_targets(f);
        for (bi, b) in f.blocks.iter().enumerate() {
            for (si, s) in b.stmts.iter().enumerate() {
                let target = targets.get(&(bi, si));
                s.kind.root_events(&mut |l, _, e| {
                    if l >= f.nparams {
                        return;
                    }
                    match e {
                        RootEvent::Assigned | RootEvent::Moved | RootEvent::Changed(_) | RootEvent::Dropped => {
                            written[fi][l] = true;
                        }
                        RootEvent::Var => {
                            if let Some((callee, arg_idx)) = target {
                                if let Some(Some(gi)) = name_to_idx.get(callee.as_str()).copied() {
                                    if *arg_idx < p.fns[gi].nparams {
                                        edges.push((fi, l, gi, *arg_idx));
                                        return;
                                    }
                                }
                            }
                            written[fi][l] = true;
                        }
                    }
                });
                if let StmtKind::ArenaEnd(l) = &s.kind {
                    if *l < f.nparams {
                        written[fi][*l] = true;
                    }
                }
            }
            b.term.root_events(&mut |l, _, _| {
                if l < f.nparams {
                    written[fi][l] = true;
                }
            });
        }
    }
    loop {
        let mut changed = false;
        for &(fi, l, gi, arg_idx) in &edges {
            if !written[fi][l] && written[gi][arg_idx] {
                written[fi][l] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut out = HashMap::new();
    for (fi, f) in p.fns.iter().enumerate() {
        if matches!(name_to_idx.get(f.name.as_str()), Some(Some(_))) {
            out.insert(f.name.clone(), written[fi].iter().map(|&w| !w).collect());
        }
    }
    out
}

fn readonly_take_vars(f: &MirFn, ro: Option<&HashMap<String, Vec<bool>>>) -> std::collections::HashSet<(usize, usize)> {
    let Some(ro) = ro else { return std::collections::HashSet::new() };
    take_var_call_targets(f)
        .into_iter()
        .filter(|(_, (callee, arg_idx))| ro.get(callee.as_str()).and_then(|v| v.get(*arg_idx)).copied() == Some(true))
        .map(|(k, _)| k)
        .collect()
}

fn non_shrinking_bytes_mutate(name: &str) -> bool {
    matches!(
        name,
        "bytes_set"
            | "bytes_put_be"
            | "bytes_put_i16"
            | "bytes_put_i32"
            | "bytes_put_i64"
            | "bytes_put_text_int"
            | "bytes_copy"
            | "bytes_push_be"
            | "bytes_push_copy"
            | "vec_set"
            | "vec_swap"
    )
}

fn rhs_nonneg(r: &Rvalue, nonneg: &[bool]) -> bool {
    use crate::parser::BinOp::Add;
    match r {
        Rvalue::Use(o) => match o {
            Operand::Const(Const::Int(c)) => *c >= 0,
            Operand::Copy(y) | Operand::Move(y) => nonneg[*y],
            Operand::Const(_) => false,
        },
        Rvalue::Bin { op: Add, l, r, .. } => match (l, r) {
            (Operand::Copy(y) | Operand::Move(y), Operand::Const(Const::Int(k)))
            | (Operand::Const(Const::Int(k)), Operand::Copy(y) | Operand::Move(y))
                if *k >= 0 =>
            {
                nonneg[*y]
            }
            (Operand::Copy(y) | Operand::Move(y), Operand::Copy(z) | Operand::Move(z)) => nonneg[*y] && nonneg[*z],
            _ => false,
        },
        // `bytes_len`, `vec_len`, and `slice_len` are never negative.
        Rvalue::Builtin { name, args, .. } if matches!(name.as_str(), "bytes_len" | "vec_len" | "slice_len") && args.len() == 1 => true,
        _ => false,
    }
}

fn rhs_len(r: &Rvalue, len_of: &[Option<LocalId>]) -> Option<LocalId> {
    match r {
        Rvalue::Use(Operand::Copy(y) | Operand::Move(y)) => len_of[*y],
        Rvalue::Builtin { name, args, .. } if matches!(name.as_str(), "bytes_len" | "vec_len" | "slice_len") => match args.as_slice() {
            [Operand::Copy(b) | Operand::Move(b)] => Some(*b),
            _ => None,
        },
        _ => None,
    }
}

fn mentions_fact(fact: &(LocalId, i64, CmpKind, Rhs), d: LocalId) -> bool {
    fact.0 == d || fact.3 == Rhs::Local(d)
}

fn kill_buf_refs(b: LocalId, state: &mut FlowState) {
    let root = state.buf_root.get(b).copied().flatten().unwrap_or(b);
    let mut clear_set = vec![b];
    if root != b {
        clear_set.push(root);
    }
    for (idx, r) in state.buf_root.iter().enumerate() {
        if *r == Some(root) || *r == Some(b) {
            clear_set.push(idx);
        }
    }
    for slot in &mut state.len_of {
        if matches!(slot, Some(x) if clear_set.contains(x)) {
            *slot = None;
        }
    }
    for slot in &mut state.new_of {
        if matches!(slot, Some(x) if clear_set.contains(x)) {
            *slot = None;
        }
    }
}

fn kill_local(d: LocalId, state: &mut FlowState) {
    state.facts.retain(|f| !mentions_fact(f, d));
    state.const_le.retain(|&(_, y)| y != d);
    if !state.nonneg.is_empty() {
        state.nonneg[d] = false;
    }
    if !state.len_of.is_empty() {
        state.len_of[d] = None;
    }
    if !state.new_of.is_empty() {
        state.new_of[d] = None;
    }
    if !state.add_const.is_empty() {
        state.add_const[d] = None;
        for slot in &mut state.add_const {
            if matches!(slot, Some((base, _)) if *base == d) {
                *slot = None;
            }
        }
    }
    if !state.const_val.is_empty() {
        state.const_val[d] = None;
    }
    if !state.buf_root.is_empty() {
        kill_buf_refs(d, state);
        state.buf_root[d] = None;
    }
}

fn add_const_parts(l: &Operand, r: &Operand) -> Option<(LocalId, i64)> {
    match (l, r) {
        (Operand::Copy(y) | Operand::Move(y), Operand::Const(Const::Int(k)))
        | (Operand::Const(Const::Int(k)), Operand::Copy(y) | Operand::Move(y))
            if *k >= 0 =>
        {
            Some((*y, *k))
        }
        _ => None,
    }
}

/// What the statement does to the flow state: a defined local updates its `nonneg`/`len_of`/`new_of`/`add_const` from its
/// RHS and loses old comparison facts (a copy `d = x` inherits those of `x`); a non-read-only `take_var l` kills `l`'s
/// facts, `nonneg`, `len_of`, `new_of`, and `add_const` flow-sensitively (B-1897, lane 527 D2).
fn transfer(s: &Stmt, ro_take: bool, prev_add_ovf: &mut Option<(LocalId, i64)>, state: &mut FlowState) {
    let cur_ovf = *prev_add_ovf;
    *prev_add_ovf = None;
    match &s.kind {
        StmtKind::Check(Check::Overflow { op: crate::parser::BinOp::Add, ty: crate::parser::IntTy::Int, l, r: Some(r) }) => {
            if !state.add_const.is_empty() {
                *prev_add_ovf = add_const_parts(l, r);
            }
        }
        StmtKind::Assign(d, r) => {
            if let Rvalue::TakeVar(l) = r {
                if !ro_take {
                    kill_local(*l, state);
                }
            } else {
                for op in r.operands() {
                    if let Operand::Move(m) = op {
                        kill_buf_refs(*m, state);
                    }
                }
            }
            let new_nonneg = !state.nonneg.is_empty() && rhs_nonneg(r, &state.nonneg);
            let new_len = if state.len_of.is_empty() { None } else { rhs_len(r, &state.len_of) };
            let new_new_of = if state.new_of.is_empty() {
                None
            } else if let Rvalue::Use(Operand::Copy(y) | Operand::Move(y)) = r {
                state.new_of[*y]
            } else {
                None
            };
            let new_const_val = if state.const_val.is_empty() {
                None
            } else {
                match r {
                    Rvalue::Use(Operand::Const(Const::Int(k))) => Some(*k),
                    Rvalue::Use(Operand::Copy(y) | Operand::Move(y)) => state.const_val[*y],
                    _ => None,
                }
            };
            let new_buf_root = if state.buf_root.is_empty() {
                None
            } else if let Rvalue::Use(Operand::Copy(y) | Operand::Move(y)) = r {
                Some(state.buf_root[*y].unwrap_or(*y))
            } else {
                None
            };
            let new_add_const = if state.add_const.is_empty() {
                None
            } else {
                match r {
                    Rvalue::Use(Operand::Copy(y) | Operand::Move(y)) => state.add_const[*y],
                    Rvalue::Bin { op: crate::parser::BinOp::Add, ty: crate::parser::IntTy::Int, l, r, checked } => {
                        add_const_parts(l, r).and_then(|(y, k)| {
                            if *checked || cur_ovf == Some((y, k)) {
                                if let Some((b0, k0)) = state.add_const[y] {
                                    k0.checked_add(k).map(|ks| (b0, ks))
                                } else {
                                    Some((y, k))
                                }
                            } else {
                                None
                            }
                        })
                    }
                    _ => None,
                }
            };
            let mut inherit: Facts = Vec::new();
            if let Rvalue::Use(Operand::Copy(x) | Operand::Move(x)) = r {
                if x != d {
                    inherit = state
                        .facts
                        .iter()
                        .filter(|f| f.0 == *x && f.3 != Rhs::Local(*d))
                        .map(|f| (*d, f.1, f.2, f.3))
                        .collect();
                    if !state.len_of.is_empty() {
                        inherit.push((*d, 0, CmpKind::Le, Rhs::Local(*x)));
                    }
                }
            }
            if let Some(c) = new_const_val {
                for &(k, y) in &state.const_le {
                    if c <= k && y != *d {
                        inherit.push((*d, 0, CmpKind::Le, Rhs::Local(y)));
                    }
                }
            }
            kill_local(*d, state);
            if !inherit.is_empty() {
                state.facts.extend(inherit);
                state.facts.sort();
                state.facts.dedup();
            }
            if !state.nonneg.is_empty() {
                state.nonneg[*d] = new_nonneg;
            }
            if !state.len_of.is_empty() {
                state.len_of[*d] = new_len;
            }
            if !state.const_val.is_empty() {
                state.const_val[*d] = new_const_val;
            }
            if !state.buf_root.is_empty() {
                state.buf_root[*d] = new_buf_root;
            }
            if !state.new_of.is_empty() {
                state.new_of[*d] = new_new_of;
                if let Rvalue::Builtin { name, args, .. } = r {
                    if name == "bytes_new" {
                        if let [Operand::Copy(n) | Operand::Move(n)] = args.as_slice() {
                            if *n != *d {
                                state.new_of[*n] = Some(*d);
                            }
                        }
                    } else if name == "vec_fill" {
                        if let [Operand::Copy(n) | Operand::Move(n), _] = args.as_slice() {
                            if *n != *d {
                                state.new_of[*n] = Some(*d);
                            }
                        }
                    } else if name == "slice" {
                        if let [_, _, Operand::Copy(n) | Operand::Move(n)] = args.as_slice() {
                            if *n != *d {
                                state.new_of[*n] = Some(*d);
                            }
                        }
                    }
                }
            }
            if !state.add_const.is_empty() {
                if let Some((base, k)) = new_add_const {
                    if base != *d {
                        state.add_const[*d] = Some((base, k));
                    }
                }
            }
        }
        StmtKind::Mutate { dest, local, name, .. } => {
            kill_local(*dest, state);
            if !non_shrinking_bytes_mutate(name) {
                kill_buf_refs(*local, state);
            }
        }
        StmtKind::Drop(l) => kill_buf_refs(*l, state),
        _ => {}
    }
}

#[derive(Default)]
struct EdgeGen {
    facts: Facts,
    nonneg: Vec<LocalId>,
    const_le: Vec<(i64, LocalId)>,
}

/// The facts a conditional branch adds on its two edges, from the comparison that computed its condition in this block.
fn branch_facts(b: &Block, f: &MirFn, cur: &FlowState, has_bounds: bool) -> Option<(EdgeGen, EdgeGen)> {
    use crate::parser::BinOp::*;
    let Terminator::Branch { cond: Operand::Copy(c) | Operand::Move(c), then, els } = &b.term else { return None };
    if then == els {
        return None;
    }
    let mut found = None;
    for (i, s) in b.stmts.iter().enumerate() {
        if let StmtKind::Assign(d, Rvalue::Bin { op: op @ (Lt | Le | Gt | Ge), ty, l, r, .. }) = &s.kind {
            if d == c {
                found = Some((i, *op, *ty, l, r));
            }
        }
    }
    let (i, op, ty, l, r) = found?;
    if ty == crate::parser::IntTy::Float {
        return None;
    }
    let side = |o: &Operand| match o {
        Operand::Copy(x) | Operand::Move(x) => {
            if f.locals[*x].ty.as_ref().is_none_or(|t| crate::mir_verify::is_int_type(&t.name)) {
                Some(Rhs::Local(*x))
            } else {
                None
            }
        }
        Operand::Const(Const::Int(k)) => Some(Rhs::Const(*k)),
        _ => None,
    };
    let (side_l, side_r) = (side(l)?, side(r)?);
    // Nothing after the comparison may redefine the condition or an operand.
    for s in &b.stmts[i + 1..] {
        match &s.kind {
            StmtKind::Assign(d, r) => {
                if *d == *c || Rhs::Local(*d) == side_l || Rhs::Local(*d) == side_r {
                    return None;
                }
                if let Rvalue::TakeVar(l) = r {
                    if Rhs::Local(*l) == side_l || Rhs::Local(*l) == side_r {
                        return None;
                    }
                }
            }
            StmtKind::Mutate { dest, .. } => {
                if *dest == *c || Rhs::Local(*dest) == side_l || Rhs::Local(*dest) == side_r {
                    return None;
                }
            }
            _ => {}
        }
    }
    let (then_rel, els_rel) = match op {
        Lt => ((side_l, CmpKind::Lt, side_r), (side_r, CmpKind::Le, side_l)),
        Le => ((side_l, CmpKind::Le, side_r), (side_r, CmpKind::Lt, side_l)),
        Gt => ((side_r, CmpKind::Lt, side_l), (side_l, CmpKind::Le, side_r)),
        Ge => ((side_r, CmpKind::Le, side_l), (side_l, CmpKind::Lt, side_r)),
        _ => unreachable!(),
    };
    let gen_for = |(a, cmp, rhs): (Rhs, CmpKind, Rhs)| -> EdgeGen {
        let mut g = EdgeGen::default();
        if !has_bounds && cmp != CmpKind::Lt {
            return g;
        }
        if let Rhs::Local(x) = a {
            g.facts.push((x, 0, cmp, rhs));
            if has_bounds {
                if let Some((base, k)) = cur.add_const[x] {
                    g.facts.push((base, k, cmp, rhs));
                }
            }
        }
        if has_bounds {
            let const_lhs = match a {
                Rhs::Const(v) => Some(v),
                Rhs::Local(x) => cur.const_val.get(x).copied().flatten(),
            };
            if let (Some(v), Rhs::Local(y)) = (const_lhs, rhs) {
                match cmp {
                    CmpKind::Le => g.const_le.push((v, y)),
                    CmpKind::Lt if v < i64::MAX => g.const_le.push((v + 1, y)),
                    _ => {}
                }
            }
            if let Rhs::Local(y) = rhs {
                let is_nonneg = match a {
                    Rhs::Const(v) => (cmp == CmpKind::Le && v >= 0) || (cmp == CmpKind::Lt && v >= -1),
                    Rhs::Local(x) => cur.nonneg[x],
                };
                if is_nonneg {
                    g.nonneg.push(y);
                }
            }
        }
        g
    };
    Some((gen_for(then_rel), gen_for(els_rel)))
}

/// The flow state holding at the start of each block, `None` for a block no path reaches.
fn guard_facts(f: &MirFn, ro_take_vars: &std::collections::HashSet<(usize, usize)>, has_bounds: bool) -> Vec<Option<FlowState>> {
    let n = f.blocks.len();
    let nl = f.locals.len();
    let mut inn: Vec<Option<FlowState>> = vec![None; n];
    inn[0] = Some(FlowState::empty(nl, has_bounds));
    let mut work = vec![0usize];
    while let Some(bi) = work.pop() {
        let Some(start) = inn[bi].clone() else { continue };
        let blk = &f.blocks[bi];
        let mut cur = start;
        let mut prev_add_ovf = None;
        for (si, s) in blk.stmts.iter().enumerate() {
            transfer(s, ro_take_vars.contains(&(bi, si)), &mut prev_add_ovf, &mut cur);
        }
        match &blk.term {
            Terminator::Call { dest, args, .. } => {
                for o in args {
                    if let Operand::Move(m) = o {
                        kill_buf_refs(*m, &mut cur);
                    }
                }
                kill_local(*dest, &mut cur);
            }
            Terminator::Suspend { kind, dest, callee, args, .. } => {
                for o in args {
                    if let Operand::Move(m) = o {
                        kill_buf_refs(*m, &mut cur);
                    }
                }
                kill_local(*dest, &mut cur);
                if *kind == SuspendKind::Io {
                    if let Some(bi) = crate::interp::mutator_buffer(callee) {
                        if let Some(Operand::Copy(l) | Operand::Move(l)) = args.get(bi) {
                            kill_local(*l, &mut cur);
                        }
                    }
                }
            }
            _ => {}
        }
        let edge = branch_facts(blk, f, &cur, has_bounds);
        let succs: Vec<(BlockId, Option<EdgeGen>)> = match (&blk.term, edge) {
            (Terminator::Branch { then, els, .. }, Some((t, e))) => vec![(*then, Some(t)), (*els, Some(e))],
            (t, _) => t.successors().into_iter().map(|b| (b, None)).collect(),
        };
        for (to, gen) in succs {
            let mut out = cur.clone();
            if let Some(g) = gen {
                for y in g.nonneg {
                    out.nonneg[y] = true;
                }
                if !g.facts.is_empty() {
                    out.facts.extend(g.facts);
                    out.facts.sort();
                    out.facts.dedup();
                }
                if !g.const_le.is_empty() {
                    out.const_le.extend(g.const_le);
                    out.const_le.sort();
                    out.const_le.dedup();
                }
            }
            let new = match &inn[to] {
                None => out,
                Some(old) => old.meet(&out),
            };
            if inn[to].as_ref() != Some(&new) {
                inn[to] = Some(new);
                work.push(to);
            }
        }
    }
    inn
}

/// Deletes the checks the facts prove. Returns the (bounds, overflow) counts removed. Their ticks move to the next
/// instruction, like those of the other passes.
#[allow(dead_code)]
pub fn eliminate_checks(f: &mut MirFn) -> (usize, usize) {
    eliminate_checks_with(f, None)
}

fn bounds_proved(state: &FlowState, b: LocalId, idx: LocalId, w: i64) -> bool {
    if w < 0 {
        return false;
    }
    let w128 = w as i128;
    let check_base = |base: LocalId, k: i64| -> bool {
        if k < 0 || !state.nonneg[base] {
            return false;
        }
        let Some(need) = (k as i128).checked_add(w128) else { return false };
        if need > i64::MAX as i128 {
            return false;
        }
        state.facts.iter().any(|&(a, cap_k, cmp, rhs)| {
            if a != base || cap_k < 0 {
                return false;
            }
            let Rhs::Local(h) = rhs else { return false };
            let slack = match cmp {
                CmpKind::Le => cap_k as i128,
                CmpKind::Lt => (cap_k as i128) + 1,
            };
            if need > slack {
                return false;
            }
            let is_buf_len = |lid: LocalId| state.len_of[lid] == Some(b) || (!state.new_of.is_empty() && state.new_of[lid] == Some(b));
            if is_buf_len(h) {
                return true;
            }
            // One-hop transitivity: `base + need <= u` and `u <= len(b)` (e.g. `min(len, k)` tightened bounds).
            state.facts.iter().any(|&(u2, cap_h, _, rhs_h)| {
                u2 == h && cap_h >= 0 && matches!(rhs_h, Rhs::Local(len_id) if is_buf_len(len_id))
            })
        })
    };
    if check_base(idx, 0) {
        return true;
    }
    if let Some(&(base, k)) = state.add_const.get(idx).and_then(|x| x.as_ref()) {
        if check_base(base, k) {
            return true;
        }
    }
    false
}

/// Maximum `(blocks * locals)` state-matrix budget for `guard_facts` check elimination (~110 MiB max).
/// Functions above this budget safely skip check elimination (keeping all runtime checks intact) instead of risking OOM.
const MAX_OPT_GUARD_CELLS: usize = 2_000_000;

fn eliminate_checks_with(f: &mut MirFn, ro: Option<&HashMap<String, Vec<bool>>>) -> (usize, usize) {
    if f.blocks.len().saturating_mul(f.locals.len()) > MAX_OPT_GUARD_CELLS {
        return (0, 0);
    }
    let mut has_checks = false;
    let mut has_bounds = false;
    for b in &f.blocks {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Check(Check::Bounds { .. }) => {
                    has_checks = true;
                    has_bounds = true;
                }
                StmtKind::Check(_) => has_checks = true,
                _ => {}
            }
        }
    }
    if !has_checks {
        return (0, 0);
    }
    let ro_take_vars = readonly_take_vars(f, ro);
    let inn = guard_facts(f, &ro_take_vars, has_bounds);
    let (mut nb, mut no) = (0, 0);
    for bi in 0..f.blocks.len() {
        let Some(mut state) = inn[bi].clone() else { continue };
        let mut carry: u16 = 0;
        let mut prev_add_ovf = None;
        let mut kept: Vec<Stmt> = Vec::with_capacity(f.blocks[bi].stmts.len());
        for (si, mut s) in std::mem::take(&mut f.blocks[bi].stmts).into_iter().enumerate() {
            let remove = match &s.kind {
                StmtKind::Check(Check::Overflow { op: crate::parser::BinOp::Add, ty, l, r: Some(r) }) => {
                    // `x + 1` where `x < something` holds: the sum cannot pass the maximum of the type.
                    let x = match (l, r) {
                        (Operand::Copy(x), Operand::Const(Const::Int(1))) | (Operand::Const(Const::Int(1)), Operand::Copy(x)) => Some(*x),
                        _ => None,
                    };
                    let max = ty.range().1;
                    let ok = x.is_some_and(|x| {
                        state.facts.iter().any(|&(a, cap_k, cmp, rhs)| {
                            a == x
                                && cap_k == 0
                                && cmp == CmpKind::Lt
                                && (matches!(rhs, Rhs::Local(_)) || matches!(rhs, Rhs::Const(c) if (c as i128) <= max))
                        })
                    });
                    if ok {
                        no += 1;
                    }
                    ok
                }
                StmtKind::Check(Check::Bounds { op: BoundsOp::Get | BoundsOp::Set, buf: Operand::Copy(b), idx: Operand::Copy(i), n }) => {
                    let w = match n {
                        None => Some(1),
                        Some(Operand::Const(Const::Int(w))) => Some(*w),
                        _ => None,
                    };
                    let ok = w.is_some_and(|w| bounds_proved(&state, *b, *i, w));
                    if ok {
                        nb += 1;
                    }
                    ok
                }
                _ => false,
            };
            transfer(&s, ro_take_vars.contains(&(bi, si)), &mut prev_add_ovf, &mut state);
            if remove {
                carry += s.ticks;
                continue;
            }
            s.ticks += carry;
            carry = 0;
            kept.push(s);
        }
        f.blocks[bi].ticks += carry;
        f.blocks[bi].stmts = kept;
    }
    (nb, no)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower_src(src: &str) -> MirProgram {
        let prog = crate::parser::parse(src).expect("parses");
        let rep = crate::checker::check(&prog);
        crate::mir_lower::lower(&prog, &rep.inferred).0
    }

    const SRC: &str = "fn f(x: Int): Int { x + 1 }\npub fn main() { let a = f(2); let b = if a > 2 { a * 2 } else { 0 }; print(b) }";

    #[test]
    fn passes_remove_dead_blocks_and_copies_and_keep_the_program_valid() {
        let mut m = lower_src(SRC);
        let before = m.counts();
        assert!(crate::mir_verify::verify(&m).is_empty());
        let st = optimize(&mut m);
        assert!(st.blocks_removed > 0, "lowering leaves dead blocks: {:?}", st);
        assert!(st.copies_removed > 0, "lowering leaves forwarding copies: {:?}", st);
        let after = m.counts();
        assert!(after.1 < before.1 && after.2 < before.2, "{:?} {:?}", before, after);
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
    }

    #[test]
    fn optimised_program_prints_the_same_trace_and_spends_the_same_operations() {
        let prog = crate::parser::parse(SRC).expect("parses");
        let rep = crate::checker::check(&prog);
        let (m0, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        let mut m1 = m0.clone();
        optimize(&mut m1);
        let a = crate::interp::run_mir(&prog, &m0, None, Vec::new());
        let b = crate::interp::run_mir(&prog, &m1, None, Vec::new());
        let c = crate::interp::run(&prog);
        assert_eq!(a.trace, c.trace);
        assert_eq!(b.trace, c.trace);
        assert_eq!((a.ops, b.ops), (c.ops, c.ops));
    }

    #[test]
    fn dead_block_removal_renumbers_targets() {
        let mut m = lower_src("pub fn main() { let mut_free = 1; print(mut_free) }");
        let f = &mut m.fns[0];
        let n = f.blocks.len();
        remove_dead_blocks(f);
        assert!(f.blocks.len() <= n);
        for b in &f.blocks {
            for t in b.term.successors() {
                assert!(t < f.blocks.len());
            }
        }
    }

    #[test]
    fn pv1_eliminates_bytes_get_bounds_in_canonical_and_clamped_loops() {
        let cases = [
            "pub fn main() { var b = bytes_new(8); var i = 0; var s = 0; while i < bytes_len(b) { s = s + widen(bytes_get(b, i)); i = i + 1; } print(s) }",
            "pub fn main() { var b = bytes_new(8); let n = bytes_len(b); var i = 0; var s = 0; while i < n { s = s + widen(bytes_get(b, i)); i = i + 1; } print(s) }",
            "pub fn main() { var b = bytes_new(8); let n = bytes_len(b); let end = if n < 4 { n } else { 4 }; var i = 0; var s = 0; while i < end { s = s + widen(bytes_get(b, i)); i = i + 1; } print(s) }",
        ];
        for src in cases {
            let mut m = lower_src(src);
            assert!(
                m.fns[0].facts.ranges.iter().any(|r| matches!(r, crate::mir_hir::RangeFact::LoopBound { .. })),
                "expected LoopBound in {}",
                src
            );
            assert!(
                m.fns[0].facts.ranges.iter().any(|r| matches!(r, crate::mir_hir::RangeFact::ByteIndex { .. })),
                "expected ByteIndex in {}",
                src
            );
            let (b0, _) = count_checks(&m);
            assert!(b0 > 0, "expected initial Check::Bounds in {}", src);
            let st = optimize(&mut m);
            assert_eq!(st.bounds_removed, b0, "expected all bounds checks eliminated in {}: {:?}", src, st);
            assert_eq!(count_checks(&m).0, 0);
            assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new());
        }
    }

    #[test]
    fn pv1_eliminates_vec_and_slice_len_bounds_and_keeps_mutated_vec_checks() {
        fn synth_len_loop(len_builtin: &str, shrink_with: Option<&str>) -> MirFn {
            let mk_local = |name: &str, ty_name: &str, class: Class, user: bool| Local {
                name: name.to_string(),
                ty: Some(std::rc::Rc::new(crate::parser::Type {
                    name: ty_name.to_string(),
                    args: Vec::new(),
                    source: None,
                    region: None,
                })),
                class,
                user,
            };
            let locals = vec![
                mk_local("src", "Vec", Class::Unique, true),      // 0
                mk_local("n", "Int", Class::Plain, true),         // 1
                mk_local("i", "Int", Class::Plain, true),         // 2
                mk_local("cond", "Bool", Class::Plain, false),    // 3
                mk_local("next", "Int", Class::Plain, false),     // 4
                mk_local("elem", "Int", Class::Plain, false),     // 5
                mk_local("sink", "Unit", Class::Plain, false),    // 6
            ];
            let mut body_stmts = Vec::new();
            if let Some(mname) = shrink_with {
                body_stmts.push(Stmt {
                    kind: StmtKind::Mutate {
                        dest: 6,
                        local: 0,
                        path: Vec::new(),
                        name: mname.to_string(),
                        args: Vec::new(),
                        checked: false,
                    },
                    line: 3,
                    ticks: 1,
                });
            }
            body_stmts.push(Stmt {
                kind: StmtKind::Check(Check::Bounds {
                    op: BoundsOp::Get,
                    buf: Operand::Copy(0),
                    idx: Operand::Copy(2),
                    n: None,
                }),
                line: 4,
                ticks: 1,
            });
            body_stmts.push(Stmt {
                kind: StmtKind::Assign(
                    5,
                    Rvalue::Builtin {
                        name: "vec_index".to_string(),
                        args: vec![Operand::Copy(0), Operand::Copy(2)],
                        checked: false,
                    },
                ),
                line: 4,
                ticks: 1,
            });
            body_stmts.push(Stmt {
                kind: StmtKind::Assign(
                    4,
                    Rvalue::Bin {
                        op: crate::parser::BinOp::Add,
                        ty: crate::parser::IntTy::Int,
                        l: Operand::Copy(2),
                        r: Operand::Const(Const::Int(1)),
                        checked: false,
                    },
                ),
                line: 5,
                ticks: 1,
            });
            body_stmts.push(Stmt {
                kind: StmtKind::Assign(2, Rvalue::Use(Operand::Copy(4))),
                line: 5,
                ticks: 1,
            });
            let blocks = vec![
                Block {
                    stmts: vec![
                        Stmt {
                            kind: StmtKind::Assign(
                                1,
                                Rvalue::Builtin {
                                    name: len_builtin.to_string(),
                                    args: vec![Operand::Copy(0)],
                                    checked: false,
                                },
                            ),
                            line: 1,
                            ticks: 1,
                        },
                        Stmt {
                            kind: StmtKind::Assign(2, Rvalue::Use(Operand::Const(Const::Int(0)))),
                            line: 2,
                            ticks: 1,
                        },
                    ],
                    term: Terminator::Goto(1),
                    line: 1,
                    ticks: 0,
                },
                Block {
                    stmts: vec![Stmt {
                        kind: StmtKind::Assign(
                            3,
                            Rvalue::Bin {
                                op: crate::parser::BinOp::Lt,
                                ty: crate::parser::IntTy::Int,
                                l: Operand::Copy(2),
                                r: Operand::Copy(1),
                                checked: false,
                            },
                        ),
                        line: 2,
                        ticks: 1,
                    }],
                    term: Terminator::Branch { cond: Operand::Copy(3), then: 2, els: 3 },
                    line: 2,
                    ticks: 1,
                },
                Block {
                    stmts: body_stmts,
                    term: Terminator::Goto(1),
                    line: 4,
                    ticks: 1,
                },
                Block {
                    stmts: Vec::new(),
                    term: Terminator::Return(Operand::Const(Const::Unit)),
                    line: 6,
                    ticks: 1,
                },
            ];
            MirFn {
                name: "f".to_string(),
                nparams: 1,
                borrowed: vec![true],
                locals,
                blocks,
                facts: crate::mir_hir::FnFacts::default(),
                selects: Vec::new(),
            }
        }

        for len_fn in ["vec_len", "slice_len"] {
            let mut f = synth_len_loop(len_fn, None);
            let (nb, _) = eliminate_checks(&mut f);
            assert_eq!(nb, 1, "{} loop should eliminate Check::Bounds", len_fn);
        }

        let mut mutated = synth_len_loop("vec_len", Some("vec_clear"));
        let (nb_mut, _) = eliminate_checks(&mut mutated);
        assert_eq!(nb_mut, 0, "vec_clear in loop must retain Check::Bounds");
    }
}
