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
        has_checks |= f.blocks.iter().any(|b| b.stmts.iter().any(|s| stmt_has_any_check(&s.kind)));
    }
    if has_checks {
        let ro = readonly_var_params(p);
        let vp = len_preserving_vec_params(p);
        for f in &mut p.fns {
            let (b, o) = eliminate_checks_with(f, Some(&ro), Some(&vp));
            st.bounds_removed += b;
            st.overflow_removed += o;
        }
    }
    let _ = outline_nonsuspending_hot_loops(p);
    st
}

fn is_checked_vec_index(k: &StmtKind) -> bool {
    matches!(k, StmtKind::Assign(_, Rvalue::Builtin { name, checked: true, .. }) if name == "vec_index")
}

fn is_checked_vec_set(k: &StmtKind) -> bool {
    matches!(
        k,
        StmtKind::Mutate { path, name, args, checked: true, .. }
            if name == "vec_set"
                && path.is_empty()
                && !matches!(args.get(2), Some(Operand::Const(Const::Str(s))) if s.starts_with('\0'))
    )
}

fn stmt_has_bounds_check(k: &StmtKind) -> bool {
    matches!(k, StmtKind::Check(Check::Bounds { .. })) || is_checked_vec_index(k) || is_checked_vec_set(k)
}

fn stmt_has_any_check(k: &StmtKind) -> bool {
    matches!(k, StmtKind::Check(_)) || is_checked_vec_index(k) || is_checked_vec_set(k)
}

