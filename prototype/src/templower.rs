//! Lane 576 (TMP-B1, ruling 118.38, DECISIONS 117.576): `templower` writes the normal form of temporaries.
//!
//! A value expression that is the base of a field or index read (a call, `e?`, a block, `if`, `match`, ...) is a temporary
//! (R-TMP-1). The pass gives each one a hidden `let tmp#N = <base>;` (`#` cannot be written in source, as the parser's
//! `for#idx`), placed by R-TMP-2 and R-TMP-3, so that every engine (the interpreter, the MIR lowering and both C emitters)
//! receives only plain `let`s and blocks. It runs in `front_end_typed` after check 1 (the program as written) and before
//! `patlower::unmark` and `mono`, because the facts it reads are node addresses. When it changed a function the whole program
//! is checked again (check 2); a function whose normal form check 2 refuses is restored as written and the program is checked
//! once more (check 3). `CAIMAN_TEMPS=off` turns the pass off, `CAIMAN_TEMPS=report` prints one line per changed function.

use crate::parser::{BinOp, Block, Expr, ExprKind, Program, Stmt};
use crate::testlower::Visit;
use crate::types::TempFacts;
use std::collections::{HashMap, HashSet};

/// `CAIMAN_TEMPS`: unset or `on` runs the pass, `off` does not, `report` runs it and prints what it did to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    On,
    Report,
}

/// The mode `CAIMAN_TEMPS` names (anything else than `off` and `report` is on).
pub fn mode() -> Mode {
    match std::env::var("CAIMAN_TEMPS").as_deref() {
        Ok("off") => Mode::Off,
        Ok("report") => Mode::Report,
        _ => Mode::On,
    }
}

/// What the normal form did to one program.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// Each function the pass changed: its name, its temporaries (keys of `temp_bases`) and the hidden `let`s written.
    pub changed: Vec<(String, usize, usize)>,
    /// Each changed function that check 2 refused and that is restored as written: its name, the code of the first error of
    /// check 2 in it (`E0104`), that error's line, and whether its first line names a hidden `tmp#` name.
    pub restored: Vec<(String, String, usize, bool)>,
    /// The whole-program checks run after check 1: 0 (no function changed), 1 (check 2) or 2 (checks 2 and 3).
    pub checks: usize,
}

/// Bits of the plan flags of one expression node (the facts of `TempFacts` read once, before anything moves).
const TEMP_BASE: u8 = 1;
const ALIASING: u8 = 2;
/// A read, by value or lent, of a `var` place whose type holds no unique part (`TempFacts::copy_reads`): a write to the `var`
/// is visible to it. A consumer binds it unless the callee's parameter is `var` (a true lend, which stays in place).
const COPY: u8 = 4;

/// One node of the plan: its kind, its flags, and the names its own evaluation moves: for a temporary base `TempFacts::base_moves`
/// (lane 587 fix round 1), for any other node `TempFacts::op_moves` (lane 592 D3).
type Step<'a> = (std::mem::Discriminant<ExprKind>, u8, &'a [String]);

/// The scan of one function body: every expression in the pre-order of `testlower::walk_expr`, with its kind and its flags.
struct Scan<'a> {
    facts: &'a TempFacts,
    plan: Vec<Step<'a>>,
    matched: HashSet<usize>,
}

impl<'a> Visit for Scan<'a> {
    fn expr(&mut self, e: &mut Expr) {
        let facts: &'a TempFacts = self.facts;
        let k = crate::tailcall::key(e);
        let mut flags = 0;
        let moves: &'a [String];
        if facts.temp_bases.contains(&k) {
            flags |= TEMP_BASE;
            self.matched.insert(k);
            moves = facts.base_moves.get(&k).map_or(&[][..], Vec::as_slice);
        } else {
            moves = facts.op_moves.get(&k).map_or(&[][..], Vec::as_slice);
        }
        if facts.aliasing_reads.contains(&k) {
            flags |= ALIASING;
        }
        if facts.copy_reads.contains(&k) {
            flags |= COPY;
        }
        self.plan.push((std::mem::discriminant(&e.kind), flags, moves));
    }
}

/// A `let` the rewrite has made and not placed yet. A temporary's `let` carries the names its base moves (lane 587 fix round 1).
struct Pending {
    name: String,
    init: Expr,
    moves: Vec<String>,
}

/// What `Rw::ex` returns for one expression: the lets it hands to its parent, its plan flags, and whether it is inert (unobservable
/// where it stands: a literal, a place that is not a copy read, or a literal built of inert parts).
struct R {
    pend: Vec<Pending>,
    flags: u8,
    inert: bool,
}

/// The rewriting walk of one function (D2): a cursor over the plan and the counters.
struct Rw<'a> {
    fname: &'a str,
    plan: &'a [Step<'a>],
    cur: usize,
    next_tmp: usize,
    temps: usize,
    lets: usize,
    /// The `var`-ness of the parameters of every function (by name) and of every trait method (by `Trait::m`, the receiver
    /// first), built once by `run`: a `var` argument is a true lend (R-VAR-3) and stays in the call.
    var_params: &'a HashMap<String, Vec<bool>>,
}

fn lost(fname: &str) -> String {
    format!("error: internal error: templower: `{}` lost its place in the walk of its body", fname)
}

fn take_expr(e: &mut Expr) -> Expr {
    let line = e.line;
    std::mem::replace(e, Expr { line, kind: ExprKind::Bool(false) })
}

fn let_stmt(p: Pending) -> Stmt {
    let line = p.init.line;
    Stmt::Let { name: p.name, ty: None, value: p.init, line }
}

fn block_expr(stmts: Vec<Stmt>, tail: Option<Expr>, line: usize) -> Expr {
    Expr { line, kind: ExprKind::Block(Block { stmts, tail: tail.map(Box::new) }) }
}

/// A name, or a field of a place.
fn is_place(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Var(_) => true,
        ExprKind::Field { base, .. } => is_place(base),
        _ => false,
    }
}

/// A literal that cannot be observed whichever operand runs first.
fn lit_inert(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => true,
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) => lit_inert(x),
        _ => false,
    }
}

