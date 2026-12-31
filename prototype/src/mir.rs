//! MIR: the middle layer of docs/design/COMPILER_ARCH.md section 1, as a skeleton (lane 017).
//!
//! One control-flow graph of basic blocks per function over numbered locals. Every block ends in one terminator.
//! Moves and drops are explicit (`Operand::Move`, `Stmt::Drop`); calls to user functions and the builtins that can
//! suspend a riverflow are terminators with a resume edge, so a later `suspend_lower` pass can split frames there.
//! Nothing here changes generated code: `cgen.rs` still consumes the AST (DECISIONS.md 84, lane 017).
//!
//! What the text form shows is documented in `mir_dump.rs`; what is lowered and what is not is in
//! `lanes/done/017-HANDOFF.md`.

use crate::parser::{BinOp, IntTy};

pub type LocalId = usize;
pub type BlockId = usize;

#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Unit,
}

/// How a value is read. `Move` is the move position of the source (R-OWN-2): at run time it empties the local when the
/// value is a resource (R-OWN-9, finding 47) and reads like `Copy` otherwise, which is what the AST interpreter does.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Copy(LocalId),
    Move(LocalId),
    Const(Const),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    /// Arithmetic of the resolved width (R-RES-5). `checked` says the operation traps by itself (overflow, division by
    /// zero); lowering clears it on `+ - * / %` and emits a `Check(Overflow)` just before (DECISIONS 106.139), so the
    /// operation is the plain arithmetic and a pass may delete the check it has proved. Comparisons ignore the type.
    Bin { op: BinOp, ty: IntTy, l: Operand, r: Operand, checked: bool },
    /// Integer negation; `checked` as for `Bin`.
    Neg(IntTy, Operand, bool),
    Not(Operand),
    BitNot(IntTy, Operand),
    /// Field read of a struct value.
    Field(Operand, String),
    /// `Cell.get()`: fails when the cell was never set (24.1).
    CellGet(Operand),
    Record { name: String, fields: Vec<(String, Operand)> },
    Variant { ty: String, name: String, args: Vec<Operand> },
    /// `i`-th payload of the enum or Result value in a local (after a `Switch` proved the variant).
    Payload { of: LocalId, idx: usize },
    Decode { target: String, fields: Vec<(String, String)>, arg: Operand },
    NewArena { budget: Option<Operand> },
    /// `new_in` (R-REG-6): charges the record to the arena and yields the record.
    ArenaCharge { plan: crate::layout::Plan, arena: Operand, value: Operand },
    /// `x.close()` on a resource (R-OWN-7): consumes it, yields `Ok(())`.
    Close(Operand),
    /// The close of a `with` block's resource at an exit of the block (R-OWN-12): closes what `local` still holds, if it holds
    /// a resource (a drop flag decided at run time, as for `Drop`), and yields the close result. It yields `Ok(())` when
    /// nothing was open, and when `keep` is an `Err` (a `return` that carries an error keeps it).
    WithClose { local: LocalId, keep: Option<Operand> },
    /// An immutable `static` (R-SND-7).
    Static(String),
    /// A `var` argument (R-VAR-3): moves the Bytes buffer out of the local until the callee returns it.
    TakeVar(LocalId),
    /// A source shape the checker rejects and the lowering does not handle (lane 026): `retry` of a non-name, an in-place
    /// Bytes builtin on a buffer that is not a variable, `Cell.set` on a receiver that is not a field path, an unknown
    /// method. The verifier reports it as an error, and the executor stops on it, so nothing silently runs as `()`.
    Invalid(String),
    /// A builtin that cannot suspend. Which builtins those are is decided at lowering by `mir_lower::suspend_kind`.
    /// `checked` says the builtin tests its own range (`bytes_get`, `slice`); lowering clears it and emits a
    /// `Check(Bounds)` just before.
    Builtin { name: String, args: Vec<Operand>, checked: bool },
    /// `spawn f(args)`: starts a riverflow and yields its handle. Not a suspend point.
    Spawn { name: String, args: Vec<Operand> },
}