/// How many bounds (`Check(Bounds)`, checked `vec_index`, checked `vec_set`) and `Check(Overflow)` checks the program holds.
pub fn count_checks(p: &MirProgram) -> (usize, usize) {
    let (mut b, mut o) = (0, 0);
    for f in &p.fns {
        for blk in &f.blocks {
            for s in &blk.stmts {
                if stmt_has_bounds_check(&s.kind) {
                    b += 1;
                } else if matches!(s.kind, StmtKind::Check(Check::Overflow { .. })) {
                    o += 1;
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

const IV_TOP: (i64, i64) = (i64::MIN, i64::MAX);

fn is_i64_local(f: &MirFn, l: LocalId) -> bool {
    f.locals.get(l).and_then(|loc| loc.ty.as_ref()).is_some_and(|t| {
        let s = crate::mir_hir::strip(t);
        s.args.is_empty() && matches!(s.name.as_str(), "Int" | "Int64")
    })
}

fn is_any_int_local(f: &MirFn, l: LocalId) -> bool {
    f.locals.get(l).and_then(|loc| loc.ty.as_ref()).is_some_and(|t| {
        let s = crate::mir_hir::strip(t);
        s.args.is_empty() && crate::mir_verify::is_int_type(&s.name)
    })
}

#[derive(Clone, PartialEq, Eq)]
struct FlowState {
    /// Comparison facts holding at this point.
    facts: Facts,
    /// Closed signed 64-bit interval `[lo, hi]` (`lo <= hi`) for `Int`/`Int64` locals; `IV_TOP` otherwise.
    iv: Vec<(i64, i64)>,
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
    /// Exact constant length `c >= 0` of `Vec` container `v` (allocated only when `has_bounds`).
    vec_const_len: Vec<Option<i64>>,
    /// `Int` local `n` such that `len(v) == n` for `Vec` container `v` (allocated only when `has_bounds`).
    vec_var_len: Vec<Option<LocalId>>,
    /// `(base, k)` (`k >= 0`) such that `len(v) == base + k` for `Vec` container `v` (allocated only when `has_bounds`).
    vec_base_len: Vec<Option<(LocalId, i64)>>,
    /// `Vec` container `v` such that `h == len(v)` for `Int` local `h` (allocated only when `has_bounds`).
    vec_len_of: Vec<Option<LocalId>>,
}

impl FlowState {
    fn empty(nl: usize, has_bounds: bool) -> Self {
        Self {
            facts: Vec::new(),
            iv: vec![IV_TOP; nl],
            nonneg: vec![false; nl],
            len_of: if has_bounds { vec![None; nl] } else { Vec::new() },
            new_of: if has_bounds { vec![None; nl] } else { Vec::new() },
            add_const: if has_bounds { vec![None; nl] } else { Vec::new() },
            const_val: if has_bounds { vec![None; nl] } else { Vec::new() },
            const_le: Vec::new(),
            buf_root: if has_bounds { vec![None; nl] } else { Vec::new() },
            vec_const_len: if has_bounds { vec![None; nl] } else { Vec::new() },
            vec_var_len: if has_bounds { vec![None; nl] } else { Vec::new() },
            vec_base_len: if has_bounds { vec![None; nl] } else { Vec::new() },
            vec_len_of: if has_bounds { vec![None; nl] } else { Vec::new() },
        }
    }

    fn meet(&self, other: &Self, widen_backedge: bool) -> Self {
        let facts = self.facts.iter().filter(|x| other.facts.contains(x)).cloned().collect();
        let iv = self
            .iv
            .iter()
            .zip(&other.iv)
            .map(|(&(lo1, hi1), &(lo2, hi2))| {
                if widen_backedge {
                    let lo = if lo2 < lo1 {
                        if lo1 >= 0 && lo2 >= 0 { 0 } else { i64::MIN }
                    } else {
                        lo1
                    };
                    let hi = if hi2 > hi1 { i64::MAX } else { hi1 };
                    (lo, hi)
                } else {
                    (lo1.min(lo2), hi1.max(hi2))
                }
            })
            .collect();
        let nonneg = self.nonneg.iter().zip(&other.nonneg).map(|(&a, &b)| a && b).collect();
        let len_of = self.len_of.iter().zip(&other.len_of).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let new_of = self.new_of.iter().zip(&other.new_of).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let add_const = self.add_const.iter().zip(&other.add_const).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let const_val = self.const_val.iter().zip(&other.const_val).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let const_le = self.const_le.iter().filter(|x| other.const_le.contains(x)).cloned().collect();
        let buf_root = self.buf_root.iter().zip(&other.buf_root).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let vec_const_len = self.vec_const_len.iter().zip(&other.vec_const_len).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let vec_var_len = self.vec_var_len.iter().zip(&other.vec_var_len).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let vec_base_len = self.vec_base_len.iter().zip(&other.vec_base_len).map(|(&a, &b)| if a == b { a } else { None }).collect();
        let vec_len_of = self.vec_len_of.iter().zip(&other.vec_len_of).map(|(&a, &b)| if a == b { a } else { None }).collect();
        Self {
            facts,
            iv,
            nonneg,
            len_of,
            new_of,
            add_const,
            const_val,
            const_le,
            buf_root,
            vec_const_len,
            vec_var_len,
            vec_base_len,
            vec_len_of,
        }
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

/// Interprocedural summary: for each uniquely-named function, which parameters (`0..nparams`) preserve `Vec` length
/// (never reassigned, moved, dropped, or mutated by anything other than `vec_set` / `vec_swap` at `path.is_empty()`).
fn len_preserving_vec_params(p: &MirProgram) -> HashMap<String, Vec<bool>> {
    let mut name_to_idx: HashMap<&str, Option<usize>> = HashMap::new();
    for (fi, f) in p.fns.iter().enumerate() {
        name_to_idx.entry(f.name.as_str()).and_modify(|v| *v = None).or_insert(Some(fi));
    }
    let mut resizes: Vec<Vec<bool>> = p.fns.iter().map(|f| vec![false; f.nparams]).collect();
    let mut edges: Vec<(usize, usize, usize, usize)> = Vec::new();
    for (fi, f) in p.fns.iter().enumerate() {
        let targets = take_var_call_targets(f);
        for (bi, b) in f.blocks.iter().enumerate() {
            for (si, s) in b.stmts.iter().enumerate() {
                let target = targets.get(&(bi, si));
                s.kind.root_events(&mut |l, path, e| {
                    if l >= f.nparams {
                        return;
                    }
                    match e {
                        RootEvent::Assigned | RootEvent::Moved | RootEvent::Dropped => {
                            resizes[fi][l] = true;
                        }
                        RootEvent::Changed(name) => {
                            if !path.is_empty() || !matches!(name, "vec_set" | "vec_swap") {
                                resizes[fi][l] = true;
                            }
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
                            resizes[fi][l] = true;
                        }
                    }
                });
                if let StmtKind::ArenaEnd(l) = &s.kind {
                    if *l < f.nparams {
                        resizes[fi][*l] = true;
                    }
                }
            }
            b.term.root_events(&mut |l, _, _| {
                if l < f.nparams {
                    resizes[fi][l] = true;
                }
            });
        }
    }
    loop {
        let mut changed = false;
        for &(fi, l, gi, arg_idx) in &edges {
            if !resizes[fi][l] && resizes[gi][arg_idx] {
                resizes[fi][l] = true;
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
            out.insert(f.name.clone(), resizes[fi].iter().map(|&r| !r).collect());
        }
    }
    out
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

fn op_iv(o: &Operand, f: &MirFn, state: &FlowState) -> Option<(i64, i64)> {
    match o {
        Operand::Const(Const::Int(c)) => Some((*c, *c)),
        Operand::Copy(x) | Operand::Move(x) if is_i64_local(f, *x) => {
            let (mut lo, hi) = state.iv[*x];
            if !state.nonneg.is_empty() && state.nonneg[*x] && lo < 0 && hi >= 0 {
                lo = 0;
            }
            Some(if lo <= hi { (lo, hi) } else { IV_TOP })
        }
        _ => None,
    }
}

fn corners_op(op: crate::parser::BinOp, a: (i64, i64), b: (i64, i64)) -> Option<(i128, i128)> {
    use crate::parser::BinOp::*;
    let (a0, a1, b0, b1) = (a.0 as i128, a.1 as i128, b.0 as i128, b.1 as i128);
    let vals = match op {
        Add => [a0 + b0, a0 + b1, a1 + b0, a1 + b1],
        Sub => [a0 - b0, a0 - b1, a1 - b0, a1 - b1],
        Mul => [a0 * b0, a0 * b1, a1 * b0, a1 * b1],
        _ => return None,
    };
    let lo = *vals.iter().min().expect("4 corners");
    let hi = *vals.iter().max().expect("4 corners");
    Some((lo, hi))
}

fn rhs_iv(r: &Rvalue, f: &MirFn, state: &FlowState) -> (i64, i64) {
    use crate::parser::{BinOp::*, IntTy};
    match r {
        Rvalue::Use(o) => op_iv(o, f, state).unwrap_or(IV_TOP),
        Rvalue::Builtin { name, args, .. } if name == "bytes_len" && args.len() == 1 => (0, 268_435_456),
        Rvalue::Builtin { name, args, .. } if name == "vec_len" && args.len() == 1 => {
            if let [Operand::Copy(v) | Operand::Move(v)] = args.as_slice() {
                if let Some(c) = state.vec_const_len.get(*v).and_then(|x| *x) {
                    return (c, c);
                }
            }
            (0, i64::MAX)
        }
        Rvalue::Bin { op: op @ (Add | Sub | Mul), ty: IntTy::Int | IntTy::Int64, l, r, .. } => {
            if let (Some(ia), Some(ib)) = (op_iv(l, f, state), op_iv(r, f, state)) {
                if let Some((lo, hi)) = corners_op(*op, ia, ib) {
                    let clo = lo.max(i64::MIN as i128) as i64;
                    let chi = hi.min(i64::MAX as i128) as i64;
                    if clo <= chi {
                        return (clo, chi);
                    }
                }
            }
            IV_TOP
        }
        Rvalue::Bin { op: BitAnd, ty: IntTy::Int | IntTy::Int64, l, r, .. } => match (op_iv(l, f, state), op_iv(r, f, state)) {
            (Some((lo1, hi1)), Some((lo2, hi2))) if lo1 >= 0 && lo2 >= 0 => (0, hi1.min(hi2)),
            (Some((lo1, hi1)), _) if lo1 >= 0 => (0, hi1),
            (_, Some((lo2, hi2))) if lo2 >= 0 => (0, hi2),
            _ => IV_TOP,
        },
        Rvalue::Bin { op: Shr, ty: IntTy::Int | IntTy::Int64, l, r, .. } => {
            if let (Some((lo_l, hi_l)), Some((lo_k, hi_k))) = (op_iv(l, f, state), op_iv(r, f, state)) {
                if lo_l >= 0 && lo_k >= 0 && hi_k < 63 {
                    return (lo_l >> (hi_k as u32), hi_l >> (lo_k as u32));
                }
            }
            IV_TOP
        }
        Rvalue::Bin { op: Shl, ty: IntTy::Int | IntTy::Int64, l, r, .. } => {
            if let (Some((lo_l, hi_l)), Some((lo_k, hi_k))) = (op_iv(l, f, state), op_iv(r, f, state)) {
                if lo_l >= 0 && lo_k >= 0 && hi_k < 63 {
                    let max_sh = (hi_l as i128) << (hi_k as u32);
                    if max_sh <= i64::MAX as i128 {
                        return (lo_l << (lo_k as u32), max_sh as i64);
                    }
                }
            }
            IV_TOP
        }
        Rvalue::Bin { op: BitOr | BitXor, ty: IntTy::Int | IntTy::Int64, l, r, .. } => {
            if let (Some((lo1, _)), Some((lo2, _))) = (op_iv(l, f, state), op_iv(r, f, state)) {
                if lo1 >= 0 && lo2 >= 0 {
                    return (0, i64::MAX);
                }
            }
            IV_TOP
        }
        _ => IV_TOP,
    }
}

fn rhs_nonneg(r: &Rvalue, nonneg: &[bool]) -> bool {
    use crate::parser::BinOp::{Add, BitAnd, BitOr, BitXor, Shl, Shr};
    let op_nn = |o: &Operand| match o {
        Operand::Const(Const::Int(c)) => *c >= 0,
        Operand::Copy(y) | Operand::Move(y) => nonneg[*y],
        Operand::Const(_) => false,
    };
    match r {
        Rvalue::Use(o) => op_nn(o),
        Rvalue::Bin { op: Add | BitOr | BitXor, l, r, .. } => op_nn(l) && op_nn(r),
        Rvalue::Bin { op: BitAnd, ty: crate::parser::IntTy::Int | crate::parser::IntTy::Int64, l, r, .. } => op_nn(l) || op_nn(r),
        Rvalue::Bin { op: Shr, ty: crate::parser::IntTy::Int | crate::parser::IntTy::Int64, l, r, .. } => {
            op_nn(l) && matches!(r, Operand::Const(Const::Int(k)) if *k >= 0 && *k < 63)
        }
        Rvalue::Bin { op: Shl, ty: crate::parser::IntTy::Int | crate::parser::IntTy::Int64, l, r, .. } => {
            op_nn(l) && matches!(r, Operand::Const(Const::Int(0)))
        }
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

fn rhs_vec_len(r: &Rvalue, vec_len_of: &[Option<LocalId>]) -> Option<LocalId> {
    match r {
        Rvalue::Use(Operand::Copy(y) | Operand::Move(y)) => vec_len_of[*y],
        Rvalue::Builtin { name, args, .. } if name == "vec_len" => match args.as_slice() {
            [Operand::Copy(v) | Operand::Move(v)] => Some(*v),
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

fn kill_vec_container(v: LocalId, state: &mut FlowState) {
    if !state.vec_const_len.is_empty() {
        state.vec_const_len[v] = None;
    }
    if !state.vec_var_len.is_empty() {
        state.vec_var_len[v] = None;
    }
    if !state.vec_base_len.is_empty() {
        state.vec_base_len[v] = None;
    }
    if !state.vec_len_of.is_empty() {
        for slot in &mut state.vec_len_of {
            if *slot == Some(v) {
                *slot = None;
            }
        }
    }
}

fn kill_local(d: LocalId, state: &mut FlowState) {
    state.facts.retain(|f| !mentions_fact(f, d));
    state.const_le.retain(|&(_, y)| y != d);
    if !state.iv.is_empty() {
        state.iv[d] = IV_TOP;
    }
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
    if !state.vec_len_of.is_empty() {
        state.vec_len_of[d] = None;
    }
    if !state.vec_var_len.is_empty() {
        for slot in &mut state.vec_var_len {
            if *slot == Some(d) {
                *slot = None;
            }
        }
    }
    if !state.vec_base_len.is_empty() {
        for slot in &mut state.vec_base_len {
            if matches!(slot, Some((base, _)) if *base == d) {
                *slot = None;
            }
        }
    }
    kill_vec_container(d, state);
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

/// What the statement does to the flow state: a defined local updates its `iv`/`nonneg`/`len_of`/`new_of`/`add_const`
/// and `Vec` length facts from its RHS and loses old comparison facts (a copy `d = x` inherits those of `x`); a
/// non-read-only `take_var l` or length-changing `Vec` mutation kills `l`'s facts flow-sensitively (B-1897, B-2546).
fn transfer(
    s: &Stmt,
    ro_take: bool,
    vec_pres_take: bool,
    prev_add_ovf: &mut Option<(LocalId, i64)>,
    f: &MirFn,
    state: &mut FlowState,
) {
    let cur_ovf = *prev_add_ovf;
    *prev_add_ovf = None;
    match &s.kind {
        StmtKind::Check(Check::Overflow { op: crate::parser::BinOp::Add, ty: crate::parser::IntTy::Int, l, r: Some(r) }) => {
            if !state.add_const.is_empty() {
                *prev_add_ovf = add_const_parts(l, r);
            }
            for o in [l, r] {
                if let Operand::Move(m) = o {
                    kill_vec_container(*m, state);
                }
            }
        }
        StmtKind::Check(c) => {
            for o in c.operands() {
                if let Operand::Move(m) = o {
                    kill_vec_container(*m, state);
                }
            }
        }
        StmtKind::Assign(d, r) => {
            if let Rvalue::TakeVar(l) = r {
                if !ro_take {
                    let saved_vec = if vec_pres_take && !state.vec_const_len.is_empty() {
                        let holders: Vec<usize> = state
                            .vec_len_of
                            .iter()
                            .enumerate()
                            .filter_map(|(i, slot)| (*slot == Some(*l)).then_some(i))
                            .collect();
                        Some((
                            state.vec_const_len[*l],
                            state.vec_var_len[*l],
                            state.vec_base_len[*l],
                            holders,
                        ))
                    } else {
                        None
                    };
                    kill_local(*l, state);
                    if let Some((c_len, v_len, b_len, holders)) = saved_vec {
                        state.vec_const_len[*l] = c_len;
                        state.vec_var_len[*l] = v_len;
                        state.vec_base_len[*l] = b_len;
                        for h in holders {
                            state.vec_len_of[h] = Some(*l);
                        }
                    }
                }
            } else {
                for op in r.operands() {
                    if let Operand::Move(m) = op {
                        kill_buf_refs(*m, state);
                    }
                }
            }
            if let Rvalue::WithClose { local, .. } = r {
                kill_vec_container(*local, state);
            }
            let new_iv = if !state.iv.is_empty() && is_i64_local(f, *d) { rhs_iv(r, f, state) } else { IV_TOP };
            let new_nonneg = !state.nonneg.is_empty() && (rhs_nonneg(r, &state.nonneg) || (is_i64_local(f, *d) && new_iv.0 >= 0));
            let new_len = if state.len_of.is_empty() { None } else { rhs_len(r, &state.len_of) };
            let new_vec_len_of = if state.vec_len_of.is_empty() {
                None
            } else {
                rhs_vec_len(r, &state.vec_len_of).filter(|v| *v != *d)
            };
            let moved_vec_info = if !state.vec_const_len.is_empty() {
                if let Rvalue::Use(Operand::Move(src)) = r {
                    if *src != *d {
                        Some((
                            *src,
                            state.vec_const_len[*src],
                            state.vec_var_len[*src].filter(|n| *n != *d),
                            state.vec_base_len[*src].filter(|(b, _)| *b != *d),
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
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
                            if *checked || cur_ovf == Some((y, k)) || (new_iv != IV_TOP && op_iv(l, f, state).is_some_and(|ia| op_iv(r, f, state).is_some_and(|ib| corners_op(crate::parser::BinOp::Add, ia, ib).is_some_and(|(lo, hi)| lo >= i64::MIN as i128 && hi <= i64::MAX as i128)))) {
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
                        .filter(|fact| fact.0 == *x && fact.3 != Rhs::Local(*d))
                        .map(|fact| (*d, fact.1, fact.2, fact.3))
                        .collect();
                    if !state.len_of.is_empty() || (is_any_int_local(f, *d) && is_any_int_local(f, *x)) {
                        inherit.push((*d, 0, CmpKind::Le, Rhs::Local(*x)));
                    }
                }
            } else if let Rvalue::Bin {
                op: op @ (crate::parser::BinOp::Shr | crate::parser::BinOp::Sub),
                ty: crate::parser::IntTy::Int | crate::parser::IntTy::Int64,
                l: Operand::Copy(x) | Operand::Move(x),
                r,
                ..
            } = r
            {
                if is_i64_local(f, *d) && is_i64_local(f, *x) {
                    let non_increasing = if *op == crate::parser::BinOp::Shr {
                        let l_nn = state.nonneg[*x] || state.iv[*x].0 >= 0;
                        let r_nn = op_iv(r, f, state).is_some_and(|(lo_k, hi_k)| lo_k >= 0 && hi_k < 63);
                        l_nn && r_nn
                    } else {
                        op_iv(r, f, state).is_some_and(|(lo_k, _)| lo_k >= 0)
                    };
                    if non_increasing {
                        inherit = state
                            .facts
                            .iter()
                            .filter(|fact| fact.0 == *x && fact.3 != Rhs::Local(*d))
                            .map(|fact| (*d, fact.1, fact.2, fact.3))
                            .collect();
                        if x != d {
                            inherit.push((*d, 0, CmpKind::Le, Rhs::Local(*x)));
                        }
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
            for o in r.operands() {
                if let Operand::Move(m) = o {
                    if moved_vec_info.is_none_or(|(src, _, _, _)| src != *m) {
                        kill_vec_container(*m, state);
                    }
                }
            }
            kill_local(*d, state);
            if let Some((src, c_len, v_len, b_len)) = moved_vec_info {
                for slot in &mut state.vec_len_of {
                    if *slot == Some(src) {
                        *slot = Some(*d);
                    }
                }
                kill_vec_container(src, state);
                state.vec_const_len[*d] = c_len;
                state.vec_var_len[*d] = v_len;
                state.vec_base_len[*d] = b_len;
            }
            if !inherit.is_empty() {
                state.facts.extend(inherit);
                state.facts.sort();
                state.facts.dedup();
            }
            if !state.iv.is_empty() {
                let mut iv = new_iv;
                if new_nonneg && is_i64_local(f, *d) && iv.0 < 0 && iv.1 >= 0 {
                    iv.0 = 0;
                }
                state.iv[*d] = iv;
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
            if !state.vec_len_of.is_empty() {
                state.vec_len_of[*d] = new_vec_len_of;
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
            if !state.vec_const_len.is_empty() {
                if let Rvalue::Builtin { name, args, .. } = r {
                    match name.as_str() {
                        "vec_new" if args.is_empty() => {
                            state.vec_const_len[*d] = Some(0);
                        }
                        "vec_lit" => {
                            state.vec_const_len[*d] = Some(args.len() as i64);
                        }
                        "vec_fill" if args.len() == 2 => match &args[0] {
                            Operand::Const(Const::Int(c)) if *c >= 0 => {
                                state.vec_const_len[*d] = Some(*c);
                            }
                            Operand::Copy(n) | Operand::Move(n) => {
                                // `vec_fill(n, _)` traps if `n < 0`, so `n >= 0` holds afterwards.
                                state.nonneg[*n] = true;
                                if is_i64_local(f, *n) && state.iv[*n].0 < 0 && state.iv[*n].1 >= 0 {
                                    state.iv[*n].0 = 0;
                                }
                                if is_i64_local(f, *n) && state.iv[*n].0 == state.iv[*n].1 && state.iv[*n].0 >= 0 {
                                    state.vec_const_len[*d] = Some(state.iv[*n].0);
                                }
                                if *n != *d {
                                    state.vec_var_len[*d] = Some(*n);
                                    if let Some((base, k)) = state.add_const[*n] {
                                        if base != *d {
                                            state.vec_base_len[*d] = Some((base, k));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        },
                        _ => {}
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
        StmtKind::SetPath { local, value, .. } => {
            if let Operand::Move(m) = value {
                kill_vec_container(*m, state);
                kill_buf_refs(*m, state);
            }
            kill_vec_container(*local, state);
        }
        StmtKind::Mutate { dest, local, path, name, args, .. } => {
            for a in args {
                if let Operand::Move(m) = a {
                    kill_vec_container(*m, state);
                    kill_buf_refs(*m, state);
                }
            }
            if !non_shrinking_bytes_mutate(name) {
                kill_buf_refs(*local, state);
            }
            if !path.is_empty() || !matches!(name.as_str(), "vec_set" | "vec_swap") {
                kill_vec_container(*local, state);
            }
            kill_local(*dest, state);
        }
        StmtKind::Drop(l) => {
            kill_buf_refs(*l, state);
            kill_vec_container(*l, state);
        }
        StmtKind::ArenaEnd(l) => {
            kill_vec_container(*l, state);
        }
    }
}

#[derive(Default)]
struct EdgeGen {
    facts: Facts,
    nonneg: Vec<LocalId>,
    const_le: Vec<(i64, LocalId)>,
    iv_lo: Vec<(LocalId, i64)>,
    iv_hi: Vec<(LocalId, i64)>,
}

/// The facts a conditional branch adds on its two edges, from the comparison that computed its condition in this block.
fn branch_facts(b: &Block, f: &MirFn, cur: &FlowState, has_bounds: bool) -> Option<(EdgeGen, EdgeGen)> {
    use crate::parser::BinOp::*;
    let Terminator::Branch { cond: Operand::Copy(c0) | Operand::Move(c0), then, els } = &b.term else { return None };
    if then == els {
        return None;
    }
    // Follow a single-block copy/move chain `c0 = Use(prev)` back to the comparison temporary (e.g. LHS of `&&` / `||`).
    let mut cond_local = *c0;
    let mut alias_stop = b.stmts.len();
    for (idx, s) in b.stmts.iter().enumerate().rev() {
        if let StmtKind::Assign(d, r) = &s.kind {
            if *d == cond_local {
                if let Rvalue::Use(Operand::Copy(prev) | Operand::Move(prev)) = r {
                    cond_local = *prev;
                    alias_stop = idx;
                    continue;
                }
                break;
            }
        }
    }
    let mut found = None;
    for (i, s) in b.stmts[..alias_stop].iter().enumerate() {
        if let StmtKind::Assign(d, Rvalue::Bin { op: op @ (Lt | Le | Gt | Ge), ty, l, r, .. }) = &s.kind {
            if *d == cond_local {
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
            if f.locals[*x].ty.as_ref().is_none_or(|t| crate::mir_verify::is_int_type(&crate::mir_hir::strip(t).name)) {
                Some(Rhs::Local(*x))
            } else {
                None
            }
        }
        Operand::Const(Const::Int(k)) => Some(Rhs::Const(*k)),
        _ => None,
    };
    let (side_l, side_r) = (side(l)?, side(r)?);
    // Nothing after the comparison may redefine the condition or an operand (except the `c0 = Use(cond_local)` hop at `alias_stop`).
    for (off, s) in b.stmts[i + 1..].iter().enumerate() {
        let idx = i + 1 + off;
        match &s.kind {
            StmtKind::Assign(d, r) => {
                if idx == alias_stop && *d == *c0 {
                    // This is the traced `c0 = Use(cond_local)` copy; check operands aren't touched.
                } else if *d == *c0 || *d == cond_local {
                    return None;
                }
                if Rhs::Local(*d) == side_l || Rhs::Local(*d) == side_r {
                    return None;
                }
                if let Rvalue::TakeVar(l) = r {
                    if Rhs::Local(*l) == side_l || Rhs::Local(*l) == side_r {
                        return None;
                    }
                }
            }
            StmtKind::Mutate { dest, .. } => {
                if *dest == *c0 || *dest == cond_local || Rhs::Local(*dest) == side_l || Rhs::Local(*dest) == side_r {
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
    let local_iv = |x: LocalId| -> Option<(i64, i64)> {
        if !is_i64_local(f, x) {
            return None;
        }
        let (mut lo, hi) = cur.iv[x];
        if cur.nonneg[x] && lo < 0 && hi >= 0 {
            lo = 0;
        }
        Some(if lo <= hi { (lo, hi) } else { IV_TOP })
    };
    let gen_for = |(a, cmp, rhs): (Rhs, CmpKind, Rhs)| -> EdgeGen {
        let mut g = EdgeGen::default();
        if let Rhs::Local(x) = a {
            if has_bounds || cmp == CmpKind::Lt {
                g.facts.push((x, 0, cmp, rhs));
            }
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
        // Signed 64-bit interval refinement along this edge (`a < rhs` or `a <= rhs`).
        match (a, cmp, rhs) {
            (Rhs::Local(x), CmpKind::Lt, Rhs::Const(c)) if is_i64_local(f, x) && c > i64::MIN => {
                g.iv_hi.push((x, c - 1));
            }
            (Rhs::Local(x), CmpKind::Le, Rhs::Const(c)) if is_i64_local(f, x) => {
                g.iv_hi.push((x, c));
            }
            (Rhs::Const(c), CmpKind::Lt, Rhs::Local(y)) if is_i64_local(f, y) && c < i64::MAX => {
                g.iv_lo.push((y, c + 1));
            }
            (Rhs::Const(c), CmpKind::Le, Rhs::Local(y)) if is_i64_local(f, y) => {
                g.iv_lo.push((y, c));
            }
            (Rhs::Local(x), CmpKind::Lt, Rhs::Local(y)) => {
                if let (Some((lo_x, _)), Some((_, hi_y))) = (local_iv(x), local_iv(y)) {
                    if hi_y > i64::MIN {
                        g.iv_hi.push((x, hi_y - 1));
                    }
                    if lo_x < i64::MAX {
                        g.iv_lo.push((y, lo_x + 1));
                    }
                }
            }
            (Rhs::Local(x), CmpKind::Le, Rhs::Local(y)) => {
                if let (Some((lo_x, _)), Some((_, hi_y))) = (local_iv(x), local_iv(y)) {
                    g.iv_hi.push((x, hi_y));
                    g.iv_lo.push((y, lo_x));
                }
            }
            _ => {}
        }
        g
    };
    Some((gen_for(then_rel), gen_for(els_rel)))
}

/// The flow state holding at the start of each block, `None` for a block no path reaches.
fn guard_facts(
    f: &MirFn,
    ro_take_vars: &std::collections::HashSet<(usize, usize)>,
    vp_take_vars: &std::collections::HashSet<(usize, usize)>,
    has_bounds: bool,
) -> Vec<Option<FlowState>> {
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
            transfer(
                s,
                ro_take_vars.contains(&(bi, si)),
                vp_take_vars.contains(&(bi, si)),
                &mut prev_add_ovf,
                f,
                &mut cur,
            );
        }
        for o in blk.term.operands() {
            if let Operand::Move(m) = o {
                kill_vec_container(*m, &mut cur);
            }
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
                    if let Some(mbi) = crate::interp::mutator_buffer(callee) {
                        if let Some(Operand::Copy(l) | Operand::Move(l)) = args.get(mbi) {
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
                    if is_i64_local(f, y) && out.iv[y].0 < 0 && out.iv[y].1 >= 0 {
                        out.iv[y].0 = 0;
                    }
                }
                for (x, new_lo) in g.iv_lo {
                    if new_lo <= out.iv[x].1 {
                        out.iv[x].0 = out.iv[x].0.max(new_lo);
                    }
                    if out.iv[x].0 >= 0 {
                        out.nonneg[x] = true;
                    }
                }
                for (x, new_hi) in g.iv_hi {
                    if new_hi >= out.iv[x].0 {
                        out.iv[x].1 = out.iv[x].1.min(new_hi);
                    }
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
                Some(old) => old.meet(&out, to <= bi),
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
    eliminate_checks_with(f, None, None)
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

/// Proves `0 <= idx < len(v)` for `Vec` element read (`vec_index`) or write (`vec_set`) using flow-sensitive `Vec` length
/// facts, intervals `[lo, hi]`, and up to 3-hop transitive relational inequalities (`idx < size <= cap == len(v)`).
fn vec_bounds_proved(state: &FlowState, f: &MirFn, v: LocalId, idx_op: &Operand) -> bool {
    if state.vec_const_len.is_empty() {
        return false;
    }
    let const_len = state.vec_const_len[v];
    let mut targets: Vec<(LocalId, i64)> = Vec::new();
    if let Some(n) = state.vec_var_len[v] {
        targets.push((n, 0));
        if let Some((base, k)) = state.add_const[n] {
            targets.push((base, k));
        }
    }
    if let Some((base, k)) = state.vec_base_len[v] {
        targets.push((base, k));
    }
    for (h, slot) in state.vec_len_of.iter().enumerate() {
        if *slot == Some(v) {
            targets.push((h, 0));
            if let Some((base, k)) = state.add_const[h] {
                targets.push((base, k));
            }
        }
    }
    if const_len.is_none() && targets.is_empty() {
        return false;
    }

    match idx_op {
        Operand::Const(Const::Int(c)) => {
            if *c < 0 {
                return false;
            }
            if let Some(clen) = const_len {
                if *c < clen {
                    return true;
                }
            }
            let c128 = *c as i128;
            targets.iter().any(|&(t, extra)| {
                is_i64_local(f, t) && c128 < (state.iv[t].0 as i128) + (extra as i128)
            })
        }
        Operand::Copy(idx) | Operand::Move(idx) => {
            let idx = *idx;
            let idx_nonneg = state.nonneg[idx]
                || (is_i64_local(f, idx) && state.iv[idx].0 >= 0)
                || state
                    .add_const
                    .get(idx)
                    .and_then(|x| *x)
                    .is_some_and(|(base, k)| k >= 0 && (state.nonneg[base] || (is_i64_local(f, base) && state.iv[base].0 >= 0)));
            if !idx_nonneg {
                return false;
            }
            if let Some(clen) = const_len {
                if is_i64_local(f, idx) && state.iv[idx].1 < clen {
                    return true;
                }
            }
            let mut starts = vec![(idx, 0i64)];
            if let Some((base, k)) = state.add_const.get(idx).and_then(|x| *x) {
                if k >= 0 && (state.nonneg[base] || (is_i64_local(f, base) && state.iv[base].0 >= 0)) {
                    starts.push((base, k));
                }
            }
            for (start, k_idx) in starts {
                // Depth-3 search along `u <= next - edge_slack` (`edge_slack >= 0`) edges in `state.facts`.
                let check_node = |node: LocalId, total_slack: i128| -> bool {
                    if let Some(clen) = const_len {
                        if is_i64_local(f, node) && (state.iv[node].1 as i128) - total_slack + (k_idx as i128) < (clen as i128) {
                            return true;
                        }
                    }
                    targets.iter().any(|&(t, extra)| {
                        (node == t && total_slack >= (k_idx as i128) + 1 - (extra as i128))
                            || (is_i64_local(f, node)
                                && is_i64_local(f, t)
                                && (state.iv[node].1 as i128) - total_slack + (k_idx as i128)
                                    < (state.iv[t].0 as i128) + (extra as i128))
                    })
                };
                if check_node(start, 0) {
                    return true;
                }
                let edges_from = |u: LocalId| -> Vec<(LocalId, i128)> {
                    let mut out = Vec::new();
                    for &(a, cap_k, cmp, rhs) in &state.facts {
                        if a == u && cap_k >= 0 {
                            if let Rhs::Local(b) = rhs {
                                let sl = match cmp {
                                    CmpKind::Le => cap_k as i128,
                                    CmpKind::Lt => (cap_k as i128) + 1,
                                };
                                out.push((b, sl));
                            }
                        }
                    }
                    out
                };
                for (n1, s1) in edges_from(start) {
                    if check_node(n1, s1) {
                        return true;
                    }
                    for (n2, s2) in edges_from(n1) {
                        if n2 == start {
                            continue;
                        }
                        let sl2 = s1 + s2;
                        if check_node(n2, sl2) {
                            return true;
                        }
                        for (n3, s3) in edges_from(n2) {
                            if n3 == start || n3 == n1 {
                                continue;
                            }
                            if check_node(n3, sl2 + s3) {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        }
        Operand::Const(_) => false,
    }
}

/// Maximum `(blocks * locals)` state-matrix budget for `guard_facts` check elimination (~110 MiB max).
/// Functions above this budget safely skip check elimination (keeping all runtime checks intact) instead of risking OOM.
const MAX_OPT_GUARD_CELLS: usize = 2_000_000;

fn eliminate_checks_with(
    f: &mut MirFn,
    ro: Option<&HashMap<String, Vec<bool>>>,
    vp: Option<&HashMap<String, Vec<bool>>>,
) -> (usize, usize) {
    if f.blocks.len().saturating_mul(f.locals.len()) > MAX_OPT_GUARD_CELLS {
        return (0, 0);
    }
    let mut has_checks = false;
    let mut has_bounds = false;
    for b in &f.blocks {
        for s in &b.stmts {
            if stmt_has_bounds_check(&s.kind) {
                has_checks = true;
                has_bounds = true;
            } else if matches!(s.kind, StmtKind::Check(_)) {
                has_checks = true;
            }
        }
    }
    if !has_checks {
        return (0, 0);
    }
    let ro_take_vars = readonly_take_vars(f, ro);
    let vp_take_vars = readonly_take_vars(f, vp);
    let inn = guard_facts(f, &ro_take_vars, &vp_take_vars, has_bounds);
    let (mut nb, mut no) = (0, 0);
    for bi in 0..f.blocks.len() {
        let Some(mut state) = inn[bi].clone() else { continue };
        let mut carry: u16 = 0;
        let mut prev_add_ovf = None;
        let mut kept: Vec<Stmt> = Vec::with_capacity(f.blocks[bi].stmts.len());
        for (si, mut s) in std::mem::take(&mut f.blocks[bi].stmts).into_iter().enumerate() {
            let mut remove = false;
            match &mut s.kind {
                StmtKind::Check(Check::Overflow { op, ty, l, r: Some(r) }) => {
                    use crate::parser::{BinOp::*, IntTy};
                    // 1. `x + 1` where `x < something` holds: the sum cannot pass the maximum of any width `ty`.
                    let mut ok = if *op == Add {
                        let x = match (&*l, &*r) {
                            (Operand::Copy(x), Operand::Const(Const::Int(1)))
                            | (Operand::Const(Const::Int(1)), Operand::Copy(x)) => Some(*x),
                            _ => None,
                        };
                        let max = ty.range().1;
                        x.is_some_and(|x| {
                            state.facts.iter().any(|&(a, cap_k, cmp, rhs)| {
                                a == x
                                    && cap_k == 0
                                    && cmp == CmpKind::Lt
                                    && (matches!(rhs, Rhs::Local(_)) || matches!(rhs, Rhs::Const(c) if (c as i128) <= max))
                            })
                        })
                    } else {
                        false
                    };
                    // 2. Closed 64-bit interval proof for signed `Int`/`Int64` `+`, `-`, `*` when both operands are constrained.
                    if !ok && matches!(op, Add | Sub | Mul) && matches!(ty, IntTy::Int | IntTy::Int64) {
                        if let (Some(ia), Some(ib)) = (op_iv(l, f, &state), op_iv(r, f, &state)) {
                            if ia != IV_TOP && ib != IV_TOP {
                                if let Some((lo, hi)) = corners_op(*op, ia, ib) {
                                    ok = lo >= i64::MIN as i128 && hi <= i64::MAX as i128;
                                }
                            }
                        }
                    }
                    if ok {
                        no += 1;
                        remove = true;
                    }
                }
                StmtKind::Check(Check::Bounds { op, buf: Operand::Copy(b), idx, n })
                    if matches!(op, BoundsOp::Get | BoundsOp::Set) =>
                {
                    let w = match n {
                        None => Some(1),
                        Some(Operand::Const(Const::Int(w))) => Some(*w),
                        _ => None,
                    };
                    let by_buf = match idx {
                        Operand::Copy(i) => w.is_some_and(|w| bounds_proved(&state, *b, *i, w)),
                        _ => false,
                    };
                    let is_vec_id = |lid: LocalId| {
                        f.locals[lid].ty.as_deref().is_some_and(|t| crate::mir_hir::strip(t).name == "Vec")
                    };
                    let by_vec = *op == BoundsOp::Get
                        && n.is_none()
                        && ((is_vec_id(*b) && vec_bounds_proved(&state, f, *b, idx))
                            || state
                                .buf_root
                                .get(*b)
                                .copied()
                                .flatten()
                                .is_some_and(|r| r != *b && is_vec_id(r) && vec_bounds_proved(&state, f, r, idx)));
                    if by_buf || by_vec {
                        nb += 1;
                        remove = true;
                    }
                }
                StmtKind::Assign(_, Rvalue::Builtin { name, args, checked })
                    if name == "vec_index" && *checked && args.len() == 3 =>
                {
                    if let Operand::Copy(v) = &args[0] {
                        if vec_bounds_proved(&state, f, *v, &args[1]) {
                            *checked = false;
                            nb += 1;
                        }
                    }
                }
                StmtKind::Mutate { local, path, name, args, checked: true, .. }
                    if name == "vec_set" && path.is_empty() && args.len() >= 3 =>
                {
                    let already_unchecked = matches!(&args[2], Operand::Const(Const::Str(sv)) if sv.starts_with('\0'));
                    if !already_unchecked && vec_bounds_proved(&state, f, *local, &args[0]) {
                        if let Operand::Const(Const::Str(sv)) = &mut args[2] {
                            sv.insert(0, '\0');
                            nb += 1;
                        }
                    }
                }
                _ => {}
            }
            transfer(
                &s,
                ro_take_vars.contains(&(bi, si)),
                vp_take_vars.contains(&(bi, si)),
                &mut prev_add_ovf,
                f,
                &mut state,
            );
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

// ---- non-suspending hot-loop auto-outlining (B-2547) ------------------------------------------------------------------------

fn is_plain_scalar_ty(t: &crate::parser::Type) -> bool {
    t.args.is_empty()
        && (crate::mir_verify::is_int_type(&t.name) || matches!(t.name.as_str(), "Float" | "Bool" | "Unit"))
}

fn is_concrete_ty(t: &crate::parser::Type) -> bool {
    let s = crate::mir_hir::strip(t);
    if s.name.is_empty()
        || s.name == crate::mir_hir::HOLE
        || s.name == "Never"
        || s.region.is_some()
        || s.source.is_some()
    {
        return false;
    }
    s.args.iter().all(is_concrete_ty)
}

fn contains_non_outline_ty(t: &crate::parser::Type) -> bool {
    let s = crate::mir_hir::strip(t);
    if matches!(
        s.name.as_str(),
        "Handle"
            | "Receiver"
            | "Channel"
            | "Sender"
            | "Cell"
            | "Arena"
            | "Slice"
            | "File"
            | "Conn"
            | "Listener"
            | "Mutex"
            | "MutexGuard"
            | "Watch"
            | "WatchTx"
            | "WatchRx"
            | "WatchPair"
            | "RwSnapshot"
            | "OnceCell"
            | "OnceTicket"
            | "OnceAcquire"
            | "OneshotTx"
            | "OneshotRx"
            | "OneshotPair"
            | "BroadcastTx"
            | "BroadcastRx"
            | "BroadcastPair"
            | "Pool"
            | "PoolInitTicket"
            | "PoolAcquire"
            | "Lease"
            | "Singleflight"
            | "SfLeader"
            | "SfOutcome"
            | "ErrGroup"
            | "EgWorker"
    ) {
        return true;
    }
    s.args.iter().any(contains_non_outline_ty)
}

fn op_id(o: &Operand) -> Option<LocalId> {
    match o {
        Operand::Copy(l) | Operand::Move(l) => Some(*l),
        Operand::Const(_) => None,
    }
}

fn visit_stmt_locals(k: &StmtKind, mut g: impl FnMut(LocalId)) {
    match k {
        StmtKind::Assign(d, r) => {
            g(*d);
            for o in r.operands() {
                if let Some(l) = op_id(o) {
                    g(l);
                }
            }
            match r {
                Rvalue::Payload { of, .. } => g(*of),
                Rvalue::TakeVar(l) => g(*l),
                Rvalue::WithClose { local, .. } => g(*local),
                _ => {}
            }
        }
        StmtKind::SetPath { local, value, .. } => {
            g(*local);
            if let Some(l) = op_id(value) {
                g(l);
            }
        }
        StmtKind::Mutate { dest, local, args, .. } => {
            g(*dest);
            g(*local);
            for a in args {
                if let Some(l) = op_id(a) {
                    g(l);
                }
            }
        }
        StmtKind::Check(c) => {
            for o in c.operands() {
                if let Some(l) = op_id(o) {
                    g(l);
                }
            }
        }
        StmtKind::Drop(l) | StmtKind::ArenaEnd(l) => g(*l),
    }
}

fn visit_term_locals(t: &Terminator, mut g: impl FnMut(LocalId)) {
    for o in t.operands() {
        if let Some(l) = op_id(o) {
            g(l);
        }
    }
    match t {
        Terminator::Switch { scrut, .. } => g(*scrut),
        Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } => g(*dest),
        _ => {}
    }
}

fn visit_select_locals(f: &MirFn, mut g: impl FnMut(LocalId)) {
    for sp in &f.selects {
        for arm in &sp.arms {
            if let Some(b) = arm.bind {
                g(b);
            }
            match &arm.kind {
                MirSelectArmKind::Recv { chan, .. } => {
                    if let Some(l) = op_id(chan) {
                        g(l);
                    }
                }
                MirSelectArmKind::Send { chan, val } => {
                    if let Some(l) = op_id(chan) {
                        g(l);
                    }
                    if let Some(l) = op_id(val) {
                        g(l);
                    }
                }
                MirSelectArmKind::CtxDone { ctx } => {
                    if let Some(l) = op_id(ctx) {
                        g(l);
                    }
                }
                MirSelectArmKind::After { ms } => {
                    if let Some(l) = op_id(ms) {
                        g(l);
                    }
                }
                MirSelectArmKind::Default => {}
            }
        }
    }
}

fn remap_operand(o: &mut Operand, map: &HashMap<LocalId, LocalId>) {
    if let Operand::Copy(l) | Operand::Move(l) = o {
        *l = map[l];
    }
}

fn remap_stmt(s: &mut Stmt, map: &HashMap<LocalId, LocalId>) {
    match &mut s.kind {
        StmtKind::Assign(d, r) => {
            *d = map[d];
            match r {
                Rvalue::Use(o)
                | Rvalue::Neg(_, o, _)
                | Rvalue::Not(o)
                | Rvalue::BitNot(_, o)
                | Rvalue::Field(o, _)
                | Rvalue::CellGet(o)
                | Rvalue::Close(o) => remap_operand(o, map),
                Rvalue::Bin { l, r, .. } => {
                    remap_operand(l, map);
                    remap_operand(r, map);
                }
                Rvalue::Record { fields, .. } => {
                    for (_, o) in fields {
                        remap_operand(o, map);
                    }
                }
                Rvalue::Variant { args, .. } | Rvalue::Builtin { args, .. } | Rvalue::Spawn { args, .. } => {
                    for o in args {
                        remap_operand(o, map);
                    }
                }
                Rvalue::Payload { of, .. } => *of = map[of],
                Rvalue::Decode { arg, .. } => remap_operand(arg, map),
                Rvalue::NewArena { budget } => {
                    if let Some(o) = budget {
                        remap_operand(o, map);
                    }
                }
                Rvalue::ArenaCharge { arena, value, .. } => {
                    remap_operand(arena, map);
                    remap_operand(value, map);
                }
                Rvalue::WithClose { local, keep } => {
                    *local = map[local];
                    if let Some(o) = keep {
                        remap_operand(o, map);
                    }
                }
                Rvalue::TakeVar(l) => *l = map[l],
                Rvalue::Static(_) | Rvalue::Invalid(_) => {}
            }
        }
        StmtKind::SetPath { local, value, .. } => {
            *local = map[local];
            remap_operand(value, map);
        }
        StmtKind::Mutate { dest, local, args, .. } => {
            *dest = map[dest];
            *local = map[local];
            for a in args {
                remap_operand(a, map);
            }
        }
        StmtKind::Check(c) => match c {
            Check::Overflow { l, r, .. } => {
                remap_operand(l, map);
                if let Some(r) = r {
                    remap_operand(r, map);
                }
            }
            Check::Bounds { buf, idx, n, .. } => {
                remap_operand(buf, map);
                remap_operand(idx, map);
                if let Some(n) = n {
                    remap_operand(n, map);
                }
            }
        },
        StmtKind::Drop(l) | StmtKind::ArenaEnd(l) => *l = map[l],
    }
}

fn remap_term(t: &mut Terminator, lmap: &HashMap<LocalId, LocalId>, bmap: &HashMap<BlockId, BlockId>) {
    match t {
        Terminator::Goto(target) => *target = bmap[target],
        Terminator::Branch { cond, then, els } => {
            remap_operand(cond, lmap);
            *then = bmap[then];
            *els = bmap[els];
        }
        Terminator::Switch { scrut, arms } => {
            *scrut = lmap[scrut];
            for (_, target) in arms {
                *target = bmap[target];
            }
        }
        Terminator::Call { dest, args, target, .. } => {
            *dest = lmap[dest];
            for a in args {
                remap_operand(a, lmap);
            }
            *target = bmap[target];
        }
        Terminator::Return(o) => remap_operand(o, lmap),
        Terminator::Suspend { dest, args, target, .. } => {
            *dest = lmap[dest];
            for a in args {
                remap_operand(a, lmap);
            }
            *target = bmap[target];
        }
        Terminator::Unreachable => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutlineParamKind {
    Plain,
    Borrow,
    Var { promote_scalar: bool },
}

#[derive(Clone)]
struct OutlineParam {
    orig_local: LocalId,
    base_ty: crate::parser::Type,
    kind: OutlineParamKind,
}

struct LoopCandidate {
    header: BlockId,
    blocks: Vec<BlockId>,
    in_loop: Vec<bool>,
    exit_bb: BlockId,
    unreachable_sinks: Vec<BlockId>,
    params: Vec<OutlineParam>,
    internals: Vec<LocalId>,
}

fn compute_must_init(f: &MirFn, reach: &[bool]) -> Vec<Vec<bool>> {
    let nb = f.blocks.len();
    let nl = f.locals.len();
    let mut inn: Vec<Option<Vec<bool>>> = vec![None; nb];
    let mut init0 = vec![false; nl];
    for slot in init0.iter_mut().take(f.nparams) {
        *slot = true;
    }
    inn[0] = Some(init0);
    let mut work = vec![0usize];
    while let Some(bi) = work.pop() {
        let Some(mut cur) = inn[bi].clone() else { continue };
        let blk = &f.blocks[bi];
        for s in &blk.stmts {
            match &s.kind {
                StmtKind::Assign(d, r) => {
                    for o in r.operands() {
                        if let Operand::Move(m) = o {
                            if f.locals[*m].class.owned() {
                                cur[*m] = false;
                            }
                        }
                    }
                    if let Rvalue::WithClose { local, .. } = r {
                        cur[*local] = false;
                    }
                    cur[*d] = true;
                }
                StmtKind::SetPath { value, .. } => {
                    if let Operand::Move(m) = value {
                        if f.locals[*m].class.owned() {
                            cur[*m] = false;
                        }
                    }
                }
                StmtKind::Mutate { dest, args, .. } => {
                    for a in args {
                        if let Operand::Move(m) = a {
                            if f.locals[*m].class.owned() {
                                cur[*m] = false;
                            }
                        }
                    }
                    cur[*dest] = true;
                }
                StmtKind::Check(c) => {
                    for o in c.operands() {
                        if let Operand::Move(m) = o {
                            if f.locals[*m].class.owned() {
                                cur[*m] = false;
                            }
                        }
                    }
                }
                StmtKind::Drop(l) => cur[*l] = false,
                StmtKind::ArenaEnd(_) => {}
            }
        }
        for o in blk.term.operands() {
            if let Operand::Move(m) = o {
                if f.locals[*m].class.owned() {
                    cur[*m] = false;
                }
            }
        }
        if let Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } = &blk.term {
            cur[*dest] = true;
        }
        for to in blk.term.successors() {
            if to >= nb || !reach[to] {
                continue;
            }
            let next = match &inn[to] {
                None => cur.clone(),
                Some(old) => old.iter().zip(&cur).map(|(&a, &b)| a && b).collect(),
            };
            if inn[to].as_ref() != Some(&next) {
                inn[to] = Some(next);
                work.push(to);
            }
        }
    }
    inn.into_iter().map(|o| o.unwrap_or_else(|| vec![false; nl])).collect()
}

fn find_best_outline_loop(
    f: &MirFn,
    rejected_headers: &std::collections::HashSet<BlockId>,
    unique_fns: &std::collections::HashSet<String>,
    may_suspend_fns: &std::collections::HashSet<String>,
    reaches_cancel: &std::collections::HashSet<String>,
    reaches_cycle: &std::collections::HashSet<String>,
    borrow_ret_fns: &std::collections::HashSet<String>,
) -> Option<LoopCandidate> {
    let nb = f.blocks.len();
    if nb < 2 || nb > 2048 {
        return None;
    }
    let mut reach = vec![false; nb];
    let mut rpo = Vec::with_capacity(nb);
    fn dfs_rpo(f: &MirFn, b: usize, reach: &mut [bool], post: &mut Vec<usize>) {
        reach[b] = true;
        for s in f.blocks[b].term.successors() {
            if s < f.blocks.len() && !reach[s] {
                dfs_rpo(f, s, reach, post);
            }
        }
        post.push(b);
    }
    dfs_rpo(f, 0, &mut reach, &mut rpo);
    rpo.reverse();

    let mut preds: Vec<Vec<BlockId>> = vec![Vec::new(); nb];
    for &b in &rpo {
        for s in f.blocks[b].term.successors() {
            if s < nb && !preds[s].contains(&b) {
                preds[s].push(b);
            }
        }
    }

    // Bitset dominators over reachable blocks.
    let words = nb.div_ceil(64);
    let all_ones = vec![u64::MAX; words];
    let mut dom: Vec<Vec<u64>> = vec![Vec::new(); nb];
    for &b in &rpo {
        dom[b] = if b == 0 { vec![0u64; words] } else { all_ones.clone() };
    }
    dom[0][0] |= 1;
    loop {
        let mut changed = false;
        for &b in rpo.iter().skip(1) {
            let mut next = all_ones.clone();
            for &p in &preds[b] {
                for (w, &pw) in next.iter_mut().zip(&dom[p]) {
                    *w &= pw;
                }
            }
            next[b / 64] |= 1u64 << (b % 64);
            if next != dom[b] {
                dom[b] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let dominates = |h: BlockId, u: BlockId| -> bool { (dom[u][h / 64] >> (h % 64)) & 1 == 1 };
    let must_init = compute_must_init(f, &reach);

    let mut best: Option<LoopCandidate> = None;
    for &header in &rpo {
        if header == 0 || rejected_headers.contains(&header) {
            continue;
        }
        let back_sources: Vec<BlockId> = preds[header].iter().copied().filter(|&u| dominates(header, u)).collect();
        if back_sources.is_empty() {
            continue;
        }
        let mut in_loop = vec![false; nb];
        in_loop[header] = true;
        let mut stack: Vec<BlockId> = back_sources.into_iter().filter(|&u| u != header).collect();
        while let Some(x) = stack.pop() {
            if in_loop[x] {
                continue;
            }
            in_loop[x] = true;
            for &p in &preds[x] {
                if !in_loop[p] {
                    stack.push(p);
                }
            }
        }
        // Must have at least one pre-header predecessor outside `L`.
        if !preds[header].iter().any(|&p| !in_loop[p]) {
            continue;
        }
        // Single-entry check: every block `b != header` in `L` is dominated by `header` and only entered from `L`.
        let blocks: Vec<BlockId> = (0..nb).filter(|&b| in_loop[b]).collect();
        if best.as_ref().is_some_and(|cur| blocks.len() <= cur.blocks.len()) {
            continue;
        }
        if blocks.iter().any(|&b| b != header && (!dominates(header, b) || preds[b].iter().any(|&p| !in_loop[p]))) {
            continue;
        }
        // Single-exit check (allowing empty `Unreachable` sinks for `Switch` catch-all arms).
        let mut exit_bb: Option<BlockId> = None;
        let mut unreachable_sinks: Vec<BlockId> = Vec::new();
        let mut bad_shape = false;
        for &b in &blocks {
            for s in f.blocks[b].term.successors() {
                if in_loop[s] {
                    continue;
                }
                if f.blocks[s].stmts.is_empty() && matches!(f.blocks[s].term, Terminator::Unreachable) {
                    if !unreachable_sinks.contains(&s) {
                        unreachable_sinks.push(s);
                    }
                    continue;
                }
                match exit_bb {
                    None => exit_bb = Some(s),
                    Some(prev) if prev == s => {}
                    Some(_) => {
                        bad_shape = true;
                        break;
                    }
                }
            }
            if bad_shape {
                break;
            }
        }
        let Some(exit_bb) = exit_bb.filter(|_| !bad_shape) else { continue };

        // Suspension-free & unwind-safe body check.
        let mut body_ok = true;
        for &b in &blocks {
            let blk = &f.blocks[b];
            let term_ok = match &blk.term {
                Terminator::Goto(_) | Terminator::Branch { .. } | Terminator::Switch { .. } => true,
                Terminator::Unreachable => b != header,
                Terminator::Call { callee, tail: false, .. } => {
                    callee != &f.name
                        && unique_fns.contains(callee.as_str())
                        && !may_suspend_fns.contains(callee.as_str())
                        && !reaches_cancel.contains(callee.as_str())
                        && !reaches_cycle.contains(callee.as_str())
                        && !borrow_ret_fns.contains(callee.as_str())
                }
                _ => false,
            };
            if !term_ok {
                body_ok = false;
                break;
            }
            for st in &blk.stmts {
                let st_ok = match &st.kind {
                    StmtKind::ArenaEnd(_) => false,
                    StmtKind::Assign(_, r) => match r {
                        Rvalue::NewArena { .. }
                        | Rvalue::ArenaCharge { .. }
                        | Rvalue::Close(_)
                        | Rvalue::WithClose { .. }
                        | Rvalue::Spawn { .. }
                        | Rvalue::Decode { .. }
                        | Rvalue::Invalid(_)
                        | Rvalue::CellGet(_) => false,
                        Rvalue::Builtin { name, .. } => {
                            !matches!(name.as_str(), "slice" | "cancel" | "own")
                                && !name.starts_with("__select_")
                                && !name.starts_with("__syncx_")
                                && !name.starts_with("__rt_ctx_")
                                && !name.starts_with("__rt_drain_")
                        }
                        _ => true,
                    },
                    StmtKind::Mutate { name, .. } => {
                        crate::mir_lower::suspend_kind(name).is_none() && !crate::checker::is_host_builtin(name)
                    }
                    _ => true,
                };
                if !st_ok {
                    body_ok = false;
                    break;
                }
            }
            if !body_ok {
                break;
            }
        }
        if !body_ok {
            continue;
        }

        // Local classification: purely internal vs external parameters.
        let nl = f.locals.len();
        let mut in_l = vec![false; nl];
        let mut out_l = vec![false; nl];
        visit_select_locals(f, |l| {
            if l < nl {
                out_l[l] = true;
            }
        });
        for &b in &rpo {
            let target_vec = if in_loop[b] { &mut in_l } else { &mut out_l };
            for st in &f.blocks[b].stmts {
                visit_stmt_locals(&st.kind, |l| {
                    if l < nl {
                        target_vec[l] = true;
                    }
                });
            }
            visit_term_locals(&f.blocks[b].term, |l| {
                if l < nl {
                    target_vec[l] = true;
                }
            });
        }

        let mut modified = vec![false; nl];
        let mut dropped_in_l = vec![false; nl];
        let mut moved_or_payload_in_l = vec![false; nl];
        let mut assigned_dest_in_l = vec![false; nl];
        for &b in &blocks {
            let blk = &f.blocks[b];
            for st in &blk.stmts {
                match &st.kind {
                    StmtKind::Assign(d, r) => {
                        modified[*d] = true;
                        assigned_dest_in_l[*d] = true;
                        for o in r.operands() {
                            if let Operand::Move(m) = o {
                                moved_or_payload_in_l[*m] = true;
                            }
                        }
                        match r {
                            Rvalue::Payload { of, .. } => moved_or_payload_in_l[*of] = true,
                            Rvalue::TakeVar(x) => modified[*x] = true,
                            _ => {}
                        }
                    }
                    StmtKind::SetPath { local, value, .. } => {
                        modified[*local] = true;
                        if let Operand::Move(m) = value {
                            moved_or_payload_in_l[*m] = true;
                        }
                    }
                    StmtKind::Mutate { dest, local, args, .. } => {
                        modified[*dest] = true;
                        modified[*local] = true;
                        assigned_dest_in_l[*dest] = true;
                        for a in args {
                            if let Operand::Move(m) = a {
                                moved_or_payload_in_l[*m] = true;
                            }
                        }
                    }
                    StmtKind::Check(c) => {
                        for o in c.operands() {
                            if let Operand::Move(m) = o {
                                moved_or_payload_in_l[*m] = true;
                            }
                        }
                    }
                    StmtKind::Drop(x) => dropped_in_l[*x] = true,
                    StmtKind::ArenaEnd(_) => {}
                }
            }
            for o in blk.term.operands() {
                if let Operand::Move(m) = o {
                    moved_or_payload_in_l[*m] = true;
                }
            }
            if let Terminator::Call { dest, .. } = &blk.term {
                modified[*dest] = true;
                assigned_dest_in_l[*dest] = true;
            }
        }

        let mut params = Vec::new();
        let mut internals = Vec::new();
        let mut locals_ok = true;
        for l in 0..nl {
            if !in_l[l] {
                continue;
            }
            let loc = &f.locals[l];
            let is_external = l < f.nparams || out_l[l];
            if !is_external {
                if loc.class == Class::Resource {
                    locals_ok = false;
                    break;
                }
                if let Some(t) = &loc.ty {
                    if t.region.is_some() || contains_non_outline_ty(t) || (loc.user && !is_concrete_ty(t)) {
                        locals_ok = false;
                        break;
                    }
                } else if loc.user {
                    locals_ok = false;
                    break;
                }
                internals.push(l);
                continue;
            }
            // External local must be initialized on all paths reaching `header` and have a concrete outline-safe type.
            if !must_init[header][l] || dropped_in_l[l] {
                locals_ok = false;
                break;
            }
            if matches!(loc.class, Class::Resource | Class::Unknown) {
                locals_ok = false;
                break;
            }
            if loc.class == Class::Borrow {
                // Only `borrow` parameters of `parent` are allowed as external `Borrow` locals (no local views or `var` params of `parent`).
                let is_parent_borrow_param = l < f.nparams && f.borrowed.get(l).copied().unwrap_or(false);
                if !is_parent_borrow_param || modified[l] {
                    locals_ok = false;
                    break;
                }
            }
            let Some(ty) = loc.ty.as_ref().filter(|t| is_concrete_ty(t) && !contains_non_outline_ty(t)) else {
                locals_ok = false;
                break;
            };
            let base_ty = crate::mir_hir::strip(ty).clone();
            let plain_scalar = loc.class == Class::Plain && is_plain_scalar_ty(&base_ty);
            if !plain_scalar && (moved_or_payload_in_l[l] || assigned_dest_in_l[l]) {
                locals_ok = false;
                break;
            }
            let kind = if modified[l] {
                // Enforce R-VAR-1: only plain scalars, `Vec`, `Bytes`, `Str`, and plain `Counted` records/enums can be `var` params.
                let var_allowed = plain_scalar
                    || matches!(base_ty.name.as_str(), "Vec" | "Bytes" | "Str" | "String")
                    || loc.class == Class::Counted;
                if !var_allowed {
                    locals_ok = false;
                    break;
                }
                OutlineParamKind::Var { promote_scalar: plain_scalar }
            } else if plain_scalar {
                OutlineParamKind::Plain
            } else {
                OutlineParamKind::Borrow
            };
            params.push(OutlineParam { orig_local: l, base_ty, kind });
        }
        if !locals_ok {
            continue;
        }
        best = Some(LoopCandidate {
            header,
            blocks,
            in_loop,
            exit_bb,
            unreachable_sinks,
            params,
            internals,
        });
    }
    best
}

fn build_outlined_pair(parent: &MirFn, cand: &LoopCandidate, helper_name: String) -> (MirFn, MirFn) {
    let unit_ty: crate::mir_hir::Ty = std::rc::Rc::new(crate::parser::Type {
        name: "Unit".to_string(),
        args: Vec::new(),
        source: None,
        region: None,
    });
    let header_line = parent.blocks[cand.header].line;

    // 1. Build `helper` locals (`0..nparams`, then promoted scalar shadows, then purely internal loop locals).
    let nparams = cand.params.len();
    let mut helper_locals: Vec<Local> = Vec::with_capacity(nparams + cand.params.len() + cand.internals.len());
    let mut helper_borrowed: Vec<bool> = Vec::with_capacity(nparams);
    let mut local_map: HashMap<LocalId, LocalId> = HashMap::new();
    let mut promoted: Vec<(LocalId, LocalId)> = Vec::new();

    for (i, p) in cand.params.iter().enumerate() {
        let (class, is_borrowed) = match p.kind {
            OutlineParamKind::Plain => (Class::Plain, false),
            OutlineParamKind::Borrow => (Class::Borrow, true),
            OutlineParamKind::Var { .. } => (Class::Borrow, false),
        };
        helper_locals.push(Local {
            name: format!("p{}", i),
            ty: Some(std::rc::Rc::new(p.base_ty.clone())),
            class,
            user: true,
        });
        helper_borrowed.push(is_borrowed);
    }
    for (i, p) in cand.params.iter().enumerate() {
        if matches!(p.kind, OutlineParamKind::Var { promote_scalar: true }) {
            let shadow_id = helper_locals.len();
            helper_locals.push(Local {
                name: format!("s{}", i),
                ty: Some(std::rc::Rc::new(p.base_ty.clone())),
                class: Class::Plain,
                user: true,
            });
            local_map.insert(p.orig_local, shadow_id);
            promoted.push((i, shadow_id));
        } else {
            local_map.insert(p.orig_local, i);
        }
    }
    for &int_l in &cand.internals {
        let new_id = helper_locals.len();
        helper_locals.push(parent.locals[int_l].clone());
        local_map.insert(int_l, new_id);
    }

    // 2. Build `helper` blocks: `bb0` (entry pre-header), `1..=L.len()` (loop blocks), `exit_bb`, optional `unreach_bb`.
    let mut block_map: HashMap<BlockId, BlockId> = HashMap::new();
    for (idx, &orig_b) in cand.blocks.iter().enumerate() {
        block_map.insert(orig_b, idx + 1);
    }
    let helper_exit_bb = 1 + cand.blocks.len();
    block_map.insert(cand.exit_bb, helper_exit_bb);
    let helper_unreach_bb = if cand.unreachable_sinks.is_empty() {
        None
    } else {
        let ub = helper_exit_bb + 1;
        for &s in &cand.unreachable_sinks {
            block_map.insert(s, ub);
        }
        Some(ub)
    };

    let mut helper_blocks: Vec<Block> = Vec::with_capacity(2 + cand.blocks.len() + usize::from(helper_unreach_bb.is_some()));
    let mut entry_stmts = Vec::with_capacity(promoted.len());
    for &(pi, shadow_id) in &promoted {
        entry_stmts.push(Stmt {
            kind: StmtKind::Assign(shadow_id, Rvalue::Use(Operand::Copy(pi))),
            line: header_line,
            ticks: 0,
        });
    }
    helper_blocks.push(Block {
        stmts: entry_stmts,
        term: Terminator::Goto(block_map[&cand.header]),
        line: header_line,
        ticks: 0,
    });
    for &orig_b in &cand.blocks {
        let mut blk = parent.blocks[orig_b].clone();
        for st in &mut blk.stmts {
            remap_stmt(st, &local_map);
        }
        remap_term(&mut blk.term, &local_map, &block_map);
        helper_blocks.push(blk);
    }
    let mut exit_stmts = Vec::with_capacity(promoted.len());
    for &(pi, shadow_id) in &promoted {
        exit_stmts.push(Stmt {
            kind: StmtKind::Assign(pi, Rvalue::Use(Operand::Copy(shadow_id))),
            line: header_line,
            ticks: 0,
        });
    }
    helper_blocks.push(Block {
        stmts: exit_stmts,
        term: Terminator::Return(Operand::Const(Const::Unit)),
        line: header_line,
        ticks: 0,
    });
    if helper_unreach_bb.is_some() {
        helper_blocks.push(Block {
            stmts: Vec::new(),
            term: Terminator::Unreachable,
            line: header_line,
            ticks: 0,
        });
    }

    let helper_fn = MirFn {
        name: helper_name.clone(),
        nparams,
        borrowed: helper_borrowed,
        locals: helper_locals,
        blocks: helper_blocks,
        facts: crate::mir_hir::FnFacts {
            effects: Vec::new(),
            effects_inferred: true,
            ret: None,
            ranges: Vec::new(),
            callees: Vec::new(),
            may_suspend: false,
            untyped: 0,
            typed: 0,
            untyped_by: std::collections::BTreeMap::new(),
        },
        selects: Vec::new(),
    };

    // 3. Rewrite `parent` to jump to `call_bb -> Call(helper_name, args) -> cand.exit_bb`, then prune dead blocks & dead internal locals.
    let mut new_parent = parent.clone();
    let call_bb = new_parent.blocks.len();
    for (bi, blk) in new_parent.blocks.iter_mut().enumerate() {
        if cand.in_loop[bi] {
            continue;
        }
        match &mut blk.term {
            Terminator::Goto(t) if *t == cand.header => *t = call_bb,
            Terminator::Branch { then, els, .. } => {
                if *then == cand.header {
                    *then = call_bb;
                }
                if *els == cand.header {
                    *els = call_bb;
                }
            }
            Terminator::Switch { arms, .. } => {
                for (_, t) in arms {
                    if *t == cand.header {
                        *t = call_bb;
                    }
                }
            }
            Terminator::Call { target, .. } | Terminator::Suspend { target, .. } if *target == cand.header => {
                *target = call_bb;
            }
            _ => {}
        }
    }
    let mut call_stmts = Vec::new();
    let mut call_args = Vec::with_capacity(nparams);
    for p in &cand.params {
        match p.kind {
            OutlineParamKind::Var { .. } => {
                let tv = new_parent.locals.len();
                new_parent.locals.push(Local {
                    name: String::new(),
                    ty: None,
                    class: Class::Unknown,
                    user: false,
                });
                call_stmts.push(Stmt {
                    kind: StmtKind::Assign(tv, Rvalue::TakeVar(p.orig_local)),
                    line: header_line,
                    ticks: 0,
                });
                call_args.push(Operand::Move(tv));
            }
            OutlineParamKind::Plain | OutlineParamKind::Borrow => {
                call_args.push(Operand::Copy(p.orig_local));
            }
        }
    }
    let call_dest = new_parent.locals.len();
    new_parent.locals.push(Local {
        name: String::new(),
        ty: Some(unit_ty.clone()),
        class: Class::Plain,
        user: false,
    });
    new_parent.blocks.push(Block {
        stmts: call_stmts,
        term: Terminator::Call {
            dest: call_dest,
            callee: helper_name,
            args: call_args,
            target: cand.exit_bb,
            tail: false,
        },
        line: header_line,
        ticks: 0,
    });
    remove_dead_blocks(&mut new_parent);

    let mut still_used = vec![false; new_parent.locals.len()];
    for l in 0..new_parent.nparams {
        still_used[l] = true;
    }
    visit_select_locals(&new_parent, |l| {
        if l < still_used.len() {
            still_used[l] = true;
        }
    });
    for blk in &new_parent.blocks {
        for st in &blk.stmts {
            visit_stmt_locals(&st.kind, |l| {
                if l < still_used.len() {
                    still_used[l] = true;
                }
            });
        }
        visit_term_locals(&blk.term, |l| {
            if l < still_used.len() {
                still_used[l] = true;
            }
        });
    }
    for l in new_parent.nparams..new_parent.locals.len() {
        if !still_used[l] {
            new_parent.locals[l] = Local {
                name: String::new(),
                ty: Some(unit_ty.clone()),
                class: Class::Plain,
                user: false,
            };
        }
    }

    (new_parent, helper_fn)
}

/// Automatically outlines clean single-entry, single-exit suspension-free natural loops inside coroutine (`Suspend`)
/// functions into dedicated non-suspending stack-frame helper `MirFn`s (`__cm_outline_*`, `B-2547`).
pub fn outline_nonsuspending_hot_loops(prog: &mut MirProgram) -> usize {
    let orig_n = prog.fns.len();
    if orig_n == 0 || orig_n > 1024 {
        return 0;
    }

    let mut name_counts: HashMap<String, usize> = HashMap::with_capacity(orig_n);
    let mut all_names: std::collections::HashSet<String> = std::collections::HashSet::with_capacity(orig_n + 8);
    let mut name_to_idx: HashMap<String, usize> = HashMap::with_capacity(orig_n);
    for (i, f) in prog.fns.iter().enumerate() {
        *name_counts.entry(f.name.clone()).or_insert(0) += 1;
        all_names.insert(f.name.clone());
        name_to_idx.entry(f.name.clone()).or_insert(i);
    }
    let unique_fns: std::collections::HashSet<String> = name_counts
        .into_iter()
        .filter_map(|(k, c)| (c == 1).then_some(k))
        .collect();
    let borrow_ret_fns: std::collections::HashSet<String> = crate::mir_verify::borrow_sources(prog)
        .keys()
        .map(|s| (*s).to_string())
        .collect();

    // Build call graph over `0..orig_n` for linear-time Tarjan SCC cycle detection and transitive `Suspend` / `cancel`.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); orig_n];
    let mut direct_suspend = vec![false; orig_n];
    let mut direct_cancel = vec![false; orig_n];
    for (fi, f) in prog.fns.iter().enumerate() {
        direct_suspend[fi] = f.facts.may_suspend
            || f.blocks.iter().any(|b| matches!(b.term, Terminator::Suspend { .. }));
        for blk in &f.blocks {
            for st in &blk.stmts {
                if matches!(&st.kind, StmtKind::Assign(_, Rvalue::Builtin { name, .. }) if name == "cancel") {
                    direct_cancel[fi] = true;
                }
            }
            if let Terminator::Call { callee, .. } | Terminator::Suspend { callee, .. } = &blk.term {
                if let Some(&gi) = name_to_idx.get(callee.as_str()) {
                    if !adj[fi].contains(&gi) {
                        adj[fi].push(gi);
                    }
                }
            }
        }
    }

    // Tarjan SCC on `0..orig_n` to identify recursive cycles in O(V + E).
    struct Tarjan<'a> {
        adj: &'a [Vec<usize>],
        index: usize,
        idx: Vec<usize>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        in_cycle: Vec<bool>,
    }
    fn strongconnect(v: usize, t: &mut Tarjan) {
        t.idx[v] = t.index;
        t.low[v] = t.index;
        t.index += 1;
        t.stack.push(v);
        t.on_stack[v] = true;
        for &w in &t.adj[v] {
            if t.idx[w] == usize::MAX {
                strongconnect(w, t);
                t.low[v] = t.low[v].min(t.low[w]);
            } else if t.on_stack[w] {
                t.low[v] = t.low[v].min(t.idx[w]);
            }
        }
        if t.low[v] == t.idx[v] {
            let mut scc = Vec::new();
            while let Some(w) = t.stack.pop() {
                t.on_stack[w] = false;
                scc.push(w);
                if w == v {
                    break;
                }
            }
            if scc.len() > 1 || t.adj[v].contains(&v) {
                for u in scc {
                    t.in_cycle[u] = true;
                }
            }
        }
    }
    let mut tarjan = Tarjan {
        adj: &adj,
        index: 0,
        idx: vec![usize::MAX; orig_n],
        low: vec![usize::MAX; orig_n],
        on_stack: vec![false; orig_n],
        stack: Vec::new(),
        in_cycle: vec![false; orig_n],
    };
    for v in 0..orig_n {
        if tarjan.idx[v] == usize::MAX {
            strongconnect(v, &mut tarjan);
        }
    }

    let mut prop_suspend = direct_suspend.clone();
    let mut prop_cancel = direct_cancel;
    let mut prop_cycle = tarjan.in_cycle.clone();
    loop {
        let mut changed = false;
        for fi in 0..orig_n {
            for &gi in &adj[fi] {
                if prop_suspend[gi] && !prop_suspend[fi] {
                    prop_suspend[fi] = true;
                    changed = true;
                }
                if prop_cancel[gi] && !prop_cancel[fi] {
                    prop_cancel[fi] = true;
                    changed = true;
                }
                if prop_cycle[gi] && !prop_cycle[fi] {
                    prop_cycle[fi] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let may_suspend_fns: std::collections::HashSet<String> = (0..orig_n)
        .filter(|&i| prop_suspend[i])
        .map(|i| prog.fns[i].name.clone())
        .collect();
    let reaches_cancel: std::collections::HashSet<String> = (0..orig_n)
        .filter(|&i| prop_cancel[i])
        .map(|i| prog.fns[i].name.clone())
        .collect();
    let reaches_cycle: std::collections::HashSet<String> = (0..orig_n)
        .filter(|&i| prop_cycle[i])
        .map(|i| prog.fns[i].name.clone())
        .collect();

    // Only attempt outlining if the base program already passes `mir_verify::verify` (so our transactional rollback check is exact).
    let mut verified_base: Option<bool> = None;
    let mut outlined = 0usize;

    for fi in 0..orig_n {
        if !direct_suspend[fi]
            || tarjan.in_cycle[fi]
            || reaches_cancel.contains(prog.fns[fi].name.as_str())
            || !unique_fns.contains(prog.fns[fi].name.as_str())
        {
            continue;
        }
        let clean_base: String = prog.fns[fi]
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
            .collect();
        let mut rejected_headers: std::collections::HashSet<BlockId> = std::collections::HashSet::new();
        let mut seq = 0usize;

        for _ in 0..16 {
            let Some(cand) = find_best_outline_loop(
                &prog.fns[fi],
                &rejected_headers,
                &unique_fns,
                &may_suspend_fns,
                &reaches_cancel,
                &reaches_cycle,
                &borrow_ret_fns,
            ) else {
                break;
            };
            if *verified_base.get_or_insert_with(|| crate::mir_verify::verify(prog).is_empty()) == false {
                return outlined;
            }
            let mut helper_name;
            loop {
                helper_name = format!("__cm_outline_{}_{}", clean_base, seq);
                seq += 1;
                if !all_names.contains(&helper_name) {
                    break;
                }
            }
            let (new_parent, helper_fn) = build_outlined_pair(&prog.fns[fi], &cand, helper_name.clone());
            let backup_parent = std::mem::replace(&mut prog.fns[fi], new_parent);
            prog.fns.push(helper_fn);
            if crate::mir_verify::verify(prog).is_empty() {
                all_names.insert(helper_name.clone());
                outlined += 1;
            } else {
                prog.fns.pop();
                prog.fns[fi] = backup_parent;
                rejected_headers.insert(cand.header);
            }
        }
    }
    outlined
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

    fn check_all_engines_mir(src: &str) -> (MirProgram, MirProgram, OptStats, crate::interp::RunOutput) {
        let (prog, _) = crate::front_end(src).unwrap_or_else(|d| panic!("front_end failed on:\n{}\n{:?}", src, d));
        let rep = crate::checker::check(&prog);
        let (m0, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        assert_eq!(crate::mir_verify::verify(&m0), Vec::<String>::new());
        let mut m1 = m0.clone();
        let st = optimize(&mut m1);
        assert_eq!(crate::mir_verify::verify(&m1), Vec::<String>::new());
        let ast = crate::interp::run(&prog);
        let r0 = crate::interp::run_mir(&prog, &m0, None, Vec::new());
        let r1 = crate::interp::run_mir(&prog, &m1, None, Vec::new());
        assert_eq!(ast.trace, r0.trace, "MIR-O0 trace mismatch");
        assert_eq!(ast.trace, r1.trace, "MIR-O1 trace mismatch");
        assert_eq!(ast.error, r0.error, "MIR-O0 error mismatch");
        assert_eq!(ast.error, r1.error, "MIR-O1 error mismatch");
        assert_eq!(ast.ops, r0.ops, "MIR-O0 ops mismatch");
        assert_eq!(ast.ops, r1.ops, "MIR-O1 ops mismatch");
        (m0, m1, st, ast)
    }

    #[test]
    fn b2546_vec_bounds_and_int_overflow_elimination_positive() {
        let src = "\
            pub fn main() {\n\
                let n = 16;\n\
                let m = 32;\n\
                var head = vec_fill(n + 1, 0);\n\
                var adj = vec_fill(m, 0);\n\
                var dist = vec_fill(16, 1000000);\n\
                var heap = vec_fill(65, 0);\n\
                var i = 0;\n\
                while i < n {\n\
                    head[i] = i * 2;\n\
                    i = i + 1;\n\
                }\n\
                head[n] = m;\n\
                var e = 0;\n\
                while e < vec_len(adj) {\n\
                    adj[e] = (e + 1) & 15;\n\
                    e = e + 1;\n\
                }\n\
                dist[0] = 0;\n\
                var hsize = 1;\n\
                heap[1] = 0;\n\
                if hsize <= 64 {\n\
                    var cur = hsize;\n\
                    while cur > 1 {\n\
                        let p = cur >> 1;\n\
                        let cv = heap[cur];\n\
                        heap[cur] = heap[p];\n\
                        heap[p] = cv;\n\
                        cur = cur - 1;\n\
                    }\n\
                }\n\
                let entry = (42 << 20) | 7;\n\
                let u = entry & 15;\n\
                let d = entry >> 20;\n\
                let nd = d + 100;\n\
                let s0 = head[u];\n\
                let s1 = head[u + 1];\n\
                let start = if s0 >= 0 { s0 } else { 0 };\n\
                let stop = if s1 <= m { s1 } else { m };\n\
                var ei = start;\n\
                while ei < stop {\n\
                    let to = adj[ei] & 15;\n\
                    dist[to] = nd;\n\
                    ei = ei + 1;\n\
                }\n\
                print(dist[8], head[16], nd);\n\
            }\n";
        let (m0, m1, st, out) = check_all_engines_mir(src);
        assert_eq!(out.error, None);
        let (b0, o0) = count_checks(&m0);
        let (b1, o1) = count_checks(&m1);
        assert_eq!(b0 - b1, st.bounds_removed);
        assert_eq!(o0 - o1, st.overflow_removed);
        assert_eq!(b1, 0, "all Vec bounds checks in proved CSR+heap kernel must be eliminated, b0={b0}, b1={b1}");
        assert!(st.bounds_removed >= 12, "expected >= 12 Vec bounds checks removed, got {}", st.bounds_removed);
        assert!(st.overflow_removed >= 6, "expected >= 6 Int overflow checks removed, got {}", st.overflow_removed);
    }

    #[test]
    fn b2546_negative_soundness_pins_keep_checks_and_trap() {
        let cases: [(&str, &str); 8] = [
            // 1. vec_pop inside loop invalidates Vec length.
            (
                "pub fn main() { var v = vec_fill(4, 9); var i = 0; var s = 0; while i < 4 { s = s + v[i]; discard vec_pop(v); i = i + 1; } print(s); }",
                "index out of range",
            ),
            // 2. vec_clear invalidates Vec length.
            (
                "pub fn main() { var v = vec_fill(4, 9); vec_clear(v); print(v[0]); }",
                "index out of range",
            ),
            // 3. Mutating var Vec helper call invalidates Vec length.
            (
                "fn shrink(v: var Vec[Int]) { discard vec_pop(v); }\npub fn main() { var v = vec_fill(2, 5); let n = vec_len(v); shrink(v); print(v[n - 1]); }",
                "index out of range",
            ),
            // 4. Off-by-one `i <= vec_len(v)` traps at `i == n`.
            (
                "pub fn main() { let v = vec_fill(3, 1); let n = vec_len(v); var i = 0; var s = 0; while i <= n { s = s + v[i]; i = i + 1; } print(s); }",
                "index out of range",
            ),
            // 5. `i <= bound` at `bound == i64::MAX` must retain `i + 1` overflow check.
            (
                "fn step(bound: Int): Int { var i = 9223372036854775806; while i <= bound { i = i + 1; } i }\npub fn main() { print(step(9223372036854775807)); }",
                "integer overflow",
            ),
            // 6. `i + 2` under `i < bound` when `bound == i64::MAX` must retain overflow check.
            (
                "fn step2(bound: Int): Int { var i = 9223372036854775806; while i < bound { i = i + 2; } i }\npub fn main() { print(step2(9223372036854775807)); }",
                "integer overflow",
            ),
            // 7. Negative bitmask `x & (-1)` does not narrow upper bound below i64::MAX.
            (
                "fn mask_neg(x: Int): Int { let m = x & (0 - 1); m + 1 }\npub fn main() { print(mask_neg(9223372036854775807)); }",
                "integer overflow",
            ),
            // 8. Right shift of negative `x = -8` is NOT non-negative and must trap on `v[x >> 1]`.
            (
                "fn bad_shr(v: borrow Vec[Int], x: Int): Int { let idx = x >> 1; if idx < vec_len(v) { v[idx] } else { 0 } }\npub fn main() { let v = vec_fill(8, 3); print(bad_shr(v, 0 - 8)); }",
                "index out of range",
            ),
        ];
        for (src, expect_err) in cases {
            let (m0, m1, _st, out) = check_all_engines_mir(src);
            let err = out.error.as_deref().unwrap_or("");
            assert!(err.contains(expect_err), "expected `{expect_err}` on:\n{src}\ngot: {err:?}");
            // Confirm at least 1 check remained on the trapping program.
            let (b1, o1) = count_checks(&m1);
            let (b0, o0) = count_checks(&m0);
            assert!(b1 + o1 >= 1 && (b1 == b0 || o1 == o0), "trapping check must stay on:\n{src}");
        }
    }

    #[test]
    fn b2547_outline_nonsuspending_hot_loops_extracts_helper_and_preserves_ops() {
        let src = "\
            fn mix(x: Int, y: Int): Int { (x ^ y) + 1 }\n\
            pub fn main() with Disk, Suspend {\n\
                var sbuf = bytes_new(16);\n\
                let q = match stdin_read(sbuf, 0, 16) { Ok(n) => if n > 0 { n } else { 5 }, Err(_) => 5 };\n\
                let weights = vec_fill(8, 3);\n\
                var acc_vec = vec_fill(8, 0);\n\
                var qi = 0;\n\
                var digest = 0;\n\
                while qi < q {\n\
                    var j = 0;\n\
                    while j < 8 {\n\
                        let w = weights[j];\n\
                        let nxt = mix(acc_vec[j], w + qi);\n\
                        acc_vec[j] = nxt;\n\
                        digest = digest + nxt;\n\
                        j = j + 1;\n\
                    }\n\
                    qi = qi + 1;\n\
                }\n\
                print(digest, acc_vec[7]);\n\
            }\n";
        let (_m0, m1, _st, out) = check_all_engines_mir(src);
        assert_eq!(out.error, None);
        let helpers: Vec<&MirFn> = m1.fns.iter().filter(|f| f.name.starts_with("__cm_outline_")).collect();
        assert_eq!(helpers.len(), 1, "outermost loop (containing inner loop) must outline into 1 helper");
        let h = helpers[0];
        assert!(h.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "helper name must be C-clean: {}", h.name);
        assert!(!h.facts.may_suspend);
        assert!(h.facts.effects.is_empty());
        assert_eq!(h.borrowed.len(), h.nparams);
        for p in 0..h.nparams {
            assert!(h.locals[p].ty.is_some(), "param {p} must have concrete type");
        }
    }

    #[test]
    fn b2547_does_not_outline_loop_containing_suspend() {
        let src = "\
            pub fn main() with Suspend {\n\
                var i = 0;\n\
                while i < 3 {\n\
                    yield();\n\
                    i = i + 1;\n\
                }\n\
                print(i);\n\
            }\n";
        let (_m0, m1, _st, out) = check_all_engines_mir(src);
        assert_eq!(out.error, None);
        assert!(!m1.fns.iter().any(|f| f.name.starts_with("__cm_outline_")));
    }
}