/// The operand `j` of a consumer, in walk order.
fn operand_mut(e: &mut Expr, j: usize) -> Option<&mut Expr> {
    match &mut e.kind {
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => args.get_mut(j),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.get_mut(j).map(|f| &mut f.1),
        ExprKind::Method { recv, args, .. } => {
            if j == 0 {
                Some(&mut **recv)
            } else {
                args.get_mut(j - 1)
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => Some(if j == 0 { &mut **lhs } else { &mut **rhs }),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => Some(&mut **x),
        ExprKind::Decode { arg, .. } => Some(&mut **arg),
        ExprKind::Is { scrut, .. } | ExprKind::Match { scrut, .. } => Some(&mut **scrut),
        _ => None,
    }
}

/// Lane 587 fix round 1 (ruling 118.57): the names that the bases of the pending `let`s of `o` move (`TempFacts::base_moves`).
fn moved_names(o: &R) -> impl Iterator<Item = &str> {
    o.pend.iter().flat_map(|p| p.moves.iter().map(String::as_str))
}

/// Whether the operand `op` reads one of `names`: the `let` that moves the name runs before `op` unless `op` is bound first.
fn reads_any(op: &mut Expr, names: &HashSet<&str>) -> bool {
    let mut v = Reads { names, hit: false };
    crate::testlower::walk_expr(op, &mut v);
    v.hit
}

/// The walk of `reads_any`: a `Var` that is one of `names`.
struct Reads<'n, 's> {
    names: &'n HashSet<&'s str>,
    hit: bool,
}

impl Visit for Reads<'_, '_> {
    fn expr(&mut self, e: &mut Expr) {
        if let ExprKind::Var(n) = &e.kind {
            self.hit |= self.names.contains(n.as_str());
        }
    }
}

impl<'a> Rw<'a> {
    fn fresh(&mut self) -> String {
        self.next_tmp += 1;
        format!("tmp#{}", self.next_tmp)
    }

    /// Takes the next plan entry for the original node `e` and returns its flags.
    fn enter(&mut self, e: &Expr) -> Result<u8, String> {
        match self.plan.get(self.cur) {
            Some((d, flags, _)) if *d == std::mem::discriminant(&e.kind) => {
                self.cur += 1;
                Ok(*flags)
            }
            _ => Err(lost(self.fname)),
        }
    }

    fn lets_of(&mut self, pend: Vec<Pending>) -> Vec<Stmt> {
        self.lets += pend.len();
        pend.into_iter().map(let_stmt).collect()
    }

    /// A scope: the pending lets of `e` stay inside it, as `{ <lets>; e }`.
    fn scope(&mut self, e: &mut Expr) -> Result<(), String> {
        let r = self.ex(e, false)?;
        if !r.pend.is_empty() {
            let line = e.line;
            let lets = self.lets_of(r.pend);
            let inner = take_expr(e);
            *e = block_expr(lets, Some(inner), line);
        }
        Ok(())
    }

    fn norm_block(&mut self, b: &mut Block) -> Result<(), String> {
        let stmts = std::mem::take(&mut b.stmts);
        let mut out: Vec<Stmt> = Vec::with_capacity(stmts.len());
        for s in stmts {
            self.stmt(s, &mut out)?;
        }
        if let Some(t) = b.tail.as_mut() {
            let r = self.ex(t, false)?;
            let lets = self.lets_of(r.pend);
            out.extend(lets);
        }
        b.stmts = out;
        Ok(())
    }

    /// A statement whose value has pending lets becomes `{ <lets>; <statement> }` as an expression statement.
    fn wrap_stmt(&mut self, pend: Vec<Pending>, s: Stmt, line: usize, out: &mut Vec<Stmt>) {
        if pend.is_empty() {
            out.push(s);
            return;
        }
        let mut stmts = self.lets_of(pend);
        stmts.push(s);
        out.push(Stmt::Expr(block_expr(stmts, None, line)));
    }

    fn stmt(&mut self, s: Stmt, out: &mut Vec<Stmt>) -> Result<(), String> {
        match s {
            Stmt::Let { name, ty, mut value, line } => {
                let r = self.ex(&mut value, false)?;
                let lets = self.lets_of(r.pend);
                out.extend(lets);
                out.push(Stmt::Let { name, ty, value, line });
            }
            Stmt::Var { name, ty, mut value, line } => {
                let r = self.ex(&mut value, false)?;
                let lets = self.lets_of(r.pend);
                out.extend(lets);
                out.push(Stmt::Var { name, ty, value, line });
            }
            Stmt::LetFields { ty, fields, rest, mut value, line } => {
                let r = self.ex(&mut value, false)?;
                let lets = self.lets_of(r.pend);
                out.extend(lets);
                out.push(Stmt::LetFields { ty, fields, rest, value, line });
            }
            Stmt::LetPair { tx, rx, mut value, line } => {
                let r = self.ex(&mut value, false)?;
                let lets = self.lets_of(r.pend);
                out.extend(lets);
                out.push(Stmt::LetPair { tx, rx, value, line });
            }
            Stmt::Expr(mut e) => {
                let r = self.ex(&mut e, false)?;
                let line = e.line;
                self.wrap_stmt(r.pend, Stmt::Expr(e), line, out);
            }
            Stmt::Discard(mut e) => {
                let r = self.ex(&mut e, false)?;
                let line = e.line;
                self.wrap_stmt(r.pend, Stmt::Discard(e), line, out);
            }
            Stmt::Return(mut e, l) => {
                let r = self.ex(&mut e, false)?;
                self.wrap_stmt(r.pend, Stmt::Return(e, l), l, out);
            }
            Stmt::SetVar { name, mut value, line } => {
                let r = self.ex(&mut value, false)?;
                self.wrap_stmt(r.pend, Stmt::SetVar { name, value, line }, line, out);
            }
            Stmt::Assign { base, path, mut value, line } => {
                let r = self.ex(&mut value, false)?;
                self.wrap_stmt(r.pend, Stmt::Assign { base, path, value, line }, line, out);
            }
            Stmt::IndexAssign { base, vec_path, mut index, path, mut value, line } => {
                let mut pend = self.ex(&mut index, false)?.pend;
                pend.extend(self.ex(&mut value, false)?.pend);
                self.wrap_stmt(pend, Stmt::IndexAssign { base, vec_path, index, path, value, line }, line, out);
            }
            Stmt::While { mut cond, mut body, line } => {
                self.scope(&mut cond)?;
                self.norm_block(&mut body)?;
                out.push(Stmt::While { cond, body, line });
            }
            other @ (Stmt::Break(_) | Stmt::Continue(_)) => out.push(other),
        }
        Ok(())
    }

    /// The base of a field or index read: rewritten as a link of the chain; a temporary base becomes `tmp#N` and its `let` joins
    /// the pending lets of the base itself.
    fn chain_base(&mut self, base: &mut Expr) -> Result<Vec<Pending>, String> {
        let at = self.cur;
        let r = self.ex(base, true)?;
        let mut pend = r.pend;
        if r.flags & TEMP_BASE != 0 {
            let name = self.fresh();
            let line = base.line;
            let init = std::mem::replace(base, Expr { line, kind: ExprKind::Var(name.clone()) });
            let moves = self.plan.get(at).map_or(Vec::new(), |s| s.2.to_vec());
            pend.push(Pending { name, init, moves });
            self.temps += 1;
        }
        Ok(pend)
    }

    fn chain(&mut self, e: &mut Expr, flags: u8, in_chain: bool) -> Result<R, String> {
        let line = e.line;
        let pend = match &mut e.kind {
            ExprKind::Field { base, .. } => self.chain_base(base)?,
            ExprKind::Index { base, index } => {
                let mut p = self.chain_base(base)?;
                p.extend(self.ex(index, false)?.pend);
                p
            }
            _ => return Err(lost(self.fname)),
        };
        if pend.is_empty() {
            let inert = flags & COPY == 0 && matches!(e.kind, ExprKind::Field { .. }) && is_place(e);
            return Ok(R { pend, flags, inert });
        }
        if in_chain || flags & ALIASING != 0 {
            return Ok(R { pend, flags, inert: false });
        }
        // The top of the chain, a value read (R-TMP-1, R-TMP-2): the lets stay with the read.
        let lets = self.lets_of(pend);
        let inner = take_expr(e);
        *e = block_expr(lets, Some(inner), line);
        Ok(R { pend: Vec::new(), flags, inert: false })
    }

    /// The `var`-ness of the parameters of the function a consumer calls: a `Call` by its name, a `Method` or a `StaticCall` by
    /// the full name its site holds (`Trait::m[Type]`), else by the trait's declaration `Trait::m`. Operand `j` is parameter `j`
    /// (the receiver of a `Method` is operand 0 and parameter 0: the checker calls `Trait::m[Type]` with the receiver first).
    /// `None` for any other consumer, a builtin and a name no function holds.
    fn callee_vars(&self, e: &Expr) -> Option<&'a Vec<bool>> {
        let site = match &e.kind {
            ExprKind::Call { name, .. } => return self.var_params.get(name.as_str()),
            ExprKind::Method { site, .. } | ExprKind::StaticCall { site, .. } => site,
            _ => return None,
        };
        let full = site.borrow().clone()?;
        if let Some(v) = self.var_params.get(full.as_str()) {
            return Some(v);
        }
        let decl = full.split('[').next().unwrap_or("");
        self.var_params.get(decl)
    }

    /// One operand of a consumer: rewritten by `ex`; `ats` gets the plan index of its own entry (lane 592 D2: the names it moves).
    fn op(&mut self, e: &mut Expr, ats: &mut Vec<usize>) -> Result<R, String> {
        ats.push(self.cur);
        self.ex(e, false)
    }

    /// A consumer (R-TMP-2): its operands are rewritten in walk order; when one of them hands up lets, every operand that is not
    /// inert and is not a `var` argument is bound in order (the operand that holds the temporary gives its lets in its place),
    /// the lets go before the consumer, and the whole is a block that ends with the consumer. A `var` argument is a true lend, the
    /// callee writes through it, so it stays in place even when it is a copy read. Lane 587 fix round 1 (ruling 118.57): an inert
    /// operand that reads a name a later temporary's base moves is bound too, else the hidden `let` would move it before the read.
    /// Lane 592 D2 (ruling 118.59): the same for a name that a bound operand after it moves (`TempFacts::op_moves`: `take_k(m)` in
    /// `g4(m.k, take_k(m), mkn(i).buf)`), counting the operands the rule binds, from the last operand that holds a temporary back to the first.
    fn consumer(&mut self, e: &mut Expr, flags: u8) -> Result<R, String> {
        let line = e.line;
        let mut ops: Vec<R> = Vec::new();
        let mut ats: Vec<usize> = Vec::new();
        match &mut e.kind {
            ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    ops.push(self.op(a, &mut ats)?);
                }
            }
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                for (_, f) in fields {
                    ops.push(self.op(f, &mut ats)?);
                }
            }
            ExprKind::Method { recv, args, .. } => {
                ops.push(self.op(recv, &mut ats)?);
                for a in args {
                    ops.push(self.op(a, &mut ats)?);
                }
            }
            ExprKind::Binary { op, lhs, rhs, .. } => {
                ops.push(self.op(lhs, &mut ats)?);
                if matches!(op, BinOp::And | BinOp::Or) {
                    self.scope(rhs)?;
                } else {
                    ops.push(self.op(rhs, &mut ats)?);
                }
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => ops.push(self.op(x, &mut ats)?),
            ExprKind::Decode { arg, .. } => ops.push(self.op(arg, &mut ats)?),
            ExprKind::Is { scrut, .. } => ops.push(self.op(scrut, &mut ats)?),
            ExprKind::Match { scrut, arms } => {
                ops.push(self.op(scrut, &mut ats)?);
                for a in arms {
                    self.scope(&mut a.body)?;
                }
            }
            _ => return Err(lost(self.fname)),
        }
        if ops.iter().all(|o| o.pend.is_empty()) {
            let inert = match &e.kind {
                ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) => lit_inert(x),
                ExprKind::StructLit { .. } | ExprKind::Variant { .. } | ExprKind::VecLit(_) => ops.iter().all(|o| o.inert),
                ExprKind::Call { name, .. } if name == "dyn" && ops.len() == 1 => ops[0].inert,
                _ => false,
            };
            return Ok(R { pend: Vec::new(), flags, inert });
        }
        // The table of D2 (study section 5.2): the operands that run before the last one that holds a temporary and are not inert
        // are bound first, in order; the pending lets follow; the operands after it stay in the call. A `var` argument is never
        // bound (it stays a lend). An inert operand that reads a name that a later pending `let` moves (fix round 1) or that a later
        // operand the rule binds moves (lane 592 D2) is bound too: `moved` holds those names, from the operand `m` back to operand `j`.
        let callee = self.callee_vars(e);
        let plan = self.plan;
        let m = ops.iter().rposition(|o| !o.pend.is_empty()).unwrap_or(0);
        let mut binds = vec![false; m];
        let mut moved: HashSet<&str> = moved_names(&ops[m]).collect();
        for j in (0..m).rev() {
            let var_arg = callee.and_then(|v| v.get(j)).copied().unwrap_or(false);
            binds[j] = ops[j].pend.is_empty() && !var_arg && (!ops[j].inert || (!moved.is_empty() && reads_any(operand_mut(e, j).ok_or_else(|| lost(self.fname))?, &moved)));
            moved.extend(moved_names(&ops[j]));
            if binds[j] {
                moved.extend(plan.get(ats[j]).map_or(&[][..], |s| s.2).iter().map(String::as_str));
            }
        }
        let mut lets: Vec<Stmt> = Vec::new();
        for j in 0..=m {
            let pend = std::mem::take(&mut ops[j].pend);
            if j < m && binds[j] {
                let name = self.fresh();
                let slot = operand_mut(e, j).ok_or_else(|| lost(self.fname))?;
                let l = slot.line;
                let init = std::mem::replace(slot, Expr { line: l, kind: ExprKind::Var(name.clone()) });
                lets.push(let_stmt(Pending { name, init, moves: Vec::new() }));
                self.lets += 1;
            }
            let more = self.lets_of(pend);
            lets.extend(more);
        }
        let inner = take_expr(e);
        *e = block_expr(lets, Some(inner), line);
        Ok(R { pend: Vec::new(), flags, inert: false })
    }

    /// One expression in the normal form (the table of D2). Enters the original node first, so the plan is read in the order of
    /// `testlower::walk_expr`.
    fn ex(&mut self, e: &mut Expr, in_chain: bool) -> Result<R, String> {
        let flags = self.enter(e)?;
        let done = |inert: bool| Ok(R { pend: Vec::new(), flags, inert });
        match &mut e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => done(true),
            ExprKind::Var(_) => done(flags & COPY == 0),
            ExprKind::Field { .. } | ExprKind::Index { .. } => self.chain(e, flags, in_chain),
            ExprKind::If { cond, then, els } => {
                self.scope(cond)?;
                self.norm_block(then)?;
                if let Some(b) = els {
                    self.norm_block(b)?;
                }
                done(false)
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => {
                self.norm_block(b)?;
                done(false)
            }
            ExprKind::Arena { budget, block, .. } => {
                if let Some(b) = budget {
                    self.scope(b)?;
                }
                self.norm_block(block)?;
                done(false)
            }
            ExprKind::With { value, body, .. } => {
                self.scope(value)?;
                self.norm_block(body)?;
                done(false)
            }
            ExprKind::Select { arms, .. } => {
                for a in arms.iter_mut() {
                    match &mut a.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. } => self.scope(chan)?,
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.scope(chan)?;
                            self.scope(val)?;
                        }
                        crate::parser::SelectArmKind::CtxDone { ctx, .. } => self.scope(ctx)?,
                        crate::parser::SelectArmKind::After(ms) => self.scope(ms)?,
                        crate::parser::SelectArmKind::Default => {}
                    }
                }
                for a in arms.iter_mut() {
                    self.scope(&mut a.body)?;
                }
                done(false)
            }
            _ => self.consumer(e, flags),
        }
    }
}