impl Rvalue {
    /// The operands the rvalue reads, in order (`Payload` and `TakeVar` name a place, not an operand).
    pub fn operands(&self) -> Vec<&Operand> {
        match self {
            Rvalue::Use(o) | Rvalue::Neg(_, o, _) | Rvalue::Not(o) | Rvalue::BitNot(_, o) | Rvalue::Field(o, _) | Rvalue::CellGet(o) | Rvalue::Close(o) => vec![o],
            Rvalue::Bin { l, r, .. } => vec![l, r],
            Rvalue::Record { fields, .. } => fields.iter().map(|(_, o)| o).collect(),
            Rvalue::Variant { args, .. } | Rvalue::Builtin { args, .. } | Rvalue::Spawn { args, .. } => args.iter().collect(),
            Rvalue::Decode { arg, .. } => vec![arg],
            Rvalue::NewArena { budget } => budget.iter().collect(),
            Rvalue::WithClose { keep, .. } => keep.iter().collect(),
            Rvalue::ArenaCharge { arena, value, .. } => vec![arena, value],
            Rvalue::Payload { .. } | Rvalue::Static(_) | Rvalue::TakeVar(_) | Rvalue::Invalid(_) => vec![],
        }
    }
}

/// What an instruction does to the value in a local (lane 165). The view check of `mir_verify` reports one of these on
/// the root of a view that is still live (R-VAR-4); `mir_opt` calls a buffer unstable when it is moved, taken as `var`
/// or reshaped (lane 139). One list for both, so the two cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootEvent<'a> {
    /// A new value is written to the local, or to a field path of it (`SetPath`).
    Assigned,
    /// Read as a `Move` operand: the value goes somewhere else.
    Moved,
    /// Taken as a `var` argument (R-VAR-3): the callee may change it.
    Var,
    /// Changed in place by the named builtin (`Mutate`).
    Changed(&'a str),
    /// End of the local's scope.
    Dropped,
}

fn moves<'a>(ops: impl IntoIterator<Item = &'a Operand>, g: &mut dyn FnMut(LocalId, &'a [String], RootEvent<'a>)) {
    for o in ops {
        if let Operand::Move(l) = o {
            g(*l, &[], RootEvent::Moved);
        }
    }
}

impl StmtKind {
    /// The root events of the statement in order: the moves of its operands, then what it does to its place. The path is
    /// the field path of a `SetPath`, empty otherwise.
    pub fn root_events<'a>(&'a self, g: &mut dyn FnMut(LocalId, &'a [String], RootEvent<'a>)) {
        match self {
            StmtKind::Assign(d, r) => {
                moves(r.operands(), g);
                if let Rvalue::TakeVar(l) = r {
                    g(*l, &[], RootEvent::Var);
                }
                if let Rvalue::WithClose { local, .. } = r {
                    g(*local, &[], RootEvent::Dropped);
                }
                g(*d, &[], RootEvent::Assigned);
            }
            StmtKind::SetPath { local, path, value } => {
                moves([value], g);
                g(*local, path, RootEvent::Assigned);
            }
            StmtKind::Mutate { dest, local, path, name, args, .. } => {
                moves(args, g);
                g(*local, path, RootEvent::Changed(name));
                g(*dest, &[], RootEvent::Assigned);
            }
            StmtKind::Check(c) => moves(c.operands(), g),
            StmtKind::Drop(l) => g(*l, &[], RootEvent::Dropped),
            StmtKind::ArenaEnd(_) => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Assign(LocalId, Rvalue),
    /// `x.a.b = v;` and `Cell.set(v)` (R-OWN-1, R-REG-5).
    SetPath { local: LocalId, path: Vec<String>, value: Operand },
    /// A Bytes/Vec/host builtin that changes its buffer in place (R-BYT-1, B-992); the result lands in `dest`.
    /// `path` is non-empty for a `Vec` field inside a record (`s.slots`). `checked` as for `Rvalue::Builtin` (`bytes_set`).
    Mutate { dest: LocalId, local: LocalId, path: Vec<String>, name: String, args: Vec<Operand>, checked: bool },
    /// A run-time check that is its own instruction (B-434, DECISIONS 106.139): it fails with the message and exit
    /// status of the check it was split from, or does nothing. Spec: docs/spec/CHECK_PRIMITIVES.md.
    Check(Check),
    /// End of a local's scope. Dropping a local that was moved out is a no-op (a drop flag decided at run time); the verifier
    /// requires an owned local to be moved or dropped on every path to a return, and refuses a drop of an owned local that some
    /// path never assigned (lane 519, D1).
    Drop(LocalId),
    /// End of an arena block on an exit path (`return`, `?`, `break`, `continue`, normal end): closes the arena that the
    /// local holds, so a later use of a buffer made in it fails (ARENA_SOUNDNESS_DESIGN.md section 4). It reads the local
    /// and changes no other state; it costs no operation.
    ArenaEnd(LocalId),
}

/// What a bounds check guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundsOp {
    /// `bytes_get(buf, i)`: `0 <= i < len`.
    Get,
    /// `bytes_set(buf, i, v)`: `0 <= i <= len` and `i < cap` (a write at `len` extends the buffer).
    Set,
    /// `slice(buf, off, n)`: `0 <= off <= len` and `0 <= n <= len - off`.
    Slice,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// `l op r` (or `-l` when `r` is `None`) must stay in the range of `ty`: `+ - * / %` and negation. On a non-integer
    /// value (a Float or Str operand, whose type the facts could not tell) it does nothing. Message: `integer overflow`,
    /// or `division by zero or overflow` for `/` and `%`.
    Overflow { op: BinOp, ty: IntTy, l: Operand, r: Option<Operand> },
    /// The index check of a Bytes access (R-BYT-1, R-BYT-4, R-SLC-1); `n` is the length of a `Slice`. Message:
    /// `bytes index out of range`.
    Bounds { op: BoundsOp, buf: Operand, idx: Operand, n: Option<Operand> },
}