/// D2: rewrites to the normal form every function of `prog` that holds a key of `facts.temp_bases`. Returns, for each changed
/// function, its name, its temporaries and the hidden `let`s written. An `Err` is an internal error: a key that matches no node.
pub fn run(prog: &mut Program, facts: &TempFacts) -> Result<Vec<(String, usize, usize)>, String> {
    if facts.temp_bases.is_empty() {
        return Ok(Vec::new());
    }
    // The keys of each function, with their lines, in a fixed order.
    let mut by_fn: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    let mut keys: Vec<usize> = facts.temp_bases.iter().copied().collect();
    keys.sort_unstable();
    for k in keys {
        match facts.at.get(&k) {
            Some((name, line)) => by_fn.entry(name.as_str()).or_default().push((*line, k)),
            None => return Err(format!("error: internal error: templower: a temporary (key {}) has no function and no line", k)),
        }
    }
    let mut names: Vec<&str> = by_fn.keys().copied().collect();
    names.sort_unstable();
    // Plan first: read every fact before any node moves. One pass over the functions (a program dense in temporaries has
    // thousands of them: no lookup by name per function).
    let mut plans: Vec<(usize, Vec<Step<'_>>)> = Vec::new();
    let mut matched: HashSet<usize> = HashSet::new();
    let mut found: HashSet<&str> = HashSet::new();
    for (i, f) in prog.fns.iter_mut().enumerate() {
        let Some((&name, _)) = by_fn.get_key_value(f.name.as_str()) else { continue };
        found.insert(name);
        let mut scan = Scan { facts, plan: Vec::new(), matched: HashSet::new() };
        crate::testlower::walk_block(&mut f.body, &mut scan);
        matched.extend(scan.matched);
        plans.push((i, scan.plan));
    }
    for name in &names {
        let missing = if found.contains(name) { by_fn[name].iter().filter(|(_, k)| !matched.contains(k)).map(|t| t.0).min() } else { by_fn[name].iter().map(|t| t.0).min() };
        if let Some(line) = missing {
            return Err(format!("error: internal error: templower: a temporary of `{}` at line {} matches no node", name, line));
        }
    }
    // The `var`-ness of the parameters of each function and, as `Trait::m`, of each method a trait declares.
    let mut var_params: HashMap<String, Vec<bool>> = HashMap::new();
    for t in &prog.traits {
        for m in &t.methods {
            var_params.insert(format!("{}::{}", t.name, m.name), m.params.iter().map(|p| p.ty.name == "var").collect());
        }
    }
    for f in &prog.fns {
        var_params.insert(f.name.clone(), f.params.iter().map(|p| p.ty.name == "var").collect());
    }
    // T65 fix round 2: a `borrow` parameter its function sets a cell through is an in/out lend (lane 515: `lower::lend_cells_as_var`
    // passes it as a `var` one after the checks), so its argument stays in the call as a `var` argument does; a bound copy would
    // take the callee's `set` (`setb(k, mk(3).buf)` then `k.c.get()`).
    for (name, sets) in crate::types::cell_set_params(prog) {
        if let Some(v) = var_params.get_mut(&name) {
            for (slot, set) in v.iter_mut().zip(sets) {
                *slot |= set;
            }
        }
    }
    let mut out = Vec::new();
    for (i, plan) in &plans {
        let f = &mut prog.fns[*i];
        let name = f.name.clone();
        let mut rw = Rw { fname: &name, plan, cur: 0, next_tmp: 0, temps: 0, lets: 0, var_params: &var_params };
        rw.norm_block(&mut f.body)?;
        if rw.cur != plan.len() {
            return Err(lost(&name));
        }
        if rw.temps > 0 {
            let (temps, lets) = (rw.temps, rw.lets);
            out.push((name.clone(), temps, lets));
        }
    }
    Ok(out)
}

/// The line of an error (the number after its last ` at line ` on its first line) and its code (`E0104` of `error[E0104]`).
fn error_line(msg: &str) -> usize {
    msg.lines().next().unwrap_or("").rsplit(" at line ").next().and_then(|n| n.trim().parse().ok()).unwrap_or(0)
}

fn error_code(msg: &str) -> String {
    let first = msg.lines().next().unwrap_or("");
    match first.strip_prefix("error[").and_then(|r| r.split(']').next()) {
        Some(code) if !code.is_empty() => code.to_string(),
        _ => "E0000".to_string(),
    }
}

/// Every line a function holds: its own, each expression's and each statement's.
struct Lines(HashSet<usize>);

impl Visit for Lines {
    fn expr(&mut self, e: &mut Expr) {
        self.0.insert(e.line);
    }
    fn block(&mut self, b: &mut Block) {
        for s in &b.stmts {
            match s {
                Stmt::Let { line, .. }
                | Stmt::Var { line, .. }
                | Stmt::SetVar { line, .. }
                | Stmt::Assign { line, .. }
                | Stmt::IndexAssign { line, .. }
                | Stmt::LetPair { line, .. }
                | Stmt::LetFields { line, .. }
                | Stmt::While { line, .. } => {
                    self.0.insert(*line);
                }
                Stmt::Return(_, line) | Stmt::Break(line) | Stmt::Continue(line) => {
                    self.0.insert(*line);
                }
                Stmt::Expr(_) | Stmt::Discard(_) => {}
            }
        }
    }
}

/// A whole-program check after the pass (check 2 and check 3): the errors, and the temporaries of the program as it stands.
fn check_again(prog: &Program) -> (Vec<String>, TempFacts) {
    let report = crate::checker::check(prog);
    if !report.errors.is_empty() {
        return (report.errors, TempFacts::default());
    }
    let (errs, _, _, facts) = crate::types::check_infer_facts(prog, &report.inferred);
    (errs, facts.temps)
}

/// D3: the pass, then check 2 when it changed a function, the restore of each function check 2 refuses, check 3, and the
/// invariant (the facts of the last check hold no temporary base outside a restored function). With `Mode::Report` it prints
/// `report_lines` to stderr. An `Err` holds the internal errors.
pub fn normal_form(prog: &mut Program, facts: &TempFacts, mode: Mode) -> Result<Stats, Vec<String>> {
    if mode == Mode::Off || facts.temp_bases.is_empty() {
        return Ok(Stats::default());
    }
    // The bodies as written, of every function that holds a temporary.
    let holders: HashSet<&str> = facts.at.values().map(|(n, _)| n.as_str()).collect();
    let saved: Vec<(usize, Block)> = prog.fns.iter().enumerate().filter(|(_, f)| holders.contains(f.name.as_str())).map(|(i, f)| (i, f.body.clone())).collect();
    let mut stats = Stats::default();
    stats.changed = run(prog, facts).map_err(|e| vec![e])?;
    if stats.changed.is_empty() {
        return Ok(stats);
    }
    stats.checks = 1;
    let (errs, mut last) = check_again(prog);
    if !errs.is_empty() {
        // The lines of every changed function, in its normal form (one pass over the functions).
        let changed: HashSet<&str> = stats.changed.iter().map(|c| c.0.as_str()).collect();
        let mut owners: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut all: Vec<usize> = Vec::new();
        for (i, f) in prog.fns.iter_mut().enumerate().filter(|(_, f)| changed.contains(f.name.as_str())) {
            let mut v = Lines(HashSet::new());
            v.0.insert(f.line);
            crate::testlower::walk_block(&mut f.body, &mut v);
            for l in v.0 {
                owners.entry(l).or_default().push(i);
            }
            all.push(i);
        }
        let mut first: Vec<(usize, String, usize, bool)> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        let mut internal: Vec<String> = Vec::new();
        for err in &errs {
            let line = error_line(err);
            let hit: &[usize] = if line == 0 { &all } else { owners.get(&line).map_or(&[], |v| v.as_slice()) };
            if hit.is_empty() {
                internal.push(format!("error: internal error: templower: check 2 refused a function the pass did not change: {}", err.lines().next().unwrap_or("")));
                continue;
            }
            let hidden = err.lines().next().unwrap_or("").contains("tmp#");
            for &i in hit {
                if seen.insert(i) {
                    first.push((i, error_code(err), line, hidden));
                }
            }
        }
        if !internal.is_empty() {
            return Err(internal);
        }
        for (i, body) in saved {
            if seen.contains(&i) {
                prog.fns[i].body = body;
            }
        }
        let by_index: HashMap<&str, &(usize, String, usize, bool)> = first.iter().map(|r| (prog.fns[r.0].name.as_str(), r)).collect();
        for (name, _, _) in &stats.changed {
            if let Some(r) = by_index.get(name.as_str()) {
                stats.restored.push((name.clone(), r.1.clone(), r.2, r.3));
            }
        }
        stats.checks = 2;
        let (errs3, facts3) = check_again(prog);
        if !errs3.is_empty() {
            let shown: Vec<String> = errs3.iter().map(|e| e.lines().next().unwrap_or("").to_string()).collect();
            return Err(vec![format!("error: internal error: templower: check 3 refused the program after the restore: {}", shown.join("; "))]);
        }
        last = facts3;
    }
    // The invariant: no temporary base is left outside a restored function.
    let restored: HashSet<&str> = stats.restored.iter().map(|r| r.0.as_str()).collect();
    let mut left: Vec<(String, usize)> = last
        .temp_bases
        .iter()
        .filter_map(|k| last.at.get(k))
        .filter(|(n, _)| !restored.contains(n.as_str()))
        .cloned()
        .collect();
    left.sort();
    if let Some((name, line)) = left.first() {
        return Err(vec![format!("error: internal error: templower: a temporary of `{}` at line {} is left in the normal form", name, line)]);
    }
    if mode == Mode::Report {
        for l in report_lines(&stats) {
            eprintln!("{}", l);
        }
    }
    Ok(stats)
}

/// The `CAIMAN_TEMPS=report` lines of one program: `temps: fn NAME: N temporaries` for a changed function, or
/// `temps: fn NAME: as written (E0104 at line L)` for a restored one. A refusal whose first line names no hidden `tmp#` name says
/// so (`as written (E0599 at line L, not on a tmp# name)`): that is the reversal trigger of D3, which a sweep must see.
pub fn report_lines(stats: &Stats) -> Vec<String> {
    stats
        .changed
        .iter()
        .map(|(name, temps, _)| match stats.restored.iter().find(|r| &r.0 == name) {
            Some((_, code, line, hidden)) => format!("temps: fn {}: as written ({} at line {}{})", name, code, line, if *hidden { "" } else { ", not on a tmp# name" }),
            None => format!("temps: fn {}: {} temporaries", name, temps),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{BinOp, Block, Expr, ExprKind, Pat, Stmt};

    /// Check 1 as `front_end_typed` runs it, on a source; returns the program and its temporary facts.
    fn checked(src: &str) -> (Program, TempFacts) {
        let mut prog = crate::parser::parse(src).expect("the source parses");
        let (_, _, _, temps) = crate::front_end_checks(&mut prog, None).expect("check 1 accepts the source");
        (prog, temps)
    }

    /// The normal form of a source (mode on) and what the pass did.
    fn lowered(src: &str) -> (Program, Stats) {
        let (mut prog, temps) = checked(src);
        let stats = normal_form(&mut prog, &temps, Mode::On).expect("no internal error");
        (prog, stats)
    }

    /// The lines the interpreter prints for a source, through the whole front end (so through the pass).
    fn prints(src: &str) -> Vec<String> {
        let out = crate::run_source(src).expect("the front end accepts the source");
        assert_eq!(out.error, None, "{:?}", out.trace);
        out.trace.iter().filter_map(|l| l.split(" prints: ").nth(1).map(str::to_string)).collect()
    }

    fn op(o: BinOp) -> &'static str {
        match o {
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

    fn pat(p: &Pat) -> String {
        match p {
            Pat::Wild => "_".to_string(),
            Pat::Bind(n) => n.clone(),
            Pat::Variant { name, binds, .. } if binds.is_empty() => name.clone(),
            Pat::Variant { name, binds, .. } => format!("{}({})", name, binds.join(", ")),
            other => format!("{:?}", other),
        }
    }

    /// One line with every block written out (testlower::expr_text abbreviates blocks): binary operators in parentheses.
    fn show(e: &Expr) -> String {
        let list = |v: &[Expr]| v.iter().map(show).collect::<Vec<_>>().join(", ");
        match &e.kind {
            ExprKind::Int(n, _) => n.to_string(),
            ExprKind::Float(x) => format!("{:?}", x),
            ExprKind::Str(s) => format!("{:?}", s),
            ExprKind::Bool(b) => b.to_string(),
            ExprKind::Var(n) => n.clone(),
            ExprKind::Call { name, args, .. } => format!("{}({})", name, list(args)),
            ExprKind::Spawn { name, args } => format!("spawn {}({})", name, list(args)),
            ExprKind::Binary { op: o, lhs, rhs, .. } => format!("({} {} {})", show(lhs), op(*o), show(rhs)),
            ExprKind::Neg(x, _) => format!("-{}", show(x)),
            ExprKind::Not(x) => format!("!{}", show(x)),
            ExprKind::BitNot(x, _) => format!("~{}", show(x)),
            ExprKind::Try(x, _) => format!("{}?", show(x)),
            ExprKind::If { cond, then, els } => match els {
                Some(b) => format!("if {} {} else {}", show(cond), block(then), block(b)),
                None => format!("if {} {}", show(cond), block(then)),
            },
            ExprKind::Block(b) => block(b),
            ExprKind::TryBlock(b) => format!("try {}", block(b)),
            ExprKind::With { name, value, body, .. } => format!("with {} = {} {}", name, show(value), block(body)),
            ExprKind::StructLit { name, fields } => {
                format!("{} {{ {} }}", name, fields.iter().map(|(n, v)| format!("{}: {}", n, show(v))).collect::<Vec<_>>().join(", "))
            }
            ExprKind::Field { base, name } => format!("{}.{}", show(base), name),
            ExprKind::Arena { name, block: b, .. } => format!("arena {} {}", name, block(b)),
            ExprKind::NewIn { ty, region, .. } => format!("{}.new_in({}, ..)", ty, region),
            ExprKind::Decode { target, arg } => format!("decode[{}]({})", target.name, show(arg)),
            ExprKind::Method { recv, name, args, .. } => format!("{}.{}({})", show(recv), name, list(args)),
            ExprKind::Variant { ty, name, args } if args.is_empty() => format!("{}::{}", ty, name),
            ExprKind::Variant { ty, name, args } => format!("{}::{}({})", ty, name, list(args)),
            ExprKind::StaticCall { ty, name, args, .. } => format!("{}::{}({})", ty, name, list(args)),
            ExprKind::Match { scrut, arms } => {
                format!("match {} {{ {} }}", show(scrut), arms.iter().map(|a| format!("{} => {}", pat(&a.pat), show(&a.body))).collect::<Vec<_>>().join(", "))
            }
            ExprKind::Select { arms, .. } => {
                format!(
                    "select {{ {} }}",
                    arms.iter()
                        .map(|a| {
                            let hdr = match &a.kind {
                                crate::parser::SelectArmKind::Recv { bind, chan } => format!("{} <- recv({})", bind, show(chan)),
                                crate::parser::SelectArmKind::Send { chan, val } => format!("send({}, {})", show(chan), show(val)),
                                crate::parser::SelectArmKind::CtxDone { bind, ctx } => format!("{} <- ctx_done({})", bind, show(ctx)),
                                crate::parser::SelectArmKind::After(ms) => format!("after {}", show(ms)),
                                crate::parser::SelectArmKind::Default => "default".to_string(),
                            };
                            format!("{} => {}", hdr, show(&a.body))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            ExprKind::Is { scrut, pat: p, negated } => format!("{} is {}{}", show(scrut), if *negated { "not " } else { "" }, pat(p)),
            ExprKind::VecLit(elems) => format!("[{}]", list(elems)),
            ExprKind::Index { base, index } => format!("{}[{}]", show(base), show(index)),
        }
    }

    fn stmt(s: &Stmt) -> String {
        match s {
            Stmt::Let { name, value, .. } => format!("let {} = {};", name, show(value)),
            Stmt::Var { name, value, .. } => format!("var {} = {};", name, show(value)),
            Stmt::SetVar { name, value, .. } => format!("{} = {};", name, show(value)),
            Stmt::Expr(e) => format!("{};", show(e)),
            Stmt::Discard(e) => format!("discard {};", show(e)),
            Stmt::Return(e, _) => format!("return {};", show(e)),
            Stmt::While { cond, body, .. } => format!("while {} {}", show(cond), block(body)),
            Stmt::Break(_) => "break;".to_string(),
            Stmt::Continue(_) => "continue;".to_string(),
            Stmt::Assign { base, path, value, .. } => format!("{}.{} = {};", base, path.join("."), show(value)),
            Stmt::IndexAssign { base, vec_path, index, path, value, .. } => {
                let vp = if vec_path.is_empty() { base.clone() } else { format!("{}.{}", base, vec_path.join(".")) };
                let ep = if path.is_empty() { String::new() } else { format!(".{}", path.join(".")) };
                format!("{}[{}]{} = {};", vp, show(index), ep, show(value))
            }
            Stmt::LetPair { tx, rx, value, .. } => format!("let ({}, {}) = {};", tx, rx, show(value)),
            Stmt::LetFields { ty, fields, value, .. } => format!("let {} {{ {} }} = {};", ty, fields.join(", "), show(value)),
        }
    }

    fn block(b: &Block) -> String {
        let mut parts: Vec<String> = b.stmts.iter().map(stmt).collect();
        if let Some(t) = &b.tail {
            parts.push(show(t));
        }
        if parts.is_empty() {
            "{ }".to_string()
        } else {
            format!("{{ {} }}", parts.join(" "))
        }
    }

    /// The body of function `f` of `prog`, written out.
    fn body(prog: &Program, f: &str) -> String {
        block(&prog.fns.iter().find(|x| x.name == f).unwrap_or_else(|| panic!("no fn {}", f)).body)
    }

    const PRE: &str = "unique type R { buf: Bytes, k: Int }\nfn mk(n: Int): R { R { buf: bytes_new(n), k: n } }\nfn peek(b: borrow Bytes): Int { bytes_len(b) }\n";

    /// Row 1 of the table of D2 (a value read is bound where it stands) and the order of probe tmp/p/v1.cm: the copy read of
    /// `w` runs before `bumpr(w)` changes it, so `add(w, bumpr(w).k)` prints 1011 (a statement-level hoist prints 11011).
    #[test]
    fn templower_value_read_is_bound_where_it_stands_and_keeps_the_order_of_v1() {
        let src = "unique type R { buf: Bytes, k: Int }\nfn bump(x: var Int): Int { x = x + 10; x + 0 }\nfn bumpr(x: var Int): R { x = x + 10; R { buf: bytes_new(2), k: x + 0 } }\nfn add(a: Int, b: Int): Int { a * 1000 + b }\npub fn main() {\n    var v = 1;\n    print(add(v, bump(v)));\n    var w = 1;\n    print(add(w, bumpr(w).k));\n}\n";
        let (prog, stats) = lowered(src);
        assert_eq!(body(&prog, "main"), "{ var v = 1; print(add(v, bump(v))); var w = 1; print(add(w, { let tmp#1 = bumpr(w); tmp#1.k })); }");
        assert_eq!(stats.changed, vec![("main".to_string(), 1, 1)]);
        assert_eq!(prints(src), vec!["1011", "1011"]);
    }

    /// Row 2 (a consumer with a pending operand): the operands that run before the temporary and are value expressions or copy
    /// reads of a `var` are bound first, in order; a later operand stays in the call; the call returns before the drop.
    #[test]
    fn templower_consumer_binds_its_earlier_operands_then_the_temporary() {
        let src = format!(
            "{}fn g(x: var Int): Int {{ x = x + 1; x * 10 }}\nfn four(a: Int, b: Int, c: borrow Bytes, d: Int): Int {{ a * 1000 + b * 100 + bytes_len(c) * 10 + d }}\npub fn main() {{\n    var w = 1;\n    print(four(w, g(w), mk(w + 2).buf, w));\n}}\n",
            PRE
        );
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "main"), "{ var w = 1; print({ let tmp#2 = w; let tmp#3 = g(w); let tmp#1 = mk((w + 2)); four(tmp#2, tmp#3, tmp#1.buf, w) }); }");
        assert_eq!(stats.changed, vec![("main".to_string(), 1, 3)]);
        // w = 1 is read, g makes it 2 and gives 20, mk(4).buf has 4 bytes, the last w is 2.
        assert_eq!(prints(&src), vec!["3042"]);
    }

    /// Row 3 (`let` adoption, R-TMP-3): `let t = mk(7).buf;` keeps its temporary to the end of the block that holds the `let`, so
    /// a copy of `t` and `t` itself are both live (lane 542's B-1848 shape with a call in place of `r?`).
    #[test]
    fn templower_let_adopts_the_temporary_for_the_scope_of_the_binding() {
        let src = format!("{}pub fn main() {{\n    let t = mk(7).buf;\n    let c = t;\n    print(peek(c) + peek(t));\n}}\n", PRE);
        let (prog, _) = lowered(&src);
        assert_eq!(body(&prog, "main"), "{ let tmp#1 = mk(7); let t = tmp#1.buf; let c = t; print((peek(c) + peek(t))); }");
        assert_eq!(prints(&src), vec!["14"]);
    }

    /// Row 4 (a statement is a scope): `discard` and an expression statement wrap themselves in a block that holds the `let`.
    #[test]
    fn templower_discard_and_expression_statements_are_scopes() {
        let src = format!("{}pub fn main() {{\n    discard mk(3).buf;\n    mk(4).buf;\n    print(1);\n}}\n", PRE);
        let (prog, _) = lowered(&src);
        assert_eq!(body(&prog, "main"), "{ { let tmp#1 = mk(3); discard tmp#1.buf; }; { let tmp#2 = mk(4); tmp#2.buf; }; print(1); }");
        assert_eq!(prints(&src), vec!["1"]);
    }

    /// Row 5 (the condition of `if` and `while`, the right operand of `&&` and `||`, a `with` initializer are scopes): the
    /// temporary of a condition is made and dropped inside it, so once per test, and one of a lazy operand only when it runs.
    #[test]
    fn templower_conditions_and_lazy_operands_are_scopes() {
        let src = format!(
            "{}fn cnt(c: var Int): R {{ c = c + 1; mk(2) }}\npub fn main() {{\n    var i = 0;\n    var made = 0;\n    while peek(cnt(made).buf) > 0 && i < 3 {{ i = i + 1; }}\n    if i > 5 && peek(cnt(made).buf) > 0 {{ print(0); }}\n    if i > 5 || peek(cnt(made).buf) > 0 {{ print(made); }}\n}}\n",
            PRE
        );
        let (prog, _) = lowered(&src);
        let main = body(&prog, "main");
        assert!(main.contains("while (({ let tmp#1 = cnt(made); peek(tmp#1.buf) } > 0) && (i < 3)) { i = (i + 1); }"), "{}", main);
        assert!(main.contains("if ((i > 5) && ({ let tmp#2 = cnt(made); peek(tmp#2.buf) } > 0)) { print(0); }"), "{}", main);
        assert!(main.contains("if ((i > 5) || ({ let tmp#3 = cnt(made); peek(tmp#3.buf) } > 0)) { print(made); }"), "{}", main);
        // Four tests of the `while` (three turns and the last test), no call in the `&&` whose left side is false, one in the `||`.
        assert_eq!(prints(&src), vec!["5"]);
    }

    /// Row 6 (a block tail and a `match` arm keep the `let` inside; nothing is hoisted out): a borrow of a temporary as the value
    /// of the block or arm that drops it is refused by check 2 (E0104 on the hidden name), and that function runs as written.
    #[test]
    fn templower_tail_and_arm_keep_the_let_inside_and_a_refused_function_is_restored() {
        let src = format!(
            "{}fn inside(o: Option[Int]): Int {{ let s = {{ peek(mk(2).buf) }}; match o {{ Some(x) => peek(mk(x).buf), None => s }} }}\nfn escapes(n: Int): Int {{ let b = {{ mk(n).buf }}; peek(b) }}\npub fn main() {{ print(inside(Some(3)) + inside(None) + escapes(4)); }}\n",
            PRE
        );
        let (prog, stats) = lowered(&src);
        let inside = body(&prog, "inside");
        assert!(inside.starts_with("{ let s = { { let tmp#1 = mk(2); peek(tmp#1.buf) } }; match o { "), "{}", inside);
        assert!(inside.contains("{ let tmp#2 = mk(x); peek(tmp#2.buf) }"), "{}", inside);
        assert_eq!(body(&prog, "escapes"), "{ let b = { mk(n).buf }; peek(b) }", "restored as written");
        assert_eq!(stats.checks, 2, "check 2 refused `escapes`, so check 3 ran");
        assert_eq!(stats.restored.len(), 1, "{:?}", stats.restored);
        let (name, code, _, hidden) = &stats.restored[0];
        assert_eq!((name.as_str(), code.as_str(), *hidden), ("escapes", "E0104", true));
        assert_eq!(report_lines(&stats)[1], format!("temps: fn escapes: as written (E0104 at line {})", stats.restored[0].2));
        // inside(Some(3)) reads mk(3).buf, inside(None) is s (2), escapes(4) runs as written (4).
        assert_eq!(prints(&src), vec!["9"]);
    }

    /// Probe tmp/p/tc1.cm (R-TMP-2, R-TCE-1): a value read in the argument of a tail call is dropped before the call, which stays
    /// a tail call (no W1610) and runs 300000 levels deep.
    #[test]
    fn templower_tail_call_argument_read_keeps_the_tail_call() {
        let src = "unique type R { buf: Bytes, k: Int }\nfn mkr(n: Int): R { R { buf: bytes_new(2), k: n - 1 } }\nfn down(n: Int, acc: Int): Int { if n <= 0 { acc } else { down(mkr(n).k, acc + 1) } }\npub fn main() { print(down(300000, 0)); }\n";
        let (prog, stats) = lowered(src);
        assert_eq!(body(&prog, "down"), "{ if (n <= 0) { acc } else { down({ let tmp#1 = mkr(n); tmp#1.k }, (acc + 1)) } }");
        assert_eq!(stats.changed, vec![("down".to_string(), 1, 1)]);
        let warns = crate::tailcall::warnings(&prog);
        assert!(warns.iter().all(|w| !w.contains("W1610")), "{:?}", warns);
        // 300000 levels: run on a stack as large as the compiler's own (main.rs COMPILER_STACK_BYTES), as rule_tests.rs does.
        let deep = std::thread::Builder::new().stack_size(1 << 30).spawn(move || prints(src)).expect("spawn").join().expect("no panic");
        assert_eq!(deep, vec!["300000"]);
    }

    /// A temporary of a `while` test is made and dropped once per test (R-TMP-2): its `let` is inside the condition, not in the
    /// body and not before the loop.
    #[test]
    fn templower_while_test_temporary_is_made_once_per_test() {
        let src = format!("{}fn next(i: Int): R {{ mk(3 - i) }}\npub fn main() {{\n    var i = 0;\n    while peek(next(i).buf) > 0 {{ i = i + 1; }}\n    print(i);\n}}\n", PRE);
        let (prog, _) = lowered(&src);
        assert_eq!(body(&prog, "main"), "{ var i = 0; while ({ let tmp#1 = next(i); peek(tmp#1.buf) } > 0) { i = (i + 1); } print(i); }");
        assert_eq!(prints(&src), vec!["3"]);
    }

    /// B-1888's shape (R-TMP-6): an `Err` of `gi(i)?` after the temporary leaves the block that holds its `let`, so every engine
    /// drops it on that exit as it drops any `let`; the `?` stays after the temporary, as written.
    #[test]
    fn templower_err_after_the_temporary_leaves_the_block_that_holds_it() {
        let src = format!(
            "{}unique enum AppError {{ Bad }}\nimpl Error for AppError {{ code: \"E_APP\", retryable: false, personal: false }}\nfn gi(i: Int): Result[AppError, Int] {{ if i % 3 == 0 {{ Err(AppError::Bad) }} else {{ Ok(i) }} }}\nfn tw(b: borrow Bytes, k: Int): Int {{ bytes_len(b) + k }}\nfn one(i: Int): Result[AppError, Int] {{ Ok(tw(mk(i).buf, gi(i)?)) }}\npub fn main() {{\n    var i = 0;\n    var t = 0;\n    while i < 6 {{ t = t + match one(i) {{ Ok(v) => v, Err(_) => 100 }}; i = i + 1; }}\n    print(t);\n}}\n",
            PRE
        );
        let (prog, _) = lowered(&src);
        let one = body(&prog, "one");
        assert!(one.contains("{ let tmp#1 = mk(i); tw(tmp#1.buf, gi(i)?) }"), "{}", one);
        // i = 0 and 3 are Err (200); 1, 2, 4, 5 give 2i each (24).
        assert_eq!(prints(&src), vec!["224"]);
    }

    /// The pass run on its own output changes nothing: check 2's facts have no temporary base left in a function that was not
    /// restored (the invariant), so a second pass finds nothing to do.
    #[test]
    fn templower_pass_on_its_own_output_changes_nothing() {
        let src = format!("{}pub fn main() {{\n    let t = mk(5).buf;\n    print(peek(t) + mk(2).k + peek(mk(3).buf));\n}}\n", PRE);
        let (mut prog, temps) = checked(&src);
        let first = run(&mut prog, &temps).expect("no internal error");
        assert_eq!(first, vec![("main".to_string(), 3, 3)]);
        let once = body(&prog, "main");
        let report = crate::checker::check(&prog);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let (errs, _, _, facts) = crate::types::check_infer_facts(&prog, &report.inferred);
        assert!(errs.is_empty(), "{:?}", errs);
        assert!(facts.temps.temp_bases.is_empty(), "the normal form holds no temporary base");
        assert_eq!(run(&mut prog, &facts.temps).expect("no internal error"), Vec::new());
        assert_eq!(body(&prog, "main"), once);
    }

    /// Fix (b) of the synthesis: a key of a function that matches no node is an internal error that names the function and the
    /// line, never a temporary silently left as written.
    #[test]
    fn templower_planted_key_that_matches_no_node_is_an_internal_error() {
        let src = format!("{}pub fn main() {{\n    print(mk(2).k);\n}}\n", PRE);
        let (mut prog, mut temps) = checked(&src);
        assert_eq!(temps.temp_bases.len(), 1, "check 1 finds the one temporary");
        temps.temp_bases.insert(8);
        temps.at.insert(8, ("main".to_string(), 5));
        let err = run(&mut prog, &temps).expect_err("a planted key is an internal error");
        assert!(err.contains("internal error") && err.contains("`main`") && err.contains("line 5"), "{}", err);
        let (mut prog2, mut temps2) = checked(&src);
        temps2.temp_bases.insert(16);
        temps2.at.insert(16, ("nowhere".to_string(), 9));
        let err = normal_form(&mut prog2, &temps2, Mode::On).expect_err("a key of an unknown function is an internal error");
        assert!(err.iter().any(|e| e.contains("internal error") && e.contains("`nowhere`") && e.contains("line 9")), "{:?}", err);
    }

    /// A program with no temporary pays one emptiness test: no second check runs and nothing changes; one with a temporary runs
    /// check 2 and only check 2 when its normal form is accepted.
    #[test]
    fn templower_program_with_no_temporary_runs_no_second_check() {
        let with = format!("{}pub fn main() {{ print(peek(mk(4).buf)); }}\n", PRE);
        let (prog, stats) = lowered(&with);
        assert_eq!(body(&prog, "main"), "{ print({ let tmp#1 = mk(4); peek(tmp#1.buf) }); }");
        assert_eq!((stats.checks, stats.changed.len(), stats.restored.len()), (1, 1, 0));
        let without = format!("{}pub fn main() {{ let r = mk(4); print(peek(r.buf) + r.k); }}\n", PRE);
        let (prog, stats) = lowered(&without);
        assert_eq!(stats, Stats::default());
        assert_eq!(body(&prog, "main"), "{ let r = mk(4); print((peek(r.buf) + r.k)); }");
    }

    /// `CAIMAN_TEMPS=off` (for comparisons) leaves the program as written; the report lines name each changed function.
    #[test]
    fn templower_off_leaves_the_program_as_written_and_report_names_each_function() {
        let src = format!("{}fn f(n: Int): Int {{ peek(mk(n).buf) + mk(n).k }}\npub fn main() {{ print(f(3)); }}\n", PRE);
        let (mut prog, temps) = checked(&src);
        let stats = normal_form(&mut prog, &temps, Mode::Off).expect("no internal error");
        assert_eq!(stats, Stats::default());
        assert_eq!(body(&prog, "f"), "{ (peek(mk(n).buf) + mk(n).k) }");
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ ({ let tmp#1 = mk(n); peek(tmp#1.buf) } + { let tmp#2 = mk(n); tmp#2.k }) }");
        assert_eq!(report_lines(&stats), vec!["temps: fn f: 2 temporaries".to_string()]);
    }

    /// A temporary inside the initializer of another (`mk(other().x).buf`), an index read of a temporary's field, and a `?` over
    /// a name as the base (B-1848: `let t = r?.buf;` adopts the payload, so `let c = t;` reads a live buffer).
    #[test]
    fn templower_nested_temporaries_index_reads_and_a_try_base() {
        let src = format!(
            "{}unique type Q {{ v: Vec[Int], r: R }}\nfn mkq(i: Int): Q {{ Q {{ v: [i, i + 1, i + 2], r: mk(i + 1) }} }}\nfn mkqq(i: Int): Result[ConvertError, R] {{ if i < 0 {{ Err(ConvertError::Short) }} else {{ Ok(mk(i)) }} }}\nfn go(n: Int): Result[ConvertError, Int] {{\n    let r = mkqq(n);\n    let t = r?.buf;\n    let c = t;\n    Ok(peek(c) + peek(mk(mkq(n).r.k).buf) + mkq(n).v[1])\n}}\npub fn main() {{ match go(4) {{ Ok(v) => print(v), Err(_) => print(-1) }} }}\n",
            PRE
        );
        let (prog, _) = lowered(&src);
        let go = body(&prog, "go");
        assert!(go.starts_with("{ let r = mkqq(n); let tmp#1 = r?; let t = tmp#1.buf; let c = t; "), "{}", go);
        assert!(go.contains("{ let tmp#3 = mk({ let tmp#2 = mkq(n); tmp#2.r.k }); peek(tmp#3.buf) }"), "{}", go);
        assert!(go.contains("{ let tmp#4 = mkq(n); tmp#4.v[1] }"), "{}", go);
        // peek(c) is 4, mk(5).buf has 5 bytes, mkq(4).v[1] is 5.
        assert_eq!(prints(&src), vec!["14"]);
    }

    /// The checker checks a trait method call on copies of its receiver and arguments; the facts found in them move to the
    /// original nodes (D1), so a temporary in an argument of `a.m(..)` is rewritten, and a borrow argument binds before the call.
    #[test]
    fn templower_trait_method_call_is_rewritten_through_the_checker_copy() {
        let src = format!(
            "{}trait Sz {{ fn m(borrow self, k: Int): Int; fn n(borrow self, b: borrow Bytes): Int; }}\nimpl Sz for R {{ fn m(borrow self, k: Int): Int {{ self.k + k }} fn n(borrow self, b: borrow Bytes): Int {{ self.k + bytes_len(b) }} }}\npub fn main() {{ let a = mk(1); print(a.m(mk(2).k)); print(a.n(mk(3).buf)); }}\n",
            PRE
        );
        let (prog, _) = lowered(&src);
        assert_eq!(body(&prog, "main"), "{ let a = mk(1); print(a.m({ let tmp#1 = mk(2); tmp#1.k })); print({ let tmp#2 = mk(3); a.n(tmp#2.buf) }); }");
        assert_eq!(prints(&src), vec!["3", "4"]);
    }

    /// A scalar lent to a `borrow` parameter is read when its argument runs, like a copy (a later write to the `var` shows in the
    /// call as written), so it is bound before the temporary; only a `var` argument is a true lend that stays in place (R-VAR-3).
    #[test]
    fn templower_borrow_scalar_argument_is_read_before_the_temporary_and_a_var_argument_stays() {
        let src = format!(
            "{}fn bumpr(x: var Int): R {{ x = x + 10; R {{ buf: bytes_new(2), k: x + 0 }} }}\nfn pk(x: borrow Int, b: borrow Bytes): Int {{ x * 100 + bytes_len(b) }}\nfn pv(x: var Int, b: borrow Bytes): Int {{ x = x + 1; x * 100 + bytes_len(b) }}\npub fn main() {{ var w = 1; print(pk(w, bumpr(w).buf)); var v = 1; print(pv(v, mk(3).buf)); print(v); }}\n",
            PRE
        );
        let (prog, _) = lowered(&src);
        assert_eq!(
            body(&prog, "main"),
            "{ var w = 1; print({ let tmp#2 = w; let tmp#1 = bumpr(w); pk(tmp#2, tmp#1.buf) }); var v = 1; print({ let tmp#3 = mk(3); pv(v, tmp#3.buf) }); print(v); }"
        );
        assert_eq!(prints(&src), vec!["102", "203", "2"]);
    }

    /// T65 fix round 2 (pre-merge review F1): a holder with a `Cell` is a copy read whatever its binding, so the consumer binds it
    /// before a later operand's temporary and reads it before that temporary's initializer sets the cell, as written (a copy of a
    /// holder keeps its own cell, DECISIONS 117.445); the argument of a `borrow` parameter that the callee sets a cell through stays
    /// in the call, as a `var` argument does (lane 515 passes it in and out, so the callee's `set` is the caller's).
    #[test]
    fn templower_cell_holder_is_bound_before_a_later_temporary_and_an_in_out_lend_stays() {
        let src = "struct K { c: Cell[Int], t: Int }\nunique type R { buf: Bytes }\nfn mk(n: Int): R { R { buf: bytes_new(n) } }\nfn rd(a: borrow K, b: borrow Bytes): Int { a.c.get() * 10 + bytes_len(b) }\nfn setb(k: borrow K, b: borrow Bytes): Int { k.c.set(9); bytes_len(b) }\npub fn main() {\n    arena a {\n        let k = K.new_in(a, c: 1, t: 2);\n        print(rd(k, { k.c.set(5); mk(2) }.buf));\n        print(setb(k, mk(3).buf));\n        print(k.c.get());\n    }\n}\n";
        let (prog, stats) = lowered(src);
        assert_eq!(
            body(&prog, "main"),
            "{ arena a { let k = K.new_in(a, ..); print({ let tmp#2 = k; let tmp#1 = { k.c.set(5); mk(2) }; rd(tmp#2, tmp#1.buf) }); print({ let tmp#3 = mk(3); setb(k, tmp#3.buf) }); print(k.c.get()); } }"
        );
        assert_eq!(stats.changed, vec![("main".to_string(), 2, 3)]);
        assert_eq!(prints(src), vec!["12", "3", "9"]);
    }

    /// Lane 587 (B-1928): a prelude of the node type of the name-arm tests (`mkn(i)` is a call result, `m` a name the `if` or `match` moves).
    const PRE_N: &str = "unique type N { buf: Bytes, next: Option[N] }\nfn mkn(i: Int): N { N { buf: bytes_new(5), next: None } }\nfn peek(b: borrow Bytes): Int { bytes_len(b) }\n";

    /// Lane 587 C2 (1): `(if c { mkn(i) } else { m }).buf` has the roots of `m`, which its own `if` moves, so the base is a temporary and
    /// templower writes the named twin `let tmp#1 = if c { mkn(i) } else { m }; let t = tmp#1.buf;` (`let` adoption) and names `f` in the report.
    #[test]
    fn templower_if_name_arm_the_moved_name_makes_the_base_a_temporary() {
        let src = format!("{}fn f(c: Bool, i: Int): Int {{ let m = mkn(i + 1); let t = (if c {{ mkn(i) }} else {{ m }}).buf; peek(t) }}\npub fn main() {{ print(f(true, 1)); print(f(false, 2)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let m = mkn((i + 1)); let tmp#1 = if c { mkn(i) } else { m }; let t = tmp#1.buf; peek(t) }");
        assert_eq!(report_lines(&stats), vec!["temps: fn f: 1 temporaries".to_string()]);
        assert_eq!(prints(&src), vec!["5", "5"]);
    }

    /// Lane 587 C2 (2): the same for a `match` whose second arm yields the moved name (x1928e).
    #[test]
    fn templower_match_name_arm_the_moved_name_makes_the_base_a_temporary() {
        let src = format!("{}fn f(q: Option[Int], i: Int): Int {{ let m = mkn(i + 1); let t = (match q {{ None => mkn(i), _ => m }}).buf; peek(t) }}\npub fn main() {{ print(f(None, 1)); print(f(Some(3), 2)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let m = mkn((i + 1)); let tmp#1 = match q { None => mkn(i), _ => m }; let t = tmp#1.buf; peek(t) }");
        assert_eq!(report_lines(&stats), vec!["temps: fn f: 1 temporaries".to_string()]);
        assert_eq!(prints(&src), vec!["5", "5"]);
    }

    /// Lane 587 C2 (3): a `borrow` parameter arm is not a name the base moves, so the fact is not recorded and the body stays as written
    /// with no report line. Check 1 refuses a `borrow` arm beside an owned call arm (E1401: expected unique N, found borrow unique N), so
    /// the accepted form is the one with a `borrow` parameter on each arm (the base is itself a borrow).
    #[test]
    fn templower_borrow_parameter_arm_is_not_a_temporary() {
        let src = format!("{}fn f(nd: borrow N, ne: borrow N, c: Bool): Int {{ let t = (if c {{ ne }} else {{ nd }}).buf; peek(t) }}\npub fn main() {{ let a = mkn(1); let b = mkn(2); print(f(a, b, true)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let t = if c { ne } else { nd }.buf; peek(t) }");
        assert_eq!(report_lines(&stats), Vec::<String>::new());
        assert_eq!(prints(&src), vec!["5"]);
    }

    /// Lane 587 C2 (4): a block that yields a name declared inside it does not move that name (the block ends there), so its roots are not
    /// names the base moved and the body stays as written (this fails if the roots test is dropped).
    #[test]
    fn templower_block_local_yield_is_not_a_temporary() {
        let src = format!("{}fn f(i: Int): Int {{ let t = {{ let x = mkn(i); x }}.buf; peek(t) }}\npub fn main() {{ print(f(1)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let t = { let x = mkn(i); x }.buf; peek(t) }");
        assert_eq!(report_lines(&stats), Vec::<String>::new());
        assert_eq!(prints(&src), vec!["5"]);
    }

    /// Lane 587 C2 (5): a mixed base, one root it moves (`m`) and one it does not (the block-local `x`), is not a temporary: the body stays
    /// as written (this fails if "some root moved" replaces "every root moved").
    #[test]
    fn templower_mixed_moved_and_block_local_roots_is_not_a_temporary() {
        let src = format!("{}fn f(c: Bool, i: Int): Int {{ let m = mkn(i + 1); let t = (if c {{ m }} else {{ let x = mkn(i); x }}).buf; peek(t) }}\npub fn main() {{ print(f(true, 1)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let m = mkn((i + 1)); let t = if c { m } else { let x = mkn(i); x }.buf; peek(t) }");
        assert_eq!(report_lines(&stats), Vec::<String>::new());
        assert_eq!(prints(&src), vec!["5"]);
    }

    /// Lane 587 C2 (6): B-1603's field-level form `let t = if c { mkn(i).buf } else { r.buf };` lowers as it did before the lane: check 2 refuses its
    /// normal form (E0104, `r.buf` moved out of the outer `r`), so `f` is restored as written and the report says so.
    #[test]
    fn templower_field_level_mixed_arms_keep_their_form() {
        let src = format!("{}fn f(c: Bool, i: Int): Int {{ let r = mkn(99); let t = if c {{ mkn(i).buf }} else {{ r.buf }}; peek(t) }}\npub fn main() {{ print(f(true, 1)); print(f(false, 2)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let r = mkn(99); let t = if c { mkn(i).buf } else { r.buf }; peek(t) }");
        assert_eq!(report_lines(&stats), vec!["temps: fn f: as written (E0104 at line 4)".to_string()]);
        assert_eq!(prints(&src), vec!["5", "5"]);
    }

    /// Lane 587 C2 (7): a direct call `mkn(i).buf` stays a temporary (no root at all).
    #[test]
    fn templower_call_base_stays_a_temporary() {
        let src = format!("{}fn f(i: Int): Int {{ let t = mkn(i).buf; peek(t) }}\npub fn main() {{ print(f(1)); }}\n", PRE_N);
        let (prog, stats) = lowered(&src);
        assert_eq!(body(&prog, "f"), "{ let tmp#1 = mkn(i); let t = tmp#1.buf; peek(t) }");
        assert_eq!(report_lines(&stats), vec!["temps: fn f: 1 temporaries".to_string()]);
        assert_eq!(prints(&src), vec!["5"]);
    }

    /// Lane 587 fix round 1 (ruling 118.57): an inert operand before the temporary that reads a name the temporary's base moves is bound
    /// first, in order, so `m.k` is read before the hidden `let` moves `m`. This holds for a name arm (`f1`) and for a base with no roots
    /// that moves `m` in an arm (`f2`). A read of a name the base does not move stays in the call (`f3`). Before the fix, check 2 refused
    /// `f1` and `f2` (E0102 on `m`) and restored them as written.
    #[test]
    fn templower_consumer_binds_an_earlier_read_of_a_name_the_temporary_moves() {
        let src = "unique type N { buf: Bytes, k: Int }\nfn mkn(i: Int): N { N { buf: bytes_new(5), k: i } }\nfn take(x: N): N { x }\nfn g(a: Int, b: borrow Bytes): Int { a * 10 + bytes_len(b) }\nfn f1(c: Bool, i: Int): Int { let m = mkn(i + 1); g(m.k, (if c { mkn(i) } else { m }).buf) }\nfn f2(c: Bool, i: Int): Int { let m = mkn(i + 1); g(m.k, (if c { take(m) } else { mkn(i) }).buf) }\nfn f3(c: Bool, i: Int): Int { let w = mkn(i + 2); let m = mkn(i + 1); g(w.k, (if c { mkn(i) } else { m }).buf) + w.k }\npub fn main() { print(f1(true, 1)); print(f1(false, 2)); print(f2(true, 1)); print(f2(false, 2)); print(f3(true, 1)); print(f3(false, 2)); }\n";
        let (prog, stats) = lowered(src);
        assert_eq!(body(&prog, "f1"), "{ let m = mkn((i + 1)); { let tmp#2 = m.k; let tmp#1 = if c { mkn(i) } else { m }; g(tmp#2, tmp#1.buf) } }");
        assert_eq!(body(&prog, "f2"), "{ let m = mkn((i + 1)); { let tmp#2 = m.k; let tmp#1 = if c { take(m) } else { mkn(i) }; g(tmp#2, tmp#1.buf) } }");
        assert_eq!(body(&prog, "f3"), "{ let w = mkn((i + 2)); let m = mkn((i + 1)); ({ let tmp#1 = if c { mkn(i) } else { m }; g(w.k, tmp#1.buf) } + w.k) }");
        let want: Vec<String> = ["f1", "f2", "f3"].iter().map(|f| format!("temps: fn {}: 1 temporaries", f)).collect();
        assert_eq!(report_lines(&stats), want);
        assert_eq!(prints(src), vec!["25", "35", "25", "35", "38", "49"]);
    }

    /// Lane 592 D2 (B-1928, ruling 118.59): the program of the three tests below. An inert operand before a bound operand that moves a
    /// name it reads is bound first, in order, so `m.k` is read before `take_k(m)` moves `m`. Before the fix, check 2 refused `f1` and `f3`
    /// (E0102 on `m`) and restored them as written.
    const MOVED_READ: &str = "unique type N { buf: Bytes, k: Int }\nunique type Q { n: N, j: Int }\nfn mkn(i: Int): N { N { buf: bytes_new(5), k: i } }\nfn take_k(x: N): Int { x.k }\nfn g4(a: Int, b: Int, d: borrow Bytes): Int { a * 100 + b * 10 + bytes_len(d) }\nfn gq(a: Int, q: Q, b: Int, d: borrow Bytes): Int { a * 1000 + q.n.k * 100 + q.j + b * 10 + bytes_len(d) }\nfn f1(i: Int): Int { let m = mkn(i + 1); g4(m.k, take_k(m), mkn(i).buf) }\nfn f2(i: Int): Int { let w = mkn(i + 2); let m = mkn(i + 1); g4(w.k, take_k(m), mkn(i).buf) }\nfn f3(i: Int): Int { let w = mkn(i + 2); let m = mkn(i + 1); gq(m.k, Q { n: m, j: w.k }, take_k(w), mkn(i).buf) }\npub fn main() { print(f1(1)); print(f2(1)); print(f3(1)); }\n";

    /// `g4(m.k, take_k(m), mkn(i).buf)`: `m.k`, then `take_k(m)`, then the temporary, before the call.
    #[test]
    fn templower_consumer_binds_an_earlier_read_of_a_name_a_bound_operand_moves() {
        let (prog, stats) = lowered(MOVED_READ);
        assert_eq!(body(&prog, "f1"), "{ let m = mkn((i + 1)); { let tmp#2 = m.k; let tmp#3 = take_k(m); let tmp#1 = mkn(i); g4(tmp#2, tmp#3, tmp#1.buf) } }");
        assert!(report_lines(&stats).contains(&"temps: fn f1: 1 temporaries".to_string()), "{:?}", report_lines(&stats));
        assert_eq!(prints(MOVED_READ), vec!["225", "325", "2238"]);
    }

    /// `g4(w.k, take_k(m), mkn(i).buf)`: nothing hoisted moves `w`, so `w.k` stays in the call.
    #[test]
    fn templower_consumer_keeps_a_read_of_a_name_no_bound_operand_moves() {
        let (prog, stats) = lowered(MOVED_READ);
        assert_eq!(body(&prog, "f2"), "{ let w = mkn((i + 2)); let m = mkn((i + 1)); { let tmp#2 = take_k(m); let tmp#1 = mkn(i); g4(w.k, tmp#2, tmp#1.buf) } }");
        assert!(report_lines(&stats).contains(&"temps: fn f2: 1 temporaries".to_string()), "{:?}", report_lines(&stats));
    }

    /// `gq(m.k, Q { n: m, j: w.k }, take_k(w), mkn(i).buf)`: the literal moves `m` and reads `w`, so the rule binds it for `take_k(w)`, and
    /// `m.k` before it is bound for the literal.
    #[test]
    fn templower_consumer_counts_a_bound_literal_for_the_operands_before_it() {
        let (prog, stats) = lowered(MOVED_READ);
        assert_eq!(
            body(&prog, "f3"),
            "{ let w = mkn((i + 2)); let m = mkn((i + 1)); { let tmp#2 = m.k; let tmp#3 = Q { n: m, j: w.k }; let tmp#4 = take_k(w); let tmp#1 = mkn(i); gq(tmp#2, tmp#3, tmp#4, tmp#1.buf) } }"
        );
        assert!(report_lines(&stats).contains(&"temps: fn f3: 1 temporaries".to_string()), "{:?}", report_lines(&stats));
    }
}