impl Check {
    pub fn operands(&self) -> Vec<&Operand> {
        match self {
            Check::Overflow { l, r, .. } => std::iter::once(l).chain(r.iter()).collect(),
            Check::Bounds { buf, idx, n, .. } => [buf, idx].into_iter().chain(n.iter()).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: u32,
    /// The AST interpreter operations this instruction stands for (operand reads included). Only the `on_unwind`
    /// deadline reads it (R-OWN-9, DECISIONS.md 17.5): a deadline counts those operations, and the MIR executor must
    /// spend it at the same rate. The C backend keeps the same count (`rt_tick`).
    pub ticks: u16,
}

/// The builtins and methods that can park the riverflow (`Terminator::Suspend`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendKind {
    Send,
    Recv,
    Yield,
    Race,
    Join,
    /// `tcp_accept`, `tcp_connect`, `tcp_read`, `tcp_write`, `tcp_sendfile` (R-IO-3).
    Io,
    Select,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MirSelectArmKind {
    Recv { chan: Operand, bind_ty: Option<crate::mir_hir::Ty> },
    Send { chan: Operand, val: Operand },
    CtxDone { ctx: Operand },
    After { ms: Operand },
    Default,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirSelectArm {
    pub kind: MirSelectArmKind,
    pub bind: Option<LocalId>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirSelectSpec {
    pub arms: Vec<MirSelectArm>,
    pub has_default: bool,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    Goto(BlockId),
    Branch { cond: Operand, then: BlockId, els: BlockId },
    /// First matching arm wins; `None` matches anything. No arm matching is `MatchFail` in the source, which the
    /// exhaustiveness check makes unreachable, so lowering ends the list with a catch-all to an `Unreachable` block.
    Switch { scrut: LocalId, arms: Vec<(Option<String>, BlockId)> },
    Return(Operand),
    /// A call of a user function. The callee's frame is pushed here; `target` runs when it returns.
    /// `tail`: the AST engine lowers this call to a tail call (R-TCE-1); the MIR executor does not count its frame in the
    /// depth rule, DECISIONS 116.289.
    Call { dest: LocalId, callee: String, args: Vec<Operand>, target: BlockId, tail: bool },
    /// A suspend point: the riverflow may park here and resumes at `target` with the result in `dest`.
    Suspend { kind: SuspendKind, dest: LocalId, callee: String, args: Vec<Operand>, target: BlockId },
    Unreachable,
}

impl Terminator {
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Terminator::Goto(b) => vec![*b],
            Terminator::Branch { then, els, .. } => vec![*then, *els],
            Terminator::Switch { arms, .. } => arms.iter().map(|(_, b)| *b).collect(),
            Terminator::Call { target, .. } | Terminator::Suspend { target, .. } => vec![*target],
            Terminator::Return(_) | Terminator::Unreachable => vec![],
        }
    }

    /// The operands the terminator reads (a `Switch` names its scrutinee place instead).
    pub fn operands(&self) -> Vec<&Operand> {
        match self {
            Terminator::Branch { cond, .. } => vec![cond],
            Terminator::Return(o) => vec![o],
            Terminator::Call { args, .. } | Terminator::Suspend { args, .. } => args.iter().collect(),
            Terminator::Goto(_) | Terminator::Switch { .. } | Terminator::Unreachable => vec![],
        }
    }

    /// As `StmtKind::root_events`: the moves of the operands, then the destination of a call or suspend point,
    /// and any in-place mutated buffer of a suspending I/O call (`tcp_read`, `stdin_read`).
    pub fn root_events<'a>(&'a self, g: &mut dyn FnMut(LocalId, &'a [String], RootEvent<'a>)) {
        moves(self.operands(), g);
        if let Terminator::Suspend { kind: SuspendKind::Io, callee, args, .. } = self {
            if let Some(bi) = crate::interp::mutator_buffer(callee) {
                if let Some(Operand::Copy(l) | Operand::Move(l)) = args.get(bi) {
                    g(*l, &[], RootEvent::Changed(callee));
                }
            }
        }
        if let Terminator::Call { dest, .. } | Terminator::Suspend { dest, .. } = self {
            g(*dest, &[], RootEvent::Assigned);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub term: Terminator,
    pub line: u32,
    /// Ticks of the terminator (see `Stmt::ticks`).
    pub ticks: u16,
}

/// Ownership class of a local, from the HIR facts (`mir_hir.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Integers, Bool, Unit, handles, channels, arenas.
    Plain,
    /// Counted values (R-OWN-10): `Str`, structs, enums. Reads never invalidate the source.
    Counted,
    /// `unique` values and Bytes: a move invalidates the source.
    Unique,
    /// Resources (R-OWN-7): unique, and must be closed or moved.
    Resource,
    /// A `borrow` parameter: never moved, never dropped.
    Borrow,
    /// The facts pass could not type the value; treated as Counted and not checked, except an `Unknown` local that an owned value
    /// reaches through a `move`, which the verifier follows for moves only (lane 519, D2).
    Unknown,
}

impl Class {
    /// Whether a use after a move, or a missing drop, is checked for this class.
    pub fn owned(self) -> bool {
        matches!(self, Class::Unique | Class::Resource)
    }
}

#[derive(Debug, Clone)]
pub struct Local {
    /// The source name; empty for the temporaries lowering makes.
    pub name: String,
    /// The type from the facts pass, `None` when it could not tell.
    pub ty: Option<crate::mir_hir::Ty>,
    pub class: Class,
    pub user: bool,
}

#[derive(Debug, Clone)]
pub struct MirFn {
    pub name: String,
    /// The first `nparams` locals are the parameters.
    pub nparams: usize,
    pub borrowed: Vec<bool>,
    pub locals: Vec<Local>,
    pub blocks: Vec<Block>,
    pub facts: crate::mir_hir::FnFacts,
    pub selects: Vec<MirSelectSpec>,
}

#[derive(Debug, Clone)]
pub struct MirProgram {
    pub fns: Vec<MirFn>,
}

impl MirProgram {
    /// Number of blocks, statements and terminators (a terminator per block): the size the report quotes.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut b = 0;
        let mut s = 0;
        for f in &self.fns {
            b += f.blocks.len();
            s += f.blocks.iter().map(|x| x.stmts.len()).sum::<usize>();
        }
        (self.fns.len(), b, s)
    }
}
