//! Stackless interpreter and deterministic cooperative scheduler.
//!
//! Each function is compiled once into a flat list of ops (`Code`). A riverflow is a `Task`
//! whose entire state is heap data: a stack of frames, each with a program counter, a local
//! environment and an operand stack. No OS thread and no native stack is kept per riverflow.
//! A suspend point (send to a full channel, receive from an empty one, `yield()`, `join`, `race`)
//! saves the task's frames and returns to the scheduler loop, which runs the next riverflow.
//!
//! Cancellation (R-CAN-1, R-CAN-2): `cancel(h)` sets a flag on the riverflow. It takes effect at
//! the riverflow's next cancellation point: function entry, or resumption after a suspend. The
//! riverflow then runs the `on_unwind` of each resource it holds, one after another, shielded from
//! further cancellation (R-OWN-9), and finishes without a result.
//!
//! Scheduling is deterministic: the next riverflow is the front of a FIFO ready queue (riverflows in the order they
//! became runnable), and the scheduler switches only at suspend points. The trace is one line per event.
//!
//! Seeded simulation (N4, DECISIONS.md D-B, D-E, D-F): with a `SimConfig`, a splitmix64 generator
//! seeded by the user drives the scheduling choice among runnable riverflows, the delay of each
//! message (visible to the receiver after k logical ticks), the loss of messages, the clock skew of
//! each riverflow's `now()`, and the simulated disk (unsynced writes lost or torn at a seed-chosen
//! crash point). Without a `SimConfig` none of this runs and the trace is unchanged.

use crate::parser::{BinOp, Block, Expr, ExprKind, FnDef, IntTy, Lit, Pat, Program, Stmt};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

#[path = "mir_exec.rs"]
mod mir_exec;

/// A Bytes buffer (R-BYT-1, R-BYT-10). `data` holds the filled bytes, so its length is len. `cap` is the capacity: the
/// Vec's own capacity is never consulted. `arena` marks a buffer made in an arena, which never grows. Equality is by the
/// filled bytes only, so two values with the same contents are equal whatever their capacities.
#[derive(Debug, Clone)]
pub struct Buf {
    pub data: std::rc::Rc<Vec<u8>>,
    pub cap: usize,
    pub arena: bool,
    /// The arena this buffer was made in (its index in the run's arena table, never reused), `u32::MAX` for a heap
    /// buffer. A u32 fits the padding after `arena`, so `Buf` and `Value` keep their size. The guard reads it: a builtin
    /// that gets a buffer whose arena has closed fails with `ARENA_CLOSED_MSG` (ARENA_SOUNDNESS_DESIGN.md section 4).
    pub aid: u32,
}

/// The one message of a use after the block of an arena ended. It is the same text as the C runtime (lane 110).
pub const ARENA_CLOSED_MSG: &str = "arena used after its block ended";

/// The start of a stop message that already names its function (`Sched::fail` adds no prefix to it).
const RUNTIME_ERROR_IN: &str = "runtime error in ";

/// The stop message of the deadline (`--timeout-ms`): it names `func`, the function the riverflow `id` was running, in
/// the same shapes `Sched::fail` uses (B-800). The text inside the parentheses is the caller's.
pub(crate) fn timeout_msg(id: usize, func: &str, why: &str) -> String {
    if id == 0 {
        format!("{}`{}`: timed out ({})", RUNTIME_ERROR_IN, func, why)
    } else {
        format!("{}riverflow {} (`{}`): timed out ({})", RUNTIME_ERROR_IN, id, func, why)
    }
}

const CALL_UNKNOWN: u8 = 0;
const CALL_USER: u8 = 1;
const CALL_BUILTIN: u8 = 2;
const CALL_BUILTIN_DEEP: u8 = 3;
const CALL_BUILTIN_NOGUARD: u8 = 4;
/// The builtins whose arguments get the deep arena guard (B-704, B-1150): they read every part of a value they print or
/// record, so a Bytes of a closed arena inside a record, variant, Result or Vec must stop them as it stops `==`. Every other
/// builtin keeps the shallow check for cost (the argument itself). `disk_write` is deep because it clones its argument into
/// the pending writes and formats the whole value (here into the trace, in C into a buffer), so it touches a Bytes held
/// inside it (the formatter reads its handle and length). Of the other builtins that take a whole value:
/// - `__bench` skips the arena guard (B-1621): the interpreter returns unit without reading its arguments, and C only
///   stores each value into a local whose address the barrier takes (`RT_BENCH_KEEP`), so neither bare nor nested values escape.
/// - `net_call` takes only a Str (the checker unifies its argument with Str), which holds no buffer.
/// - `decode` is not a builtin call: `decode[T](x)` is `ExprKind::Decode`, run by `Op::Decode` and `Rvalue::Decode` on raw
///   text, and never reaches the guard in `Sched::builtin`.
/// If one of these gains a body that reads the parts of its argument, it joins this list in the change that adds the body.
const DEEP_GUARD_BUILTINS: [&str; 5] = ["print", "log", "__unit", "eprint", "disk_write"];

/// Prefix of a trace entry that is an `eprint` line (lane 076): it is not a step, goes to stderr, and is not hashed.
pub const EPRINT_MARK: &str = "\u{1}eprint\u{1}";

impl PartialEq for Buf {
    fn eq(&self, other: &Buf) -> bool {
        self.data == other.data
    }
}

/// A heap Bytes value of exactly `data` (len = cap).
fn heap_bytes(data: Vec<u8>) -> Value {
    let cap = data.len();
    Value::Bytes(Buf { data: std::rc::Rc::new(data), cap, arena: false, aid: u32::MAX })
}

pub(super) const FLAG_SERIAL: u8 = 1 << 0;
pub(super) const FLAG_HANDLE: u8 = 1 << 1;
pub(super) const FLAG_BYTES: u8 = 1 << 2;

/// Payload of `Value::Variant` and `Value::Vec`, carrying O(1)-checked summary flags (`FLAG_SERIAL`, `FLAG_HANDLE`,
/// `FLAG_BYTES`) so reads, moves, handle checks, and `check_live_deep` stay O(1) for recursive values (`B-699`).
#[derive(Debug, Clone)]
pub struct TaggedVals {
    pub flags: u8,
    pub vals: Vec<Value>,
}

impl PartialEq for TaggedVals {
    fn eq(&self, other: &Self) -> bool {
        self.vals == other.vals
    }
}

impl std::ops::Deref for TaggedVals {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        &self.vals
    }
}

impl TaggedVals {
    pub fn empty() -> Self {
        Self { flags: 0, vals: Vec::new() }
    }

    pub fn new(vals: Vec<Value>) -> Self {
        let mut flags = 0;
        for v in &vals {
            flags |= val_flags(v);
        }
        Self { flags, vals }
    }

    pub fn push(&mut self, v: Value) {
        self.flags |= val_flags(&v);
        self.vals.push(v);
    }

    pub fn set(&mut self, idx: usize, v: Value) {
        let new_f = val_flags(&v);
        let old_f = val_flags(&self.vals[idx]);
        self.vals[idx] = v;
        if old_f == 0 {
            self.flags |= new_f;
        } else {
            self.recompute_flags();
        }
    }

    pub fn recompute_flags(&mut self) {
        let mut flags = 0;
        for v in &self.vals {
            flags |= val_flags(v);
        }
        self.flags = flags;
    }
}

impl Value {
    pub fn variant(ty: impl Into<String>, name: impl Into<String>, vals: Vec<Value>) -> Self {
        Self::Variant(ty.into(), name.into(), std::rc::Rc::new(TaggedVals::new(vals)))
    }

    pub fn vec(vals: Vec<Value>) -> Self {
        Self::Vec(std::rc::Rc::new(TaggedVals::new(vals)))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Every integer, whatever its type: `Int` and the fixed widths (DECISIONS.md 22.2). The width is not
    /// stored; the operations that can leave it carry the `IntTy` the checker resolved.
    Int(i128),
    /// A `Float`: 64-bit IEEE 754. Printed by `float_text`.
    Float(f64),
    Bool(bool),
    Str(String),
    Unit,
    Ok(Box<Value>),
    Err(Box<Value>),
    Chan(usize),
    /// The join handle of a riverflow: its task id (R-SCP-1). Dropping the last handle marks the riverflow
    /// detached so any unjoined resource result is unwound (DECISIONS 118.72, B-2220).
    Handle(HandleRef),
    /// A struct value: its name and its fields, by name, in declaration order (DECISIONS.md 22.1). A resource value also
    /// carries a hidden `#serial` field, which identifies it when it is unwound (R-OWN-9).
    Record(String, Vec<(String, Value)>),
    /// An enum value: enum name, variant name, payload. The payload is shared (lane 427, B-699): a read of a recursive
    /// value (a list cell, a tree node) costs one reference-count step, not a copy of everything below it. It is never
    /// changed in place; a site that needs a changed copy builds a new vector.
    Variant(String, String, std::rc::Rc<TaggedVals>),
    /// A `Cell` field that was never set (R-REG-5, DECISIONS.md 24.1). It is distinct from `Unit`, so a
    /// cell set to `()` is not mistaken for an empty one. `get` on it is a run-time error.
    Unset,
    /// A Bytes buffer (R-BYT-1, R-BYT-10). Shared until changed: a mutating builtin copies the data only when it is shared.
    Bytes(Buf),
    /// An arena (R-REG-1): its index in the scheduler's arena table, which holds its budget and its bytes used.
    Arena(usize),
    /// A Vec (Vec stage A): its elements, shared until changed (a mutator copies them only when they are shared).
    Vec(std::rc::Rc<TaggedVals>),
    /// A Bytes buffer moved out of the caller's binding for a `var` parameter (R-VAR-3): the caller's env index, and
    /// the buffer. Only ever an operand of a call; the callee's frame gives it back on return.
    VarArg(usize, Box<Value>),
    /// A local the MIR executor has dropped (lane 194, M1): a second `Drop` that finds it is an `internal:` error. Only
    /// `mir_exec` makes one; any write to the local replaces it.
    Dropped,
}

/// The state of one arena at run time: its byte cap (`None` when unbudgeted) and the bytes charged so far.
#[derive(Debug)]
struct ArenaState {
    budget: Option<u64>,
    used: u64,
    /// Set when the arena's block ends, on every exit path (see `close_to`). A closed arena's buffers and handle are dead.
    closed: bool,
}

/// The hidden field that names a resource value (see `Value::Record`).
const SERIAL: &str = "#serial";

/// How a `Float` prints (docs/design/DATA_MODEL.md, Floats): the shortest digits that read back as the same number, always with a
/// `.0` or an exponent so it cannot be mistaken for an `Int`. Positional for decimal exponents -5 to 15 (`0.00001`,
/// `1234567890123456.0`), scientific outside (`1e16`, `1.5e-7`); `NaN`, `inf`, `-inf`; `-0.0` keeps its sign.
/// The C runtime's `rt_b_float` writes the same text. At an exact tie of the shortest digits the last digit rounds half
/// to even (lane 161, R-FLT-4; B-677): the digits are the first precision whose correctly rounded text reads back, which
/// is the loop `rt_b_float` runs with `snprintf("%.*e")`.
pub fn float_text(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    let ax = x.abs();
    let sci = (0..17)
        .map(|p| format!("{:.*e}", p, ax))
        .find(|t| t.parse::<f64>().map_or(false, |v| v == ax))
        .unwrap_or_else(|| format!("{:e}", ax));
    let (mant, exp) = sci.split_once('e').expect("LowerExp has an exponent");
    let e: i32 = exp.parse().expect("exponent digits");
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let body = if (-5..16).contains(&e) {
        if e >= 0 {
            let int_len = e as usize + 1;
            if digits.len() <= int_len {
                format!("{}{}.0", digits, "0".repeat(int_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            format!("0.{}{}", "0".repeat((-e - 1) as usize), digits)
        }
    } else if digits.len() == 1 {
        format!("{}e{}", digits, e)
    } else {
        format!("{}.{}e{}", &digits[..1], &digits[1..], e)
    };
    if x < 0.0 {
        format!("-{}", body)
    } else {
        body
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(n) => write!(f, "{}", n),
            Value::Float(x) => write!(f, "{}", float_text(*x)),
            Value::Bool(b) => write!(f, "{}", b),
            Value::Str(s) => write!(f, "{}", s),
            Value::Unit | Value::Unset | Value::Dropped => write!(f, "()"),
            Value::Bytes(b) => write!(f, "Bytes({})", b.data.len()),
            Value::Vec(items) => write!(f, "Vec({})", items.len()),
            Value::Ok(v) => write!(f, "Ok({})", v),
            Value::Err(v) => write!(f, "Err({})", v),
            Value::Chan(c) => write!(f, "<channel {}>", c),
            Value::Arena(a) => write!(f, "<arena {}>", a),
            Value::VarArg(_, v) => write!(f, "{}", v),
            Value::Handle(h) => write!(f, "<riverflow {}>", h.id),
            Value::Record(n, fs) => {
                let parts: Vec<String> = fs
                    .iter()
                    .filter(|(k, _)| k != SERIAL)
                    .map(|(k, v)| format!("{}: {}", k, v))
                    .collect();
                write!(f, "{} {{ {} }}", n, parts.join(", "))
            }
            Value::Variant(t, v, payload) if t == "Option" => {
                if payload.is_empty() {
                    write!(f, "{}", v)
                } else {
                    write!(f, "{}({})", v, payload[0])
                }
            }
            Value::Variant(t, v, payload) => {
                if payload.is_empty() {
                    write!(f, "{}::{}", t, v)
                } else {
                    let parts: Vec<String> = payload.iter().map(|p| p.to_string()).collect();
                    write!(f, "{}::{}({})", t, v, parts.join(", "))
                }
            }
        }
    }
}

/// One instruction of the compiled code. Operands are popped from the frame's operand stack.
#[derive(Debug)]
enum Op {
    Push(Value),
    /// `arena a` (R-REG-1, R-REG-6): pops the byte cap if `budgeted`, and pushes a new arena.
    NewArena { budgeted: bool },
    /// The end of an arena block on normal fall-through: closes the innermost arena the frame has open and clears the
    /// arena binding slot (`PopEnv` + close in one op, so the op count is that of the unguarded code).
    /// ARENA_SOUNDNESS_DESIGN.md section 4.
    EndArena(usize),
    /// Pops an arena and charges the struct allocation on top of the stack (`new_in`, R-REG-6). The plan gives
    /// the size from the record's direct Str and Bytes fields.
    ArenaCharge { plan: crate::layout::Plan },
    /// Load a local from the frame's slot-indexed environment.
    Load(usize),
    /// Load an immutable static by index into `Sched.statics`.
    LoadStatic(usize),
    /// Fail with the given message (used when an unchecked AST names an unbound identifier).
    Fail(String),
    /// Pop a value and bind it at the given frame slot (a `let`).
    Bind(usize),
    /// Pop a struct value and bind each listed `(field_name, slot)` (R-OWN-11).
    Destructure(Vec<(String, usize)>),
    Pop,
    /// Clear the `count` binding slots starting at `base` to `Value::Unit` (the end of a block).
    PopEnv(usize, usize),
    /// Negation of an integer of the given type (an overflow is a panic).
    Neg(IntTy),
    /// `!b` on a Bool (R-OPS-2).
    Not,
    /// `~a` on an integer of the given type: the complement within its width (R-OPS-3).
    BitNot(IntTy),
    /// `&&` (`or` false) or `||` (`or` true), first half: pop the left Bool. When it decides the result, push it
    /// and jump to `target` past the right operand; otherwise fall through and evaluate the right one (R-OPS-2).
    ShortCircuit { or: bool, target: usize },
    /// `continue;`: drop what the innermost loop has pushed, then jump to the loop's test (the operand is the target).
    Continue(usize),
    /// A binary operation on integers of the given type (an overflow is a panic). Comparisons ignore the type.
    Bin(BinOp, IntTy),
    /// `e?`, first half: pop a Result. On `Ok(x)` push `x` and jump to the target (past `EarlyErr`).
    /// On `Err(e)` push `e` and fall through to the error path (R-RES-2, R-RES-3).
    Unwrap(usize),
    /// `e?`, second half: pop the error value and exit with `Err(value)` from the innermost `try`
    /// block, or from the current function (R-RES-2).
    EarlyErr,
    /// Like `Load`, but a local in a move position: a resource value leaves its slot, which is then emptied
    /// (R-OWN-9: moved resources are not unwound by their old owner). `is_borrow` is true for a borrowed parameter.
    Move { slot: usize, is_borrow: bool },
    /// A `var` argument (R-VAR-3): moves the Bytes value out of `slot`, leaving `()` in its place until the callee
    /// returns it, and inserts `VarArg` this many values below the stack top.
    TakeVar(usize, usize),
    /// Pop a value and bind it to both slots (`let (tx, rx) = channel(...)`, R-CHN-3).
    BindPair(usize, usize),
    /// Pop the raw text and push `Ok(T)` built from its `name=value;` pairs, or `Err(DecodeError)` (R-DER-7).
    Decode { target: String, fields: Vec<(String, String)> },
    /// Pop a Bool; continue when true, jump to the target when false.
    JumpIfNot(usize),
    Jump(usize),
    /// Call a builtin or a user function with `argc` operands.
    Call { name: String, argc: usize },
    /// R-TCE-1: a self call in tail position. The arguments replace the parameters of the current frame, which
    /// restarts at its first operation: no frame is pushed.
    /// `extra`: the operations the plain call would run after its callee returns (see `tail_extra`). `ops` counts them
    /// at the call, and the on_unwind deadline pays them when the replaced frame returns (`Frame::owed`), so both equal
    /// what the plain call costs on main. `key`: the call node (tailcall::key), the name cgen reads `extra` by.
    /// Lane 065, probe (e): a call of `callee`, a function of the caller's call-cycle group (or the caller itself), in
    /// tail position. The frame is replaced by the callee's, as cgen's musttail reuses the caller's frame.
    TailCall { argc: usize, extra: usize, callee: String, key: usize },
    Spawn { name: String, argc: usize },
    /// `h.join()`: wait for a riverflow and push its result (R-SCP-1).
    Join,
    /// Return the top operand from the current function.
    Return,
    /// Build a struct value from `fields.len()` operands, in the order the literal wrote them; the
    /// value takes the declaration order.
    MkRecord { name: String, fields: Vec<String> },
    /// Build an enum value from `argc` operands.
    MkVariant { ty: String, name: String, argc: usize },
    /// Pop a struct value and push one of its fields.
    Field(String),
    /// Pop a `Cell` value and push it back, or fail with `Cell read before it is set` if it was never set (24.1).
    CellGet,
    /// Pop a value and store it in the field at `path` of the struct in `slot` (R-OWN-1: only unique).
    SetPath { slot: usize, var: String, path: Vec<String> },
    /// Pop an index and a Vec, and push the element (Vec stage A). The name is the container, for the E1410 text.
    Index(String),
    /// Pop an index and a value, and store the value at `path` of the element in the Vec at `slot` (Vec stage A).
    SetIndex { slot: usize, var: String, vec_path: Vec<String>, path: Vec<String> },
    /// Pop `n` values and push a Vec of them, in order (Vec stage A).
    VecLit(usize),
    /// A Bytes/Vec/host builtin that changes its buffer in place (R-BYT-1, B-992): `slot` holds the root (with `path`
    /// into a record field for `vec_*`), and the `argc` operands are the arguments after it. Pushes Unit.
    Mutate { slot: usize, name: String, path: Vec<String>, argc: usize },
    /// Consume a resource (R-OWN-7): pop it and push `Ok(())`.
    Close,
    /// `with x = e` (R-OWN-12): pop the resource, store it at `slot`, and record `slot` as the frame's innermost open `with`.
    BindWith(usize),
    /// The close of the innermost open `with` at an exit of its block (R-OWN-12): the resource is closed if its binding
    /// still holds it. A close that gives `Ok`, or whose error does not count (`Ret` returning an `Err` already: the first
    /// error is kept), forgets the `with` (`End` also drops its binding) and jumps to `after`; otherwise the error is pushed
    /// for the next ops, which convert it as `?` does and leave by `WithErr`.
    WithClose { mode: WithMode, after: usize },
    /// The close error on the stack leaves as a `?` written at the innermost open `with` (R-OWN-12): to the `try` block
    /// around that `with`, else out of the function.
    WithErr,
    /// Start a `try` block; `env` is the compile-time local depth and `end` is the operation after `TryEnd` (R-RES-2).
    TryBegin { env: usize, end: usize },
    /// End a `try` block normally.
    TryEnd,
    /// `x = e;` for a var (R-VAR-2): pop a value and store it in `slot`.
    SetVar(usize),
    /// Start a `while` loop: record the operand, `env` slot depth, `try` and arena depths, which `Break` returns to (R-LOP-2).
    LoopEnter(usize),
    /// `break;`: drop what the innermost loop has pushed, then jump to its `LoopExit` (the operand is the target).
    Break(usize),
    /// End a `while` loop: its normal exit, and the target of `Break`.
    LoopExit,
    /// One match arm (R-MAT-1): if the binding at `scrut` fits `pat`, bind its payload (and empty `emptied` if a
    /// resource was moved out) and continue into the arm; otherwise jump to `next`, the next arm's test.
    Arm { scrut: usize, emptied: Vec<usize>, pat: ArmPat, next: usize },
    /// No arm matched; the exhaustiveness check (R-MAT-2) makes this unreachable.
    MatchFail,
    /// Multi-arm `select`: pop header operands for `arms`, resolve or park, push bound payload if any, jump to target.
    Select { arms: Vec<OpSelectArm>, targets: Vec<usize> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpSelectArm {
    Recv,
    Send,
    CtxDone,
    After,
    Default,
}

/// Which exit of a `with` block a `WithClose` serves (R-OWN-12): the block's end, a `break` or `continue`, or a `return`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WithMode {
    End,
    Exit,
    Ret,
}

/// The pattern of a match arm, as the interpreter tests it.
#[derive(Debug)]
enum ArmPat {
    /// `_`.
    Any,
    /// A slot bound to the whole value.
    Whole(usize),
    /// `Enum::V(a, _)` or `Ok(x)`: the variant name, and the payload slots (`None` for `_`).
    Variant { name: String, binds: Vec<Option<usize>> },
}

struct Code {
    name: String,
    nparams: usize,
    nslots: usize,
    ops: Vec<Op>,
}

/// Compile every function. `channel` and `race` take their policy or branch names as strings, and
/// `retry(f)` is a plain call of `f` (R-SND-5: the operation is run; there is no failure to retry).
fn compile(prog: &Program) -> Vec<Code> {
    let static_names = prog
        .statics
        .iter()
        .filter(|s| !s.mutable)
        .enumerate()
        .map(|(i, s)| (s.name.clone(), i))
        .collect();
    let cx = Cx {
        group: crate::tailcall::group(prog),
        matches: std::cell::Cell::new(0),
        loops: std::cell::RefCell::new(Vec::new()),
        borrow_params: prog
            .fns
            .iter()
            .map(|f| (f.name.clone(), f.params.iter().map(|p| p.ty.name == "borrow").collect()))
            .collect(),
        decls: prog
            .structs
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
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
        user_fns: prog.fns.iter().map(|f| f.name.clone()).collect(),
        var_params: prog.fns.iter().map(|f| (f.name.clone(), f.params.iter().map(|p| p.ty.name == "var").collect())).collect(),
        static_names,
        locals: std::cell::RefCell::new(Vec::new()),
        max_slots: std::cell::Cell::new(0),
        cur_borrowed: std::cell::RefCell::new(Vec::new()),
        tail: std::cell::RefCell::new(std::collections::HashSet::new()),
        withs: std::cell::RefCell::new(Vec::new()),
        tail_move: std::cell::Cell::new(false),
    };
    prog.fns.iter().map(|f| compile_fn(f, &cx)).collect()
}

/// What compiling needs from the program: the borrow mode of each parameter of each function (a
/// borrow argument is not a move, R-OWN-2) and the declared fields of each struct (for `decode`).
struct Cx {
    /// The call-cycle groups (tailcall.rs): which tail calls between members replace the frame.
    group: crate::tailcall::Group,
    /// Numbers the hidden binding of each `match` scrutinee.
    matches: std::cell::Cell<usize>,
    /// Each enclosing `while`, innermost last: the op index of its test (the target of `continue`) and the
    /// `Break` ops, patched to the loop's exit.
    loops: std::cell::RefCell<Vec<(usize, Vec<usize>)>>,
    borrow_params: HashMap<String, Vec<bool>>,
    decls: HashMap<String, Vec<(String, String)>>,
    /// The arena size plan of each struct (R-REG-6).
    plans: HashMap<String, crate::layout::Plan>,
    /// The program's own function names: one of a builtin's name shadows the builtin (DECISIONS.md 70.13).
    user_fns: std::collections::HashSet<String>,
    /// Which parameters of each function are `var` (R-VAR-3).
    var_params: HashMap<String, Vec<bool>>,
    /// Indices of immutable statics in `Sched.statics`.
    static_names: HashMap<String, usize>,
    /// Lexical local binding stack of the function being compiled; slot indices grow monotonically while live so
    /// `f.env.iter().rev()` preserves exact `R-OWN-9` reverse unwind order.
    locals: std::cell::RefCell<Vec<String>>,
    /// High-water mark of `locals.len()` for the function being compiled (`Code::nslots`).
    max_slots: std::cell::Cell<usize>,
    /// Parameter borrow flags (`0..nparams`) of the function being compiled.
    cur_borrowed: std::cell::RefCell<Vec<bool>>,
    /// R-TCE-1: the keys of the self calls of the function being compiled that are lowered to `Op::TailCall`.
    tail: std::cell::RefCell<std::collections::HashSet<usize>>,
    /// Each enclosing `with` block, innermost last (R-OWN-12): the loop depth at its start (a `break` or `continue` leaves
    /// the blocks opened inside its loop) and the `convert` of its close error.
    withs: std::cell::RefCell<Vec<(usize, Option<String>)>>,
    /// Set by `expr_move` for a block, `if`, `match` or `with` in a move position: the value at its tail is moved too, so a
    /// bare name there leaves its binding, as the checker reads it (R-OWN-2; a `with` closes only what is still bound).
    tail_move: std::cell::Cell<bool>,
}

impl Cx {
    /// `name` is a builtin call here: a builtin name that the program does not define itself.
    fn builtin_call(&self, name: &str) -> bool {
        crate::checker::is_builtin_name(name) && !self.user_fns.contains(name)
    }

    fn push_local(&self, name: &str) -> usize {
        let mut l = self.locals.borrow_mut();
        let slot = l.len();
        l.push(name.to_string());
        if l.len() > self.max_slots.get() {
            self.max_slots.set(l.len());
        }
        slot
    }

    fn pop_locals(&self, count: usize) -> usize {
        let mut l = self.locals.borrow_mut();
        let keep = l.len() - count;
        l.truncate(keep);
        keep
    }

    fn resolve_local(&self, name: &str) -> Option<usize> {
        self.locals.borrow().iter().rposition(|n| n == name)
    }

    fn env_depth(&self) -> usize {
        self.locals.borrow().len()
    }
}

fn compile_fn(f: &FnDef, cx: &Cx) -> Code {
    let mut ops = Vec::new();
    cx.locals.borrow_mut().clear();
    cx.max_slots.set(0);
    {
        let mut b = cx.cur_borrowed.borrow_mut();
        b.clear();
        for p in &f.params {
            cx.push_local(&p.name);
            b.push(p.ty.name == "borrow");
        }
    }
    *cx.tail.borrow_mut() = crate::tailcall::lowered(f, &cx.group);
    block(&f.body, &mut ops, cx);
    ops.push(Op::Return);
    for i in 0..ops.len() {
        if matches!(ops[i], Op::TailCall { .. }) {
            let n = tail_extra(&ops, i);
            if let Op::TailCall { extra, .. } = &mut ops[i] {
                *extra = n;
            }
        }
    }
    Code {
        name: f.name.clone(),
        nparams: f.params.len(),
        nslots: cx.max_slots.get(),
        ops,
    }
}

fn block(b: &Block, ops: &mut Vec<Op>, cx: &Cx) {
    // Only the tail of a block in a move position is moved; its statements are not.
    let mv = cx.tail_move.replace(false);
    let mut lets = 0;
    for s in &b.stmts {
        match s {
            Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                expr_move(value, ops, cx);
                let slot = cx.push_local(name);
                ops.push(Op::Bind(slot));
                lets += 1;
            }
            Stmt::SetVar { name, value, .. } => {
                expr_move(value, ops, cx);
                match cx.resolve_local(name) {
                    Some(slot) => ops.push(Op::SetVar(slot)),
                    None => ops.push(Op::Fail(format!("unbound name `{}`", name))),
                }
            }
            Stmt::While { cond, body, .. } => {
                ops.push(Op::LoopEnter(cx.env_depth()));
                let start = ops.len();
                expr(cond, ops, cx);
                let jump_exit = ops.len();
                ops.push(Op::JumpIfNot(0));
                cx.loops.borrow_mut().push((start, Vec::new()));
                block(body, ops, cx);
                ops.push(Op::Pop);
                ops.push(Op::Jump(start));
                let exit = ops.len();
                ops.push(Op::LoopExit);
                ops[jump_exit] = Op::JumpIfNot(exit);
                let breaks = cx.loops.borrow_mut().pop().map(|l| l.1).unwrap_or_default();
                for at in breaks {
                    ops[at] = Op::Break(exit);
                }
            }
            Stmt::Break(_) => {
                with_exit_closes(ops, cx);
                let at = ops.len();
                ops.push(Op::Break(0));
                if let Some(l) = cx.loops.borrow_mut().last_mut() {
                    l.1.push(at);
                }
            }
            Stmt::Continue(_) => {
                // The checker has required an enclosing loop (R-LOP-4); its test is where the next iteration starts.
                let start = cx.loops.borrow().last().map_or(0, |l| l.0);
                with_exit_closes(ops, cx);
                ops.push(Op::Continue(start));
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                expr(value, ops, cx);
                let a = cx.push_local(tx);
                let b = cx.push_local(rx);
                ops.push(Op::BindPair(a, b));
                lets += 2;
            }
            Stmt::LetFields { fields, value, .. } => {
                expr_move(value, ops, cx);
                let pairs = fields.iter().map(|f| (f.clone(), cx.push_local(f))).collect();
                ops.push(Op::Destructure(pairs));
                lets += fields.len();
            }
            Stmt::Expr(e) | Stmt::Discard(e) => {
                expr(e, ops, cx);
                ops.push(Op::Pop);
            }
            Stmt::Return(e, _) => {
                expr_move(e, ops, cx);
                // A `return` leaves every open `with` block of the function, innermost first (R-OWN-12).
                let withs = cx.withs.borrow().clone();
                for (_, conv) in withs.into_iter().rev() {
                    with_close(ops, WithMode::Ret, conv);
                }
                ops.push(Op::Return);
            }
            Stmt::Assign { base, path, value, .. } => {
                expr_move(value, ops, cx);
                match cx.resolve_local(base) {
                    Some(slot) => ops.push(Op::SetPath { slot, var: base.clone(), path: path.clone() }),
                    None => ops.push(Op::Fail(format!("cannot assign field `{}` of `{}`", path.join("."), base))),
                }
            }
            Stmt::IndexAssign { base, vec_path, index, path, value, .. } => {
                expr(index, ops, cx);
                expr_move(value, ops, cx);
                match cx.resolve_local(base) {
                    Some(slot) => ops.push(Op::SetIndex { slot, var: base.clone(), vec_path: vec_path.clone(), path: path.clone() }),
                    None => ops.push(Op::Fail(format!("`{}` has no Vec named `{}`", base, base))),
                }
            }
        }
    }
    match &b.tail {
        Some(t) if mv => expr_move(t, ops, cx),
        Some(t) => expr(t, ops, cx),
        None => ops.push(Op::Push(Value::Unit)),
    }
    if lets > 0 {
        let base = cx.pop_locals(lets);
        ops.push(Op::PopEnv(base, lets));
    }
}

/// The `extra` of each lowered tail call of a program, by call node: what cgen charges the on_unwind deadline, so the
/// two engines count the same (lane 065e).
pub fn tail_extras(prog: &Program) -> HashMap<usize, usize> {
    let mut m = HashMap::new();
    for c in compile(prog) {
        for op in &c.ops {
            if let Op::TailCall { key, extra, .. } = op {
                m.insert(*key, *extra);
            }
        }
    }
    m
}

/// The operations a plain call at `ops[i]` runs after its callee returns, up to the caller's `Return`: the jumps and
/// environment pops on the way (the code after a tail call in tail position is only these).
fn tail_extra(ops: &[Op], i: usize) -> usize {
    let (mut j, mut n) = (i + 1, 0);
    while n <= ops.len() {
        match ops.get(j) {
            Some(Op::Jump(t)) => {
                n += 1;
                j = *t;
            }
            Some(Op::PopEnv(..)) => {
                n += 1;
                j += 1;
            }
            Some(Op::Return) => return n + 1,
            _ => return n,
        }
    }
    n
}

/// The close of the innermost open `with` at an exit of its block (R-OWN-12): `WithClose`, then the error path that a
/// failing close takes: its `convert` (R-RES-3) and `WithErr`.
fn with_close(ops: &mut Vec<Op>, mode: WithMode, conv: Option<String>) {
    let at = ops.len();
    ops.push(Op::WithClose { mode, after: 0 });
    if let Some(c) = conv {
        ops.push(Op::Call { name: c, argc: 1 });
    }
    ops.push(Op::WithErr);
    let after = ops.len();
    ops[at] = Op::WithClose { mode, after };
}

/// A `break` or `continue` leaves the `with` blocks opened inside its loop, innermost first (R-OWN-12).
fn with_exit_closes(ops: &mut Vec<Op>, cx: &Cx) {
    let depth = cx.loops.borrow().len();
    let withs = cx.withs.borrow().clone();
    for (_, conv) in withs.into_iter().rev().take_while(|w| w.0 == depth) {
        with_close(ops, WithMode::Exit, conv);
    }
}

/// An expression in a move position (R-OWN-2): a bare name is moved out of its binding, so a
/// resource value moved here is not unwound by its old owner (R-OWN-9, finding 47).
fn expr_move(e: &Expr, ops: &mut Vec<Op>, cx: &Cx) {
    match &e.kind {
        ExprKind::Var(name) => {
            if let Some(slot) = cx.resolve_local(name) {
                let is_borrow = cx.cur_borrowed.borrow().get(slot).copied().unwrap_or(false);
                ops.push(Op::Move { slot, is_borrow });
            } else if let Some(&idx) = cx.static_names.get(name) {
                ops.push(Op::LoadStatic(idx));
            } else {
                ops.push(Op::Fail(format!("unbound name `{}`", name)));
            }
        }
        // The value of a block, `if`, `match` or `with` here is moved: so is a bare name at its tail (`tail_move`).
        ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::With { .. } => {
            let outer = cx.tail_move.replace(true);
            expr(e, ops, cx);
            cx.tail_move.set(outer);
        }
        _ => expr(e, ops, cx),
    }
}

fn expr(e: &Expr, ops: &mut Vec<Op>, cx: &Cx) {
    match &e.kind {
        // A whole-number literal that the checker typed `Float` (`x / 2` with `x: Float`) is a Float.
        ExprKind::Int(n, site) if *site.borrow() == IntTy::Float => ops.push(Op::Push(Value::Float(*n as f64))),
        ExprKind::Int(n, _) => ops.push(Op::Push(Value::Int(*n as i128))),
        ExprKind::Float(x) => ops.push(Op::Push(Value::Float(*x))),
        ExprKind::Str(s) => ops.push(Op::Push(Value::Str(s.clone()))),
        ExprKind::Bool(b) => ops.push(Op::Push(Value::Bool(*b))),
        ExprKind::Var(name) => {
            if let Some(slot) = cx.resolve_local(name) {
                ops.push(Op::Load(slot));
            } else if let Some(&idx) = cx.static_names.get(name) {
                ops.push(Op::LoadStatic(idx));
            } else {
                ops.push(Op::Fail(format!("unbound name `{}`", name)));
            }
        }
        ExprKind::Neg(inner, ty) => {
            expr(inner, ops, cx);
            ops.push(Op::Neg(*ty.borrow()));
        }
        ExprKind::Binary { op: op @ (BinOp::And | BinOp::Or), lhs, rhs, .. } => {
            expr(lhs, ops, cx);
            let at = ops.len();
            ops.push(Op::ShortCircuit { or: *op == BinOp::Or, target: 0 });
            expr(rhs, ops, cx);
            let end = ops.len();
            ops[at] = Op::ShortCircuit { or: *op == BinOp::Or, target: end };
        }
        ExprKind::Binary { op, lhs, rhs, ty } => {
            expr(lhs, ops, cx);
            expr(rhs, ops, cx);
            ops.push(Op::Bin(*op, *ty.borrow()));
        }
        ExprKind::Not(inner) => {
            expr(inner, ops, cx);
            ops.push(Op::Not);
        }
        ExprKind::BitNot(inner, ty) => {
            expr(inner, ops, cx);
            ops.push(Op::BitNot(*ty.borrow()));
        }
        ExprKind::Try(inner, site) => {
            // `r?` takes the payload out of a named Result: a resource in it leaves the name (lane 038).
            expr_move(inner, ops, cx);
            let unwrap = ops.len();
            ops.push(Op::Unwrap(0));
            // Convert the error by the `convert` the checker chose (R-RES-3); it returns the new error.
            if let Some(conv) = site.borrow().clone() {
                ops.push(Op::Call { name: conv, argc: 1 });
            }
            ops.push(Op::EarlyErr);
            let after = ops.len();
            ops[unwrap] = Op::Unwrap(after);
        }
        ExprKind::If { cond, then, els } => {
            let mv = cx.tail_move.replace(false);
            expr(cond, ops, cx);
            let jump_else = ops.len();
            ops.push(Op::JumpIfNot(0));
            cx.tail_move.set(mv);
            block(then, ops, cx);
            let jump_end = ops.len();
            ops.push(Op::Jump(0));
            let else_start = ops.len();
            cx.tail_move.set(mv);
            match els {
                Some(b) => block(b, ops, cx),
                None => ops.push(Op::Push(Value::Unit)),
            }
            cx.tail_move.set(false);
            let end = ops.len();
            ops[jump_else] = Op::JumpIfNot(else_start);
            ops[jump_end] = Op::Jump(end);
        }
        ExprKind::Block(b) => block(b, ops, cx),
        ExprKind::TryBlock(b) => {
            let begin = ops.len();
            let env = cx.env_depth();
            ops.push(Op::TryBegin { env, end: 0 });
            block(b, ops, cx);
            ops.push(Op::TryEnd);
            let end = ops.len();
            ops[begin] = Op::TryBegin { env, end };
        }
        ExprKind::With { name, value, body, conv } => {
            // R-OWN-12: every exit of the block closes the resource while its binding still holds it: the end here,
            // `break`, `continue` and `return` by their own `WithClose`, a `?` in `EarlyErr`.
            let mv = cx.tail_move.replace(false);
            expr_move(value, ops, cx);
            let slot = cx.push_local(name);
            ops.push(Op::BindWith(slot));
            let conv = conv.borrow().clone();
            let depth = cx.loops.borrow().len();
            cx.withs.borrow_mut().push((depth, conv.clone()));
            cx.tail_move.set(mv);
            block(body, ops, cx);
            cx.withs.borrow_mut().pop();
            with_close(ops, WithMode::End, conv);
            cx.pop_locals(1);
        }
        ExprKind::StructLit { name, fields } => {
            for (_, a) in fields {
                expr_move(a, ops, cx);
            }
            let names = fields.iter().map(|(f, _)| f.clone()).collect();
            ops.push(Op::MkRecord { name: name.clone(), fields: names });
        }
        ExprKind::StaticCall { .. } => unreachable!("mono.rs makes a static trait call a plain call (lane 283)"),
        ExprKind::Variant { ty, name, args } => {
            for a in args {
                expr_move(a, ops, cx);
            }
            ops.push(Op::MkVariant { ty: ty.clone(), name: name.clone(), argc: args.len() });
        }
        ExprKind::Field { base, name } => {
            expr(base, ops, cx);
            ops.push(Op::Field(name.clone()));
        }
        ExprKind::Index { base, index } => {
            expr(base, ops, cx);
            expr(index, ops, cx);
            ops.push(Op::Index(vec_name(base)));
        }
        ExprKind::VecLit(elems) => {
            for a in elems {
                expr_move(a, ops, cx);
            }
            ops.push(Op::VecLit(elems.len()));
        }
        ExprKind::Method { recv, name, .. } => {
            // The methods in the subset are checked by types.rs: `close()`, `join()`, `clone()`, `set()`.
            match name.as_str() {
                "close" => {
                    expr_move(recv, ops, cx);
                    ops.push(Op::Close);
                }
                "join" => {
                    expr(recv, ops, cx);
                    ops.push(Op::Join);
                }
                "set" => {
                    // `o.items.set(v)` (R-REG-5): store into the field path of the variable `o`.
                    if let (Some((var, path)), ExprKind::Method { args, .. }) = (crate::parser::field_path(recv), &e.kind) {
                        if let Some(v) = args.first() {
                            expr_move(v, ops, cx);
                        }
                        match cx.resolve_local(&var) {
                            Some(slot) => ops.push(Op::SetPath { slot, var, path }),
                            None => ops.push(Op::Fail(format!("cannot assign field `{}` of `{}`", path.join("."), var))),
                        }
                    }
                    ops.push(Op::Push(Value::Unit));
                }
                // `get()` on a Cell reads the field it names (24.1: an unset one fails); `clone()` on a channel end
                // is the same channel value.
                "get" => {
                    expr(recv, ops, cx);
                    ops.push(Op::CellGet);
                }
                _ => {
                    expr(recv, ops, cx);
                }
            }
        }
        ExprKind::Arena { name, budget, block: b } => {
            // The arena name is a value that carries the arena's index. Values are copies (finding 60); the
            // arena keeps the budget and the bytes charged (R-REG-6).
            if let Some(e) = budget {
                expr(e, ops, cx);
            }
            ops.push(Op::NewArena { budgeted: budget.is_some() });
            let slot = cx.push_local(name);
            ops.push(Op::Bind(slot));
            block(b, ops, cx);
            let popped = cx.pop_locals(1);
            debug_assert_eq!(popped, slot);
            ops.push(Op::EndArena(slot));
        }
        ExprKind::NewIn { ty, region, fields } => {
            for (_, a) in fields {
                expr_move(a, ops, cx);
            }
            let names = fields.iter().map(|(f, _)| f.clone()).collect();
            ops.push(Op::MkRecord { name: ty.clone(), fields: names });
            match cx.resolve_local(region) {
                Some(slot) => ops.push(Op::Load(slot)),
                None => ops.push(Op::Fail(format!("unbound name `{}`", region))),
            }
            let plan = cx.plans.get(ty).cloned().unwrap_or(crate::layout::Plan { fixed: crate::layout::HEADER, texts: Vec::new() });
            ops.push(Op::ArenaCharge { plan });
        }
        ExprKind::Decode { target, arg } => {
            expr(arg, ops, cx);
            let fields = cx.decls.get(&target.name).cloned().unwrap_or_default();
            ops.push(Op::Decode { target: target.name.clone(), fields });
        }
        ExprKind::Call { name, args, .. } if name == "channel" && args.len() == 2 && cx.builtin_call(name) => {
            expr(&args[0], ops, cx);
            push_name_or_expr(&args[1], ops, cx);
            ops.push(Op::Call { name: name.clone(), argc: 2 });
        }
        ExprKind::Call { name, args, .. } if name == "race" && cx.builtin_call(name) => {
            for a in args {
                push_name_or_expr(a, ops, cx);
            }
            ops.push(Op::Call { name: name.clone(), argc: args.len() });
        }
        ExprKind::Call { name, args, .. } if name == "retry" && cx.builtin_call(name) => {
            // `retry(f)` runs `f` once (R-SND-5); the checker has already required it be idempotent.
            if let Some(Expr { kind: ExprKind::Var(f), .. }) = args.first() {
                ops.push(Op::Call { name: f.clone(), argc: 0 });
            }
        }
        ExprKind::Call { name, args, .. } if mutator_buffer(name).is_some() && cx.builtin_call(name) => {
            // The buffer is changed in place, not moved (R-BYT-1); the other operands are read.
            let bi = mutator_buffer(name).expect("checked by the guard");
            for (i, a) in args.iter().enumerate() {
                if i != bi {
                    expr(a, ops, cx);
                }
            }
            match args.get(bi).and_then(crate::parser::field_path) {
                Some((var, path)) => match cx.resolve_local(&var) {
                    Some(slot) => ops.push(Op::Mutate { slot, name: name.clone(), path, argc: args.len() - 1 }),
                    None => ops.push(Op::Fail(format!("`{}` has no buffer named `{}`", name, var))),
                },
                _ => unreachable!("the checker names the buffer of a mutating builtin (R-BYT-1)"),
            }
        }
        ExprKind::Call { name, args, .. } => {
            // A borrow argument is read, not moved; print, log, cancel and net_call only read (R-OWN-2).
            let borrows = cx.borrow_params.get(name);
            let vars = cx.var_params.get(name);
            let reads_only = cx.builtin_call(name)
                && (matches!(name.as_str(), "print" | "eprint" | "__bench" | "__unit" | "log" | "cancel" | "net_call" | "disk_write" | "decode")
                    || name.starts_with("__rt_ctx_")
                    || name.starts_with("__rt_drain_")
                    || crate::checker::is_bytes_builtin(name)
                    || crate::checker::is_vec_builtin(name)
                    || crate::checker::is_host_builtin(name));
            let syncx_borrow_arg0 = cx.builtin_call(name)
                && matches!(
                    name.as_str(),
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
            // A `var` argument is taken after every other argument is evaluated, so a pure read of the same buffer in a
            // later argument sees it (R-VAR-4, lane 126); `back` counts the values pushed above its place.
            let mut taken = Vec::new();
            for (i, a) in args.iter().enumerate() {
                let var_arg = vars.map_or(false, |b| b.get(i).copied().unwrap_or(false));
                let borrowed = reads_only
                    || (i == 0 && syncx_borrow_arg0)
                    || borrows.map_or(false, |b| b.get(i).copied().unwrap_or(false));
                if let (true, ExprKind::Var(n)) = (var_arg, &a.kind) {
                    taken.push((i, n.clone()));
                } else if borrowed {
                    expr(a, ops, cx);
                } else {
                    expr_move(a, ops, cx);
                }
            }
            for (k, (i, n)) in taken.iter().enumerate() {
                let back = args.len() - 1 - i - (taken.len() - 1 - k);
                match cx.resolve_local(n) {
                    Some(slot) => ops.push(Op::TakeVar(slot, back)),
                    None => ops.push(Op::Fail(format!("unbound name `{}`", n))),
                }
            }
            if cx.tail.borrow().contains(&crate::tailcall::key(e)) {
                ops.push(Op::TailCall { argc: args.len(), extra: 0, callee: name.clone(), key: crate::tailcall::key(e) });
            } else {
                ops.push(Op::Call { name: name.clone(), argc: args.len() });
            }
        }
        ExprKind::Spawn { name, args } => {
            for a in args {
                expr_move(a, ops, cx);
            }
            ops.push(Op::Spawn { name: name.clone(), argc: args.len() });
        }
        ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
        ExprKind::Match { scrut, arms } => {
            let mv = cx.tail_move.replace(false);
            expr(scrut, ops, cx);
            let n = cx.matches.get();
            cx.matches.set(n + 1);
            let scrut_name = format!("#match{}", n);
            // A named scrutinee is emptied when an arm moves a resource out of it (lane 038).
            // Resolve before pushing the arm bindings (`match r { Ok(r) => .. }`, lane 038 review F3).
            let src_slot = match &scrut.kind {
                ExprKind::Var(v) => cx.resolve_local(v),
                _ => None,
            };
            let scrut_slot = cx.push_local(&scrut_name);
            ops.push(Op::Bind(scrut_slot));
            let mut emptied = vec![scrut_slot];
            if let Some(s) = src_slot {
                emptied.push(s);
            }
            let mut arm_tests = Vec::new();
            let mut ends = Vec::new();
            for arm in arms {
                let (pat, k) = match &arm.pat {
                    Pat::Wild => (ArmPat::Any, 0),
                    Pat::Lit(..) => unreachable!("a literal pattern is lowered to `if` before this pass (lower.rs)"),
                    Pat::Bind(b) => (ArmPat::Whole(cx.push_local(b)), 1),
                    Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
                    Pat::Variant { name, binds, .. } => {
                        let mut bs = Vec::with_capacity(binds.len());
                        let mut k = 0;
                        for b in binds {
                            if b == "_" {
                                bs.push(None);
                            } else {
                                bs.push(Some(cx.push_local(b)));
                                k += 1;
                            }
                        }
                        (ArmPat::Variant { name: name.clone(), binds: bs }, k)
                    }
                };
                arm_tests.push(ops.len());
                let inspect = matches!(&arm.pat, Pat::Variant { binds, .. } if binds.iter().any(|b| crate::patlower::inspection(b)));
                ops.push(Op::Arm { scrut: scrut_slot, emptied: if inspect { Vec::new() } else { emptied.clone() }, pat, next: 0 });
                if mv {
                    expr_move(&arm.body, ops, cx);
                } else {
                    expr(&arm.body, ops, cx);
                }
                if k > 0 {
                    let base = cx.pop_locals(k);
                    ops.push(Op::PopEnv(base, k));
                }
                ends.push(ops.len());
                ops.push(Op::Jump(0));
                let next = ops.len();
                if let Op::Arm { next: target, .. } = &mut ops[*arm_tests.last().unwrap()] {
                    *target = next;
                }
            }
            ops.push(Op::MatchFail);
            let end = ops.len();
            for j in ends {
                ops[j] = Op::Jump(end);
            }
            let scrut_base = cx.pop_locals(1);
            ops.push(Op::PopEnv(scrut_base, 1));
        }
        ExprKind::Select { arms, .. } => {
            use crate::parser::SelectArmKind;
            let mv = cx.tail_move.replace(false);
            let mut specs = Vec::with_capacity(arms.len());
            for arm in arms {
                match &arm.kind {
                    SelectArmKind::Recv { chan, .. } => {
                        expr(chan, ops, cx);
                        specs.push(OpSelectArm::Recv);
                    }
                    SelectArmKind::Send { chan, val } => {
                        expr(chan, ops, cx);
                        expr_move(val, ops, cx);
                        specs.push(OpSelectArm::Send);
                    }
                    SelectArmKind::CtxDone { ctx, .. } => {
                        expr(ctx, ops, cx);
                        specs.push(OpSelectArm::CtxDone);
                    }
                    SelectArmKind::After(ms) => {
                        expr(ms, ops, cx);
                        specs.push(OpSelectArm::After);
                    }
                    SelectArmKind::Default => specs.push(OpSelectArm::Default),
                }
            }
            let op_idx = ops.len();
            ops.push(Op::Select { arms: specs, targets: Vec::new() });
            let mut targets = Vec::with_capacity(arms.len());
            let mut ends = Vec::with_capacity(arms.len());
            for arm in arms {
                targets.push(ops.len());
                let slot = arm.kind.bind().filter(|b| *b != "_").map(|b| cx.push_local(b));
                if let Some(s) = slot {
                    ops.push(Op::Bind(s));
                } else if matches!(arm.kind, SelectArmKind::Recv { .. } | SelectArmKind::CtxDone { .. }) {
                    ops.push(Op::Pop);
                }
                if mv {
                    expr_move(&arm.body, ops, cx);
                } else {
                    expr(&arm.body, ops, cx);
                }
                if slot.is_some() {
                    let base = cx.pop_locals(1);
                    ops.push(Op::PopEnv(base, 1));
                }
                ends.push(ops.len());
                ops.push(Op::Jump(0));
            }
            let end = ops.len();
            if let Op::Select { targets: ts, .. } = &mut ops[op_idx] {
                *ts = targets;
            }
            for j in ends {
                ops[j] = Op::Jump(end);
            }
        }
    }
}

/// A name passed as a string (an overflow policy or a race branch), else an ordinary expression.
fn push_name_or_expr(e: &Expr, ops: &mut Vec<Op>, cx: &Cx) {
    match &e.kind {
        ExprKind::Var(n) => ops.push(Op::Push(Value::Str(n.clone()))),
        _ => expr(e, ops, cx),
    }
}

/// What a riverflow is waiting for.
#[derive(Debug, Clone, PartialEq)]
enum Wait {
    Send(usize),
    Recv(usize),
    /// Until the given riverflow is done (R-SCP-1).
    Join(usize),
    /// Until any of the riverflows is done (R-SCP-2).
    Race(Vec<usize>),
    /// Until all of the riverflows are done (the losers of a race, after cancellation).
    AllDone(Vec<usize>),
    /// Multi-arm `select` waiter set.
    Select {
        recv_chans: Vec<usize>,
        send_chans: Vec<usize>,
        ctx_cancels: Vec<i64>,
        wake_tick: Option<u64>,
        wake_ns: Option<i128>,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Ready,
    Waiting(Wait),
    Done,
}

/// One activation of a function: where it is, its locals and its operands.
struct Frame {
    func: usize,
    pc: usize,
    env: Vec<Value>,
    stack: Vec<Value>,
    /// Open `try` blocks, innermost last: where to unwind to on `?`.
    tries: Vec<TryMark>,
    /// Open `while` loops, innermost last: the operand, binding, `try` and arena depths at its start (R-LOP-2).
    loops: Vec<(usize, usize, usize, usize)>,
    /// The `var` parameters of this frame (R-VAR-3): the parameter's env index and the caller's env index to write back
    /// on return.
    var_back: Vec<(usize, usize)>,
    /// Operations of tail calls that replaced this frame's callers' returns: the on_unwind deadline pays them when this
    /// frame returns, as the plain calls would have run them after their callee (lane 065e).
    owed: i64,
    /// The arenas whose block this frame has entered and not yet left, innermost last. They close when the frame is discarded
    /// for any reason: return, `?`, unwinding, a failure.
    arenas: Vec<usize>,
    /// The count of frames of this riverflow that the depth rule counts, this one included (a frame a tail call entered in
    /// the MIR executor is not counted, DECISIONS 116.289).
    depth: usize,
    /// The env indices of the resources of the open `with` blocks, innermost last (R-OWN-12).
    withs: Vec<usize>,
}

/// How a frame is entered, for the depth rule (DECISIONS 116.289).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Entry {
    /// An ordinary call or a riverflow's first call: counted and checked.
    Plain,
    /// A call that the AST engine lowers to a tail call (`Op::TailCall`, frame replacement); only the MIR executor enters
    /// frames this way: not counted, not checked.
    Tail,
    /// The entry of an `on_unwind` function: counted, never checked (so its `.expect` cannot panic because of the bound).
    Unwind,
}

/// The state a `try` block returns to when `?` exits it.
struct TryMark {
    env: usize,
    stack: usize,
    end: usize,
    loops: usize,
    arenas: usize,
}

/// Forgets the `with` blocks of `f` whose resource is bound at env index `env` or above: a `break` or `continue` leaves them, and
/// the `WithClose` before it has closed them (R-OWN-12).
fn forget_withs(f: &mut Frame, env: usize) {
    while f.withs.last().map_or(false, |a| *a >= env) {
        f.withs.pop();
    }
}

/// Closes the arenas of `f` above the first `keep` (innermost first) and forgets them: their block has ended on this exit path.
fn close_to(arenas: &mut [ArenaState], f: &mut Frame, keep: usize) {
    for &a in f.arenas[keep.min(f.arenas.len())..].iter().rev() {
        arenas[a].closed = true;
    }
    f.arenas.truncate(keep);
}

/// Overflow policy of a channel (R-CHN-4).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Policy {
    Block,
    DropNewest,
    DropOldest,
    Fail,
}

impl Policy {
    fn from_name(name: &str) -> Option<Policy> {
        Some(match name {
            "Block" => Policy::Block,
            "DropNewest" => Policy::DropNewest,
            "DropOldest" => Policy::DropOldest,
            "Fail" => Policy::Fail,
            _ => return None,
        })
    }
}

/// The `on_unwind` calls still to run for a cancelled riverflow (R-OWN-9). `budget` counts the
/// operations left of the current one's deadline (a stand-in for the duration, DECISIONS.md 17.5).
struct Unwinding {
    queue: VecDeque<(String, Value, Option<i64>)>,
    budget: Option<i64>,
}

/// State of a `race` in progress in one riverflow (R-SCP-2).
#[derive(Debug, Clone)]
struct RaceState {
    ids: Vec<usize>,
    winner: Option<usize>,
}

/// A join handle that records its task id on last drop so unjoined resource results unwind (B-2220).
#[derive(Debug, Clone)]
pub struct HandleRef {
    pub(super) id: usize,
    _drop: std::rc::Rc<DetachOnDrop>,
}

impl PartialEq for HandleRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

#[derive(Debug)]
struct DetachOnDrop {
    id: usize,
    queue: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
}

impl Drop for DetachOnDrop {
    fn drop(&mut self) {
        self.queue.borrow_mut().push(self.id);
    }
}

/// A riverflow. All of its state lives here, on the heap.
struct Task {
    name: String,
    status: Status,
    frames: Vec<Frame>,
    /// Arguments for the first call, taken when the riverflow first runs.
    start: Option<Vec<Value>>,
    /// Set by `cancel`; acted on at the next cancellation point (R-CAN-1, R-CAN-2).
    cancelled: bool,
    /// Set once the riverflow starts unwinding; cancellation is then ignored (shielded, R-OWN-9).
    unwinding: Option<Unwinding>,
    /// Lane 284 (F1): the riverflow failed (a runtime error); it unwinds like a cancelled one and a join of it fails (F2).
    failed: bool,
    /// The value its outermost function returned.
    result: Option<Value>,
    /// Set when the last `Handle` to this riverflow is dropped without joining (or on `race` loss).
    detached: bool,
    /// Set when `join` or `race` has claimed `result`.
    joined: bool,
    race: Option<RaceState>,
    /// In the ready queue (a riverflow is queued at most once).
    queued: bool,
    /// Order in which waiting riverflows blocked: channel wake-ups follow it.
    wait_seq: u64,
    /// Deadline (ns and seeded tick) for a blocked `select` `after` / `ctx_done` timer.
    select_deadline_ns: Option<i128>,
    select_wake_tick: Option<u64>,
    select_after_deadline_ns: Option<i128>,
    select_after_wake_tick: Option<u64>,
    select_cancel_fired: bool,
    ctx_cancel_latched: bool,
    /// Payload delivered to the winning arm of MIR `select` until `__select_take_*` reads it.
    select_val: Option<Value>,
}

struct Chan {
    cap: usize,
    /// Messages in FIFO order, each with the logical tick from which the receiver can see it.
    buf: VecDeque<(Value, u64)>,
    policy: Policy,
}

/// Knobs of the seeded simulator (`--seed` and friends in `main.rs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimConfig {
    pub seed: u64,
    /// Chance of dropping each message, in per mille (0 = no loss).
    pub loss_permille: u64,
    /// A message is visible to the receiver after 0..=max_delay logical ticks.
    pub max_delay: u64,
    /// Each riverflow's `now()` is offset by a value in -max_skew..=max_skew.
    pub max_skew: i64,
    /// At a crash, a surviving unsynced write may be torn (only a prefix persists).
    pub torn: bool,
}

impl SimConfig {
    pub fn new(seed: u64) -> SimConfig {
        SimConfig { seed, loss_permille: 0, max_delay: 2, max_skew: 3, torn: false }
    }
}

/// splitmix64: a small deterministic generator. Modulo bias is negligible for the small ranges used.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in 0..n (n > 0).
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

/// Crash point: the simulated power cut is armed at the first disk operation and fires within
/// this many logical ticks after it, or at the end of the run if the program ends first.
const CRASH_WINDOW: u64 = 6;

/// The simulated disk (D-F storage faults). `durable` survives a crash; `pending` is written but not
/// synced, and a crash decides each of its writes independently.
#[derive(Default)]
struct Disk {
    durable: Vec<Value>,
    pending: Vec<Value>,
    crash_at: Option<u64>,
    crashed: bool,
}

/// The state of a seeded run.
struct SimState {
    cfg: SimConfig,
    rng: Rng,
    /// Logical tick: one per scheduling decision and per disk operation.
    tick: u64,
    /// Clock skew of each riverflow, by id.
    skew: Vec<i64>,
}

/// How one run of a riverflow ended.
enum Step {
    /// Reached a suspend point; the scheduler picks the next riverflow.
    Suspended,
    /// The riverflow has no frame left.
    Finished,
    /// A runtime error inside the riverflow.
    Failed(String),
}

/// Result of a builtin call.
enum Builtin {
    Value(Value),
    /// `yield()`: the value Unit is pushed, then the riverflow suspends.
    Yield,
    /// A send, receive, join or race that cannot proceed: the riverflow waits and retries the same
    /// call on resume, so the arguments are handed back to be restored.
    Block(Vec<Value>),
    /// Not a builtin: a call to a user function with these arguments.
    User(Vec<Value>),
    /// `exit(code)`: the program ends now with this status (DECISIONS.md 25.4).
    Exit(i64),
    /// The simulated power cut fired during this call: the run halts.
    Crash,
}

/// Clear dead local slots from `from` onward so `f.env.iter().rev()` never sees stale resources (R-OWN-9).
#[inline(always)]
fn clear_env(env: &mut [Value], from: usize) {
    for slot in &mut env[from..] {
        *slot = Value::Unit;
    }
}

/// Lane 428: the same answer as `a == b` on two names, without the call into the memory comparison for short names.
#[cfg(test)]
#[inline(always)]
fn same_name(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    if x.len() != y.len() {
        return false;
    }
    if x.len() <= 16 {
        let mut i = 0;
        while i < x.len() {
            if x[i] != y[i] {
                return false;
            }
            i += 1;
        }
        true
    } else {
        x == y
    }
}

/// Lane 428: `v.clone()` with the scalar cases in line (the clone of a `Value` is a call).
#[inline(always)]
fn fast_clone(v: &Value) -> Value {
    match v {
        Value::Int(n) => Value::Int(*n),
        Value::Bool(b) => Value::Bool(*b),
        Value::Float(x) => Value::Float(*x),
        Value::Unit => Value::Unit,
        other => other.clone(),
    }
}

/// Lane 428: the result of an integer operation that cannot fail, for the operands of an `Op::Bin` that are both `Int`.
/// `None` for every case that `binary` answers with an error (a result out of range, a zero divisor, a quotient that does
/// not fit 64 bits) and for the operators it does not handle; the caller then runs `binary`, which gives the error text.
#[inline(always)]
fn int_fast(op: BinOp, ty: IntTy, a: i128, b: i128) -> Option<Value> {
    let in_range = |n: i128| {
        let (lo, hi) = ty.range();
        n >= lo && n <= hi
    };
    match op {
        BinOp::Add => {
            let n = a + b;
            if in_range(n) { Some(Value::Int(n)) } else { None }
        }
        BinOp::Sub => {
            let n = a - b;
            if in_range(n) { Some(Value::Int(n)) } else { None }
        }
        BinOp::Lt => Some(Value::Bool(a < b)),
        BinOp::Le => Some(Value::Bool(a <= b)),
        BinOp::Gt => Some(Value::Bool(a > b)),
        BinOp::Ge => Some(Value::Bool(a >= b)),
        BinOp::Eq => Some(Value::Bool(a == b)),
        BinOp::NotEq => Some(Value::Bool(a != b)),
        BinOp::Div | BinOp::Rem => {
            // Operands that fit 64 bits divide with the 64-bit instruction; `i64::MIN / -1` and a zero divisor go to `binary`.
            let (x, y) = (i64::try_from(a).ok()?, i64::try_from(b).ok()?);
            if y == 0 || (x == i64::MIN && y == -1) {
                return None;
            }
            let q = (x / y) as i128;
            if !in_range(q) {
                return None;
            }
            Some(Value::Int(if op == BinOp::Div { q } else { (x % y) as i128 }))
        }
        _ => None,
    }
}

/// Lane 428: a small multiplicative hash for the function names (FNV-1a): the std library has hundreds of functions and
/// a call looks its name up, so the default hasher's cost per byte would show.
#[derive(Default, Clone, Copy)]
struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        // The length and up to the first and the last 8 bytes: a name that differs elsewhere only collides, and the map
        // still compares the whole name.
        let n = bytes.len();
        let mut h = (self.0 ^ n as u64).wrapping_mul(0x9e3779b97f4a7c15);
        let mut word = |b: &[u8]| {
            let mut w = [0u8; 8];
            w[..b.len()].copy_from_slice(b);
            h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x9e3779b97f4a7c15);
            h ^= h >> 29;
        };
        word(&bytes[..n.min(8)]);
        if n > 8 {
            word(&bytes[n - n.min(8)..]);
        }
        self.0 = h;
    }
    fn write_u8(&mut self, _: u8) {}
}

type NameMap = std::collections::HashMap<String, usize, std::hash::BuildHasherDefault<NameHasher>>;

/// The first index of each function name in `code`.
fn fn_index_of(code: &[Code]) -> NameMap {
    let mut m = NameMap::default();
    for (i, c) in code.iter().enumerate() {
        m.entry(c.name.clone()).or_insert(i);
    }
    m
}

struct Sched {
    code: std::rc::Rc<Vec<Code>>,
    /// Lane 428: the index in `code` of the first function of each name (what `code.iter().position(|c| c.name == name)`
    /// finds), so a call does not scan every function.
    fn_index: NameMap,
    /// Lane 428: per call site (`func`, `pc`), what the name there is, learnt on its first call (`CALL_UNKNOWN` at first):
    /// a function that the program defines (`CALL_USER`: `builtin` answers `Builtin::User`, so the call goes to `enter`
    /// directly), or a builtin that no function of the program shadows (`CALL_BUILTIN`, `CALL_BUILTIN_DEEP` for the
    /// builtins whose arguments are guarded deeply). Each depends on the name and the program only.
    call_kind: Vec<Vec<u8>>,
    /// Set in a MIR run (lane 017): the flattened MIR, executed by `mir_exec` instead of `code`.
    mir: Option<std::rc::Rc<mir_exec::Flat>>,
    /// The depth rule's bound in frames of one riverflow (`stack_levels`, read once at construction).
    max_depth: usize,
    /// Operations executed (AST bytecode ops, or the ticks of the MIR instructions): the differential test compares them.
    ops: u64,
    /// The runner's per-unit limit (`--timeout-ms`): checked every 4096 operations; `timed_out` is set when it passes.
    deadline: Option<std::time::Instant>,
    timed_out: bool,
    current: usize,
    halted: bool,
    tasks: Vec<Task>,
    chans: Vec<Chan>,
    step: u64,
    trace: Vec<String>,
    error: Option<String>,
    /// Immutable globals (R-SND-7).
    statics: Vec<(String, Value)>,
    /// Resource struct name to (its `on_unwind` function, its deadline in steps) (R-OWN-9).
    unwinders: HashMap<String, (String, Option<i64>)>,
    /// Names of the resource types, whose values get a serial (R-OWN-9).
    resources: HashSet<String>,
    serial: i64,
    /// Present only in a seeded run (N4).
    sim: Option<SimState>,
    /// Lane 081: the milliseconds `test_clock_advance` has added to the test clock (0 unless `--test-clock`).
    tc_off: i128,
    /// The ready queue (production scheduling, B4): riverflows in the order they became runnable. A spawn, a yield and
    /// every wake-up appends; dispatch takes the front. Unused in a seeded run, which picks among the runnable ones.
    ready: VecDeque<usize>,
    wait_ctr: u64,
    /// Lane 470 (B-838): the counter of senders that block again in the slice they were woken in; it counts down from below every
    /// `wait_ctr` value, so they take the head of the sender order (the C runtime's `rt_wl_add_front`).
    front_ctr: u64,
    /// Lane 470 (B-838): the channel the running riverflow was woken for (set by the dispatch that started its slice, cleared by the next).
    woken_for: Option<usize>,
    disk: Disk,
    /// Declared field names of each struct, in declaration order (missing fields of `new_in`).
    struct_fields: HashMap<String, Vec<String>>,
    /// The arenas made so far, by index (R-REG-6).
    arenas: Vec<ArenaState>,
    /// The simulated host files and the command-line arguments (DECISIONS.md 25.4).
    host: HostSim,
    /// The test hooks on `close()` (`close_hooks`).
    close_hooks: CloseHooks,
    /// The status `exit(code)` ended the run with.
    exit_status: Option<i64>,
    /// The unit results `__unit` reported (lane 144 R3).
    units: Vec<UnitRecord>,
    /// The errors of the riverflows other than main that failed, in order (lane 284: the run went on; stderr shows them).
    failures: Vec<String>,
    /// The functions the C backend runs as state machines (`cgen::state_machine_fns`). Retained on `Sched`
    /// while `B-2298` unwinds plain frames too (`unwind_failed`).
    #[allow(dead_code)]
    sm_fns: HashSet<String>,
    /// Task ids whose last join handle has been dropped without joining (B-2220).
    detached_handles: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
    /// Runtime context stack, cancel table, drain controller, and syncx state (shared with `mir_exec`).
    ctx_rt: CtxRuntime,
    syncx: SyncxState,
    select_rng: Rng,
    unseeded_ns: i128,
}

#[derive(Default)]
struct CtxRuntime {
    stacks: Vec<Vec<(i64, i64, i64)>>,
    cancels: Vec<CancelSlot>,
    next_scope_serial: i64,
    drain_installed: bool,
    drain_state: i64,
    drain_sig: i64,
    drain_grace_ms: i64,
    drain_dl_ns: i64,
    drain_accept_tok: i64,
    drain_inflight_tok: i64,
    drain_wait_chan: Option<usize>,
    drain_sim_trig: Vec<(u64, i64)>,
}

#[derive(Default, Clone)]
struct CancelSlot {
    parent: i64,
    fired: bool,
    valid: bool,
}

#[derive(Default)]
struct SyncxState {
    mutexes: Vec<SyncxMutex>,
    watches: Vec<SyncxWatch>,
    watch_subs: Vec<i64>,
    oneshots: Vec<SyncxOneshot>,
    onces: Vec<SyncxOnce>,
    bcasts: Vec<SyncxBcast>,
    bcast_subs: Vec<(usize, i64)>,
    pools: Vec<SyncxPool>,
    sfs: Vec<SyncxSf>,
    egs: Vec<SyncxEg>,
    released_tokens: HashSet<i64>,
    next_token: i64,
}

struct SyncxMutex {
    val: Option<Value>,
    wait_chan: Option<usize>,
    locked_token: Option<i64>,
}

struct SyncxWatch {
    val: Value,
    seq: i64,
    wait_chan: Option<usize>,
}

struct SyncxOneshot {
    val: Option<Value>,
    closed: bool,
    rx_closed: bool,
    wait_chan: Option<usize>,
}

struct SyncxOnce {
    val: Option<Value>,
    in_flight: Option<i64>,
    wait_chan: Option<usize>,
}

struct SyncxBcast {
    cap: usize,
    head: i64,
    tail: i64,
    buf: VecDeque<(i64, Value)>,
    closed: bool,
    wait_chan: Option<usize>,
}

struct SyncxPool {
    max: usize,
    in_use: usize,
    idle: VecDeque<Value>,
    wait_chan: Option<usize>,
    clean_on_unwind: bool,
}

#[derive(Default)]
struct SyncxSf {
    max_flights: usize,
    int_map: HashMap<i64, usize>,
    bytes_map: HashMap<Vec<u8>, usize>,
    flights: Vec<SyncxSfFlight>,
    active_tokens: HashMap<i64, usize>,
}

struct SyncxSfFlight {
    in_map: bool,
    resolved: bool,
    is_bytes: bool,
    k_int: i64,
    k_bytes: Vec<u8>,
    waiters: Vec<usize>,
}

struct SyncxEg {
    ctx: Value,
    cancel_h: i64,
    limit: usize,
    active: usize,
    sem_chan: Option<usize>,
    wait_chan: Option<usize>,
    first_err: Option<Value>,
}

/// One unit result reported by `__unit` (lane 144 R3): the test runner's typed channel, not the trace text. `values` are
/// (label, quoted text) pairs: a Str value is quoted with the escapes of `quote_text`, any other value keeps its print form.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UnitRecord {
    pub kind: String,
    pub name: String,
    pub status: String,
    pub line: usize,
    pub values: Vec<(String, String)>,
}

/// The text of a Str value as a unit reports it (lane 144 R3): `"` and `\`, `\0`, `\n`, `\r`, `\t`, and hex/unicode
/// escapes for any other control character; the C engine's `rt_unit_qstr` or the runner normalises the bytes the same way.
pub fn quote_text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Result of one run. `trace` is the scheduling and print log, one line per event.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutput {
    pub trace: Vec<String>,
    /// The unit results `__unit` reported, in order (the test runner's typed channel, lane 144 R3).
    pub units: Vec<UnitRecord>,
    pub error: Option<String>,
    /// The errors of the riverflows other than main that failed while the run went on (lane 284), in order.
    pub failures: Vec<String>,
    /// The status of `exit(code)`, if the program called it (DECISIONS.md 25.4).
    pub exit_status: Option<i64>,
    /// Operations executed: one per AST bytecode op, or the ticks of the MIR instructions (lane 017).
    pub ops: u64,
    /// The run passed its deadline (`run_unit_until`) and was stopped; `error` then names the timeout.
    pub timed_out: bool,
}

/// Store `value` in the field at `path` below `root` (R-OWN-1). False when a step is not a struct field.
fn set_path(root: &mut Value, path: &[String], value: Value) -> bool {
    match path.split_first() {
        None => false,
        Some((field, rest)) => match root {
            Value::Record(_, fs) => match fs.iter_mut().find(|(k, _)| k == field) {
                Some(entry) if rest.is_empty() => {
                    entry.1 = value;
                    true
                }
                Some(entry) => set_path(&mut entry.1, rest, value),
                None => false,
            },
            _ => false,
        },
    }
}

pub(crate) fn mut_field_path<'a>(mut root: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    for field in path {
        root = match root {
            Value::Record(_, fs) => &mut fs.iter_mut().find(|(k, _)| k == field)?.1,
            _ => return None,
        };
    }
    Some(root)
}

fn top(frames: &mut [Frame]) -> &mut Frame {
    frames.last_mut().expect("a running riverflow has a frame")
}

fn pop(f: &mut Frame) -> Value {
    f.stack.pop().expect("operand stack underflow")
}

fn take_args(f: &mut Frame, n: usize) -> Vec<Value> {
    let at = f.stack.len() - n;
    f.stack.split_off(at)
}

pub(super) fn val_flags(v: &Value) -> u8 {
    match v {
        Value::Variant(_, _, tv) | Value::Vec(tv) => tv.flags,
        Value::Record(_, fs) => {
            let mut f = if serial_of(fs) != 0 { FLAG_SERIAL } else { 0 };
            for (_, fv) in fs {
                f |= val_flags(fv);
            }
            f
        }
        Value::Ok(p) | Value::Err(p) | Value::VarArg(_, p) => val_flags(p),
        Value::Handle(_) => FLAG_HANDLE,
        Value::Bytes(_) | Value::Arena(_) => FLAG_BYTES,
        _ => 0,
    }
}

/// Whether a value is a resource, or a `Result` that holds one (lane 038): such a value is owned once and unwound once.
pub(super) fn holds_serial(v: &Value) -> bool {
    match v {
        Value::Record(_, fs) => serial_of(fs) != 0 || fs.iter().any(|(_, fv)| holds_serial(fv)),
        Value::Ok(p) | Value::Err(p) => holds_serial(p),
        Value::Variant(_, _, tv) | Value::Vec(tv) => tv.flags & FLAG_SERIAL != 0,
        _ => false,
    }
}

pub(super) fn holds_handle(v: &Value) -> bool {
    match v {
        Value::Handle(_) => true,
        Value::Record(_, fs) => fs.iter().any(|(_, fv)| holds_handle(fv)),
        Value::Ok(p) | Value::Err(p) => holds_handle(p),
        Value::Variant(_, _, tv) | Value::Vec(tv) => tv.flags & FLAG_HANDLE != 0,
        _ => false,
    }
}

/// The resource records in a value, at any depth of `Ok`, `Err`, variants, structs, or vectors.
fn records_in<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Record(_, fs) => {
            if serial_of(fs) != 0 {
                out.push(v);
            } else {
                for (_, fv) in fs {
                    records_in(fv, out);
                }
            }
        }
        Value::Ok(p) | Value::Err(p) => records_in(p, out),
        Value::Variant(_, _, tv) | Value::Vec(tv) => {
            if tv.flags & FLAG_SERIAL != 0 {
                tv.vals.iter().for_each(|p| records_in(p, out));
            }
        }
        _ => {}
    }
}

/// The serial of a resource value, or 0 for a value that is not one.
fn serial_of(fields: &[(String, Value)]) -> i64 {
    fields
        .iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            (SERIAL, Value::Int(n)) => Some(*n as i64),
            _ => None,
        })
        .unwrap_or(0)
}

impl Sched {
    fn log(&mut self, msg: String) {
        self.step += 1;
        let line = format!("step {}: {}", self.step, msg);
        self.trace.push(line);
    }

    /// Cancelled, and not yet unwinding: the riverflow must unwind at its next checkpoint, even if
    /// it is blocked (R-CAN-1).
    fn forced(&self, i: usize) -> bool {
        let t = &self.tasks[i];
        t.cancelled && t.unwinding.is_none() && t.status != Status::Done
    }

    fn runnable(&self, i: usize) -> bool {
        if self.forced(i) {
            return true;
        }
        match &self.tasks[i].status {
            Status::Ready => true,
            Status::Waiting(Wait::Send(c)) => self.has_room(*c),
            Status::Waiting(Wait::Recv(c)) => self.front_visible(*c),
            Status::Waiting(Wait::Join(t)) => self.tasks[*t].status == Status::Done,
            Status::Waiting(Wait::Race(ids)) => ids.iter().any(|t| self.tasks[*t].status == Status::Done),
            Status::Waiting(Wait::AllDone(ids)) => ids.iter().all(|t| self.tasks[*t].status == Status::Done),
            Status::Waiting(Wait::Select { recv_chans, send_chans, ctx_cancels, wake_tick, wake_ns }) => {
                let tick_hit = match (self.sim.as_ref(), wake_tick, wake_ns) {
                    (Some(sim), Some(wt), _) => sim.tick >= *wt,
                    (None, _, Some(wn)) => self.unseeded_ns >= *wn,
                    _ => false,
                };
                tick_hit
                    || self.tasks[i].select_cancel_fired
                    || recv_chans.iter().any(|c| self.front_visible(*c))
                    || send_chans.iter().any(|c| self.has_room(*c) || self.chans[*c].policy != Policy::Block)
                    || ctx_cancels.iter().any(|h| *h > 0 && self.ctx_cancel_is_fired(*h))
            }
            Status::Done => false,
        }
    }

    /// Run the front of the ready queue (FIFO, B4: DECISIONS round 96). If it is empty and some riverflows are
    /// unfinished, halt with a deadlock error.
    fn dispatch(&mut self, from: usize) {
        if self.sim.is_some() {
            return self.dispatch_seeded();
        }
        let _ = from;
        self.fire_pending_drain_signals(0);
        while let Some(i) = self.ready.pop_front() {
            self.tasks[i].queued = false;
            if self.tasks[i].status == Status::Done {
                continue;
            }
            self.woken_for = None;
            if let Status::Waiting(Wait::Send(c)) = self.tasks[i].status {
                self.woken_for = Some(c); // a sender woken by a receive is dispatched while it waits: its claim ends here
            }
            if let Status::Waiting(_) = self.tasks[i].status {
                self.tasks[i].status = Status::Ready;
            }
            self.current = i;
            self.log(format!("riverflow {} runs", i));
            return;
        }
        if self.tasks.iter().all(|t| t.status == Status::Done) {
            return;
        }
        let next_ns = self
            .tasks
            .iter()
            .filter_map(|t| match &t.status {
                Status::Waiting(Wait::Select { wake_ns: Some(wn), .. }) => Some(*wn),
                _ => None,
            })
            .min();
        if let Some(wn) = next_ns {
            if wn > self.unseeded_ns {
                self.unseeded_ns = wn;
            }
            let ready_ids: Vec<usize> = (0..self.tasks.len()).filter(|&i| self.runnable(i)).collect();
            for i in ready_ids {
                self.enqueue(i);
            }
            if let Some(i) = self.ready.pop_front() {
                self.tasks[i].queued = false;
                if let Status::Waiting(_) = self.tasks[i].status {
                    self.tasks[i].status = Status::Ready;
                }
                self.current = i;
                self.log(format!("riverflow {} runs", i));
                return;
            }
        }
        let next_drain = self.ctx_rt.drain_sim_trig.iter().map(|&(at, _)| at).min();
        if let Some(at) = next_drain {
            if at > self.step {
                self.step = at;
            }
            self.fire_pending_drain_signals(0);
            if let Some(i) = self.ready.pop_front() {
                self.tasks[i].queued = false;
                if let Status::Waiting(_) = self.tasks[i].status {
                    self.tasks[i].status = Status::Ready;
                }
                self.current = i;
                self.log(format!("riverflow {} runs", i));
                return;
            }
        }
        self.error = Some("deadlock: every unfinished riverflow is blocked".to_string());
        self.log("deadlock: every unfinished riverflow is blocked; halting".to_string());
        self.halted = true;
    }

    /// Append `i` to the ready queue unless it is queued, done or the run is seeded.
    fn enqueue(&mut self, i: usize) {
        if self.sim.is_some() || self.tasks[i].queued || self.tasks[i].status == Status::Done {
            return;
        }
        self.tasks[i].queued = true;
        self.ready.push_back(i);
    }

    /// A message was queued (`recv` true) or taken (false) on channel `c`: the riverflows blocked on it become
    /// ready, in the order they blocked.
    fn wake_chan(&mut self, c: usize, recv: bool) {
        if self.sim.is_some() {
            return;
        }
        let mut ws: Vec<(u64, usize)> = Vec::new();
        for (i, t) in self.tasks.iter().enumerate() {
            let hit = match &t.status {
                Status::Waiting(Wait::Recv(x)) => recv && *x == c,
                // Lane 470 (B-838): a woken sender (queued, holding its claim) is not on the list any more.
                Status::Waiting(Wait::Send(x)) => !recv && *x == c && !t.queued,
                Status::Waiting(Wait::Select { recv_chans, send_chans, .. }) => {
                    (recv && recv_chans.contains(&c)) || (!recv && send_chans.contains(&c))
                }
                _ => false,
            };
            if hit {
                ws.push((t.wait_seq, i));
            }
        }
        ws.sort();
        if recv {
            for (_, i) in ws {
                self.enqueue(i);
            }
        } else {
            for (_, i) in ws {
                if matches!(self.tasks[i].status, Status::Waiting(Wait::Select { .. })) {
                    self.enqueue(i);
                } else {
                    self.enqueue(i);
                    break;
                }
            }
        }
    }

    /// Lane 470 (B-838, D3): the room of channel `c` must not exceed the claims of the woken senders that have not run; when it does, the
    /// head of the sender order is woken. Idempotent, so every way a woken sender leaves without sending calls it once (the C runtime's
    /// `rt_slot_hand_on`).
    fn hand_on(&mut self, c: usize) {
        if self.sim.is_some() {
            return;
        }
        let room = self.chans[c].cap.saturating_sub(self.chans[c].buf.len());
        let claims = self.tasks.iter().filter(|t| t.queued && matches!(t.status, Status::Waiting(Wait::Send(x)) if x == c)).count();
        if room > claims {
            self.wake_chan(c, false);
        }
    }

    /// The running riverflow gave up (an abandoned on_unwind, a finish) in a slice it was woken for a send in.
    pub(crate) fn hand_on_woken(&mut self) {
        if let Some(c) = self.woken_for {
            self.hand_on(c);
        }
    }

    /// A riverflow finished: joiners, races and cancel-waits that are now satisfied become ready, by id.
    fn wake_done(&mut self) {
        if self.sim.is_some() {
            return;
        }
        for i in 0..self.tasks.len() {
            if matches!(self.tasks[i].status, Status::Waiting(Wait::Join(_) | Wait::Race(_) | Wait::AllDone(_))) && self.runnable(i) {
                self.enqueue(i);
            }
        }
    }

    /// `t` was cancelled: a blocked riverflow must run to unwind (R-CAN-1).
    fn wake_cancelled(&mut self, t: usize) {
        if matches!(self.tasks[t].status, Status::Waiting(_)) && self.forced(t) {
            let send = match self.tasks[t].status {
                Status::Waiting(Wait::Send(c)) => Some(c),
                _ => None,
            };
            let woken = self.tasks[t].queued; // queued while it waits to send: woken by a receive, holding a claim on a free slot
            self.enqueue(t);
            // Lane 470 (B-838): the sender is Ready from here (a second cancel finds it forced no more and does nothing), so a woken one
            // no longer holds a claim: it will unwind without sending and the slot goes on, once.
            if let Some(c) = send {
                self.tasks[t].status = Status::Ready;
                if woken {
                    self.hand_on(c);
                }
            }
        }
    }

    /// Seeded dispatch: pick uniformly among the runnable riverflows. When none can run but a message
    /// is still in flight, the logical clock advances to its visible tick.
    fn dispatch_seeded(&mut self) {
        loop {
            self.fire_pending_drain_signals(0);
            let n = self.tasks.len();
            let ready: Vec<usize> = (0..n).filter(|&i| self.runnable(i)).collect();
            if !ready.is_empty() {
                let sim = self.sim.as_mut().expect("seeded dispatch");
                let i = if ready.len() == 1 { ready[0] } else { ready[sim.rng.below(ready.len() as u64) as usize] };
                sim.tick += 1;
                if let Status::Waiting(_) = self.tasks[i].status {
                    self.tasks[i].status = Status::Ready;
                }
                self.fire_pending_drain_signals(i);
                self.current = i;
                self.log(format!("riverflow {} runs", i));
                return;
            }
            if self.tasks.iter().all(|t| t.status == Status::Done) {
                return;
            }
            let now = self.sim.as_ref().map_or(0, |s| s.tick);
            let next_chan = self
                .chans
                .iter()
                .filter_map(|c| c.buf.front().map(|(_, at)| *at))
                .filter(|&at| at > now)
                .min();
            let next_timer = self
                .tasks
                .iter()
                .filter_map(|t| match &t.status {
                    Status::Waiting(Wait::Select { wake_tick: Some(wt), .. }) if *wt > now => Some(*wt),
                    _ => None,
                })
                .min();
            let next_drain = self
                .ctx_rt
                .drain_sim_trig
                .iter()
                .filter(|&&(at, _)| at > now)
                .map(|&(at, _)| at)
                .min();
            let next = [next_chan, next_timer, next_drain].into_iter().flatten().min();
            match next {
                Some(at) => {
                    self.sim.as_mut().expect("seeded dispatch").tick = at;
                    self.log(format!("clock advances to tick {}", at));
                }
                None => {
                    self.error = Some("deadlock: every unfinished riverflow is blocked".to_string());
                    self.log("deadlock: every unfinished riverflow is blocked; halting".to_string());
                    self.halted = true;
                    return;
                }
            }
        }
    }

    /// Block `me` on `w` and hand the turn to the next runnable riverflow.
    fn suspend_on(&mut self, me: usize, w: Wait) {
        let what = match &w {
            Wait::Send(c) => format!("blocks on send to channel {}", c),
            Wait::Recv(c) => format!("blocks on recv from channel {}", c),
            Wait::Join(t) => format!("blocks on join of riverflow {}", t),
            Wait::Race(ids) => format!("blocks in race over riverflows {:?}", ids),
            Wait::AllDone(ids) => format!("waits for cancelled riverflows {:?}", ids),
            Wait::Select { .. } => "blocks on select".to_string(),
        };
        // Lane 470 (B-838, D2): a sender that blocks again on the channel it was woken for, in the slice it was woken in, takes the head.
        let front = matches!(&w, Wait::Send(c) if self.woken_for == Some(*c));
        self.tasks[me].status = Status::Waiting(w);
        if front {
            self.front_ctr -= 1;
            self.tasks[me].wait_seq = self.front_ctr;
        } else {
            self.wait_ctr += 1;
            self.tasks[me].wait_seq = self.wait_ctr;
        }
        self.log(format!("riverflow {} {}", me, what));
        self.dispatch(me);
    }

    fn has_room(&self, c: usize) -> bool {
        self.chans[c].buf.len() < self.chans[c].cap
    }

    /// The depth rule (DECISIONS 116.289): a memory bound in levels, shared by both engines. 128 bytes a level is a charge,
    /// not C's frame size. Returns the depth of the new frame.
    fn depth_of(&self, frames: &[Frame], callee: &str, entry: Entry) -> Result<usize, String> {
        let below = frames.last().map_or(0, |f| f.depth);
        match entry {
            Entry::Tail => Ok(below),
            Entry::Unwind => Ok(below + 1),
            Entry::Plain if below + 1 > self.max_depth => {
                Err(format!("recursion too deep in `{}` (stack exhausted; CAIMAN_STACK_MB raises it)", callee))
            }
            Entry::Plain => Ok(below + 1),
        }
    }

    /// Push a frame for user function `name`. Fails like a call would.
    fn enter(&self, frames: &mut Vec<Frame>, name: &str, args: Vec<Value>, entry: Entry) -> Result<(), String> {
        let depth = self.depth_of(frames, name, entry)?;
        if let Some(flat) = &self.mir {
            return mir_exec::enter(flat, frames, name, args, depth);
        }
        let func = match self.fn_index.get(name) {
            Some(i) => *i,
            None => return Err(format!("unknown function `{}`", name)),
        };
        let code = &self.code[func];
        if code.nparams != args.len() {
            return Err(format!(
                "`{}` takes {} argument(s), got {}",
                name,
                code.nparams,
                args.len()
            ));
        }
        let mut var_back = Vec::new();
        let mut env: Vec<Value> = Vec::with_capacity(code.nslots);
        for (i, a) in args.into_iter().enumerate() {
            match a {
                Value::VarArg(caller_env, v) => {
                    var_back.push((i, caller_env));
                    env.push(*v);
                }
                other => env.push(other),
            }
        }
        env.resize(code.nslots, Value::Unit);
        frames.push(Frame { func, pc: 0, env, stack: Vec::new(), tries: Vec::new(), loops: Vec::new(), var_back, owed: 0, arenas: Vec::new(), depth, withs: Vec::new() });
        Ok(())
    }

    /// Start riverflow `name` as a child of `me`; returns its id.
    fn spawn(&mut self, me: usize, name: &str, args: Vec<Value>) -> usize {
        let id = self.tasks.len();
        self.tasks.push(new_task(name, Some(args)));
        self.enqueue(id);
        self.draw_skew();
        self.log(format!("riverflow {} spawns riverflow {} ({})", me, id, name));
        id
    }

    pub(super) fn spawn_handle(&self, id: usize) -> Value {
        Value::Handle(HandleRef {
            id,
            _drop: std::rc::Rc::new(DetachOnDrop {
                id,
                queue: std::rc::Rc::clone(&self.detached_handles),
            }),
        })
    }

    pub(super) fn drain_detached(&mut self, me: usize) {
        if self.detached_handles.borrow().is_empty() {
            return;
        }
        let ids: Vec<usize> = self.detached_handles.borrow_mut().drain(..).collect();
        for id in ids {
            if self.tasks[id].detached {
                continue;
            }
            self.tasks[id].detached = true;
            if self.tasks[id].status == Status::Done && !self.tasks[id].joined {
                self.unwind_abandoned_result(me, id);
            }
        }
    }

    fn unwind_abandoned_result(&mut self, me: usize, target: usize) {
        if self.tasks[target].joined {
            self.tasks[target].result = None;
            return;
        }
        let Some(val) = self.tasks[target].result.take() else {
            return;
        };
        let mut found = Vec::new();
        records_in(&val, &mut found);
        if found.is_empty() {
            return;
        }
        let mut pending: Vec<(String, Value, Option<i64>)> = Vec::new();
        let mut seen = HashSet::new();
        for v in found {
            if let Value::Record(tn, fs) = v {
                if let Some((fname, deadline)) = self.unwinders.get(tn).cloned() {
                    let ser = serial_of(fs);
                    if ser != 0 && seen.insert(ser) {
                        pending.push((fname, v.clone(), deadline));
                    }
                }
            }
        }
        if pending.is_empty() {
            return;
        }
        let saved_frames = std::mem::take(&mut self.tasks[me].frames);
        let saved_unwinding = self.tasks[me].unwinding.take();
        let saved_status = self.tasks[me].status.clone();
        let saved_current = self.current;
        let saved_halted = self.halted;
        self.current = me;
        for (fname, v, deadline) in pending {
            if fname.is_empty() {
                self.close_value(v);
                continue;
            }
            let shown = match &v {
                Value::Record(n, _) => n.clone(),
                _ => fname.clone(),
            };
            self.log(format!("riverflow {} runs {} for {}", me, fname, shown));
            let mut uw_frames = Vec::new();
            if self.enter(&mut uw_frames, &fname, vec![v], Entry::Unwind).is_err() {
                continue;
            }
            self.tasks[me].unwinding = Some(Unwinding { queue: VecDeque::new(), budget: deadline });
            self.tasks[me].status = Status::Ready;
            self.halted = false;
            loop {
                let step = if self.mir.is_some() {
                    self.exec_mir(me, &mut uw_frames)
                } else {
                    self.exec(me, &mut uw_frames)
                };
                match step {
                    Step::Finished => break,
                    Step::Suspended | Step::Failed(_) => {
                        self.close_host_in_frames(&uw_frames);
                        self.close_frames(&mut uw_frames);
                        uw_frames.clear();
                        break;
                    }
                }
            }
            self.drain_detached(me);
            if self.timed_out {
                break;
            }
        }
        self.tasks[me].frames = saved_frames;
        self.tasks[me].unwinding = saved_unwinding;
        self.tasks[me].status = saved_status;
        self.current = saved_current;
        if !self.timed_out && self.exit_status.is_none() {
            self.halted = saved_halted;
        }
    }

    /// Give the riverflow just pushed its clock skew (seeded runs only).
    fn draw_skew(&mut self) {
        if let Some(sim) = self.sim.as_mut() {
            let k = if sim.cfg.max_skew > 0 {
                sim.rng.below(2 * sim.cfg.max_skew as u64 + 1) as i64 - sim.cfg.max_skew
            } else {
                0
            };
            sim.skew.push(k);
        }
    }

    /// The front message of channel `c` can be received now (always true outside a seeded run,
    /// where every message is visible at tick 0).
    fn front_visible(&self, c: usize) -> bool {
        let now = self.sim.as_ref().map_or(0, |s| s.tick);
        matches!(self.chans[c].buf.front(), Some((_, at)) if *at <= now)
    }

    /// Enqueue a message from `me` on channel `c`. In a seeded run the message may be dropped
    /// (fault event) or delayed.
    fn push_msg(&mut self, me: usize, c: usize, v: Value) {
        let mut at = 0;
        if let Some(sim) = self.sim.as_mut() {
            let dropped = sim.cfg.loss_permille > 0 && sim.rng.below(1000) < sim.cfg.loss_permille;
            if dropped {
                self.log(format!("fault: riverflow {} message to channel {} dropped", me, c));
                return;
            }
            let k = if sim.cfg.max_delay > 0 { sim.rng.below(sim.cfg.max_delay + 1) } else { 0 };
            at = sim.tick + k;
            if k > 0 {
                self.log(format!("fault: riverflow {} message to channel {} delayed {} tick(s)", me, c, k));
            }
        }
        self.chans[c].buf.push_back((v, at));
        self.wake_chan(c, true);
    }

    /// Advance the logical tick by one disk operation. Returns true when the power cut fires now.
    /// The first disk operation of a seeded run arms the cut at a seed-chosen tick.
    fn disk_tick(&mut self) -> bool {
        let sim = match self.sim.as_mut() {
            Some(s) => s,
            None => return false,
        };
        sim.tick += 1;
        if self.disk.crash_at.is_none() {
            let at = sim.tick + sim.rng.below(CRASH_WINDOW);
            self.disk.crash_at = Some(at);
        }
        matches!(self.disk.crash_at, Some(at) if sim.tick >= at) && !self.disk.crashed
    }

    /// The power cut (D-F): each unsynced write independently survives or is lost; with `torn`, a
    /// surviving one may persist only a prefix. Unfinished riverflows are abandoned and the run ends.
    fn crash(&mut self) {
        self.disk.crashed = true;
        let tick = self.sim.as_ref().map_or(0, |s| s.tick);
        self.log(format!("fault: power lost at tick {}", tick));
        let pending = std::mem::take(&mut self.disk.pending);
        for (i, v) in pending.into_iter().enumerate() {
            let sim = self.sim.as_mut().expect("crash only in a seeded run");
            let survives = sim.rng.below(2) == 1;
            if !survives {
                self.log(format!("fault: unsynced write {} lost", i + 1));
                continue;
            }
            let text = v.to_string();
            if sim.cfg.torn && sim.rng.below(2) == 1 {
                let keep: String = text.chars().take(text.chars().count() / 2).collect();
                self.log(format!("fault: unsynced write {} torn to {:?}", i + 1, keep));
                self.disk.durable.push(Value::Str(keep));
            } else {
                self.log(format!("fault: unsynced write {} survives", i + 1));
                self.disk.durable.push(v);
            }
        }
        let shown = self.disk.durable.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ");
        self.log(format!("disk after crash: durable [{}]", shown));
        for i in 0..self.tasks.len() {
            if self.tasks[i].status != Status::Done {
                self.tasks[i].status = Status::Done;
                self.log(format!("riverflow {} abandoned at crash", i));
            }
        }
        self.halted = true;
    }

    /// The `on_unwind` calls for a cancelled riverflow: each resource value it holds, innermost
    /// frame first, each once (by serial). The frames are then dropped (R-OWN-9).
    fn begin_unwind(&mut self, me: usize, frames: &mut Vec<Frame>) {
        self.begin_unwind_with_args(me, frames, &[]);
    }

    /// Call-entry self-cancellation (`B-2297`): also unwinds any resources already moved from `f.env`
    /// onto `f.stack` or into the pending call's `args`, in LIFO creation (`serial`) order.
    fn begin_unwind_with_args(&mut self, me: usize, frames: &mut Vec<Frame>, args: &[Value]) {
        self.begin_unwind_quiet_with_args(me, frames, args);
        self.log(format!("riverflow {} is cancelled; it unwinds", me));
    }

    /// `begin_unwind` without its trace line (lane 284: a failed riverflow's `fails:` line comes first).
    fn begin_unwind_quiet(&mut self, me: usize, frames: &mut Vec<Frame>) {
        self.begin_unwind_quiet_with_args(me, frames, &[]);
    }

    fn begin_unwind_quiet_with_args(&mut self, me: usize, frames: &mut Vec<Frame>, args: &[Value]) {
        let mut queue: Vec<(i64, String, Value, Option<i64>)> = Vec::new();
        let mut seen = HashSet::new();
        for f in frames.iter().rev() {
            for top in f.env.iter().rev() {
                let mut found = Vec::new();
                records_in(top, &mut found);
                for v in found {
                    if let Value::Record(tn, fs) = v {
                        if let Some((fname, deadline)) = self.unwinders.get(tn).cloned() {
                            let ser = serial_of(fs);
                            if seen.insert(ser) {
                                queue.push((ser, fname, v.clone(), deadline));
                            }
                        }
                    }
                }
            }
            for top in f.stack.iter().rev() {
                let mut found = Vec::new();
                records_in(top, &mut found);
                for v in found {
                    if let Value::Record(tn, fs) = v {
                        if let Some((fname, deadline)) = self.unwinders.get(tn).cloned() {
                            if fname.is_empty() {
                                let ser = serial_of(fs);
                                if seen.insert(ser) {
                                    queue.push((ser, fname, v.clone(), deadline));
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut extra: Vec<&Value> = Vec::new();
        extra.extend(args.iter().rev());
        for top in extra {
            let mut found = Vec::new();
            records_in(top, &mut found);
            for v in found {
                if let Value::Record(tn, fs) = v {
                    if let Some((fname, deadline)) = self.unwinders.get(tn).cloned() {
                        let ser = serial_of(fs);
                        if ser != 0 && seen.insert(ser) {
                            let pos = queue.iter().position(|(s, _, _, _)| *s < ser).unwrap_or(queue.len());
                            queue.insert(pos, (ser, fname, v.clone(), deadline));
                        }
                    }
                }
            }
        }
        let queue: VecDeque<(String, Value, Option<i64>)> = queue.into_iter().map(|(_, f, v, d)| (f, v, d)).collect();
        self.close_frames(frames);
        frames.clear();
        self.tasks[me].unwinding = Some(Unwinding { queue, budget: None });
        self.drain_detached(me);
    }

    /// The unwind of a failed riverflow (lane 284 F1, updated for B-2298): `begin_unwind` without its trace line,
    /// over the bindings of every frame of the failing riverflow (including plain frames, matching C's `B-2298` cleanup).
    fn unwind_failed(&mut self, me: usize, frames: &mut Vec<Frame>) {
        // The MIR engine moves a call's arguments only at the call: a binding the AST engine and C had already moved into an
        // earlier argument is still bound in the failing frame, and is not unwound either.
        if let Some(flat) = self.mir.as_ref() {
            for f in frames.iter_mut().filter(|f| f.pc > 0) {
                for l in mir_exec::moved_before(flat, f.func, f.pc - 1) {
                    f.env[l] = Value::Unit;
                }
            }
        }
        let mut kept: Vec<Frame> = Vec::new();
        for mut f in frames.drain(..) {
            // A MIR temporary (an unnamed local, such as a call argument already moved out of its binding) is not a
            // binding: the AST engine keeps it on the operand stack and C in a step local, and neither unwinds it.
            if let Some(flat) = self.mir.as_ref() {
                for (i, v) in f.env.iter_mut().enumerate() {
                    if flat.fns[f.func].names.get(i).is_some_and(|n| n.is_empty()) {
                        *v = Value::Unit;
                    }
                }
            }
            kept.push(f);
        }
        self.begin_unwind_quiet(me, &mut kept);
    }

    /// Start the next pending `on_unwind`, if any. False when none is left.
    /// Host resources (`fname.is_empty()`) are closed directly and skipped, as `rt_next_unwind` does in C.
    fn next_unwind(&mut self, me: usize, frames: &mut Vec<Frame>) -> bool {
        loop {
            let next = match self.tasks[me].unwinding.as_mut() {
                Some(u) => u.queue.pop_front(),
                None => return false,
            };
            let (fname, val, deadline) = match next {
                Some(n) => n,
                None => return false,
            };
            if fname.is_empty() {
                self.close_value(val);
                continue;
            }
            if let Some(u) = self.tasks[me].unwinding.as_mut() {
                u.budget = deadline;
            }
            let shown = match &val {
                Value::Record(n, _) => n.clone(),
                _ => fname.clone(),
            };
            self.log(format!("riverflow {} runs {} for {}", me, fname, shown));
            self.enter(frames, &fname, vec![val], Entry::Unwind).expect("on_unwind is a checked function");
            return true;
        }
    }

    /// Return `v` from the innermost frame. Below the outermost frame, the value is the riverflow's
    /// result, unless it is unwinding.
    fn pop_frame(&mut self, me: usize, frames: &mut Vec<Frame>, v: Value) {
        let mut done = frames.pop();
        if let Some(d) = done.as_ref().filter(|d| d.owed > 0) {
            // The plain call runs these after its callee returns, each only while the deadline has budget left.
            let mut run = d.owed;
            if let Some(Unwinding { budget: Some(b), .. }) = self.tasks[me].unwinding.as_mut() {
                run = run.min((*b).max(0));
                *b -= d.owed;
            }
            self.ops += run as u64;
        }
        if let Some(d) = done.as_mut() {
            close_to(&mut self.arenas, d, 0);
        }
        // A `var` parameter goes back to the caller's binding on every return, `?` included (R-VAR-3).
        if let (Some(done), Some(caller)) = (done.as_mut(), frames.last_mut()) {
            for (pi, ci) in std::mem::take(&mut done.var_back) {
                caller.env[ci] = std::mem::replace(&mut done.env[pi], Value::Unit);
            }
        }
        match frames.last_mut() {
            Some(caller) => caller.stack.push(v),
            None => {
                if self.tasks[me].unwinding.is_none() {
                    self.tasks[me].result = Some(v);
                }
            }
        }
        drop(done);
        self.drain_detached(me);
    }

    /// `close()` of a resource value (R-OWN-7): a host resource gives its handle back. The result is `Ok(())` (or the error of
    /// the `CAIMAN_CLOSE_FAIL` test hook, `close_hooks`).
    fn close_value(&mut self, v: Value) -> Value {
        if let Some(h) = host_handle(&v) {
            if let Some(slot) = self.host.handles.get_mut(h) {
                *slot = None;
            }
        }
        let name = match &v {
            Value::Record(n, _) => n.clone(),
            _ => String::new(),
        };
        if let Value::Record(_, fs) = &v {
            self.cleanup_builtin_resource(&name, fs);
        }
        if self.close_hooks.trace {
            eprintln!("close {}", name);
        }
        match &self.close_hooks.fail {
            Some((t, e)) if *t == name => Value::Err(Box::new(e.clone())),
            _ => Value::Ok(Box::new(Value::Unit)),
        }
    }

    /// Closes the resources of the open `with` blocks of `f` bound at env index `from` or above, innermost first, and drops
    /// their close results: the exit already carries an error, which is kept (R-OWN-12).
    fn close_withs(&mut self, f: &mut Frame, from: usize) {
        while let Some(at) = f.withs.last().copied().filter(|a| *a >= from) {
            f.withs.pop();
            let v = std::mem::replace(&mut f.env[at], Value::Unit);
            if holds_serial(&v) {
                self.close_value(v);
            }
        }
    }

    /// `?`, and a close error of a `with` (R-RES-2, R-OWN-12): leave with `Err(v)` to the innermost `try` block, or out of the
    /// function. The `with` blocks left on the way close their open resources first.
    fn err_exit(&mut self, me: usize, frames: &mut Vec<Frame>, v: Value) {
        let f = top(frames);
        if let Some(mark) = f.tries.pop() {
            // Inside a `try` block: `?` leaves the block, not the function.
            self.close_withs(f, mark.env);
            clear_env(&mut f.env, mark.env);
            f.stack.truncate(mark.stack);
            f.loops.truncate(mark.loops);
            close_to(&mut self.arenas, f, mark.arenas);
            f.stack.push(Value::Err(Box::new(v)));
            f.pc = mark.end;
            self.drain_detached(me);
        } else {
            self.close_withs(f, 0);
            self.pop_frame(me, frames, Value::Err(Box::new(v)));
        }
    }

    /// Closes every arena that the given frames still have open (a frame is being discarded).
    fn close_frames(&mut self, frames: &mut [Frame]) {
        for f in frames.iter_mut() {
            close_to(&mut self.arenas, f, 0);
        }
    }

    /// Closes any host resources (`File`, `Conn`, `Listener`) still live in discarded `on_unwind` frames (B-1267).
    pub(super) fn close_host_in_frames(&mut self, frames: &[Frame]) {
        let mut to_close = Vec::new();
        for f in frames.iter().rev() {
            for top in f.env.iter().rev().chain(f.stack.iter().rev()) {
                let mut found = Vec::new();
                records_in(top, &mut found);
                for v in found {
                    if let Value::Record(tn, _) = v {
                        if self.unwinders.get(tn).is_some_and(|(fname, _)| fname.is_empty()) {
                            to_close.push(v.clone());
                        }
                    }
                }
            }
        }
        for v in to_close {
            self.close_value(v);
        }
    }

    /// Charges `raw` bytes (rounded up to the allocation unit) to an arena. Over its budget, the allocation fails
    /// with the same message as the C backend (R-REG-6).
    pub(crate) fn charge(&mut self, arena: usize, raw: u64) -> Result<(), String> {
        let size = crate::layout::round(raw);
        let st = &mut self.arenas[arena];
        if let Some(b) = st.budget {
            if size > b - st.used {
                return Err(format!(
                    "arena budget exceeded (budget {} bytes, used {}, attempted {} bytes)\nhelp: raise the budget to at least {} bytes, or allocate less",
                    b,
                    st.used,
                    size,
                    st.used + size
                ));
            }
        }
        st.used += size;
        Ok(())
    }

    /// The guard (ARENA_SOUNDNESS_DESIGN.md section 4): a builtin may not read or write a Bytes buffer made in a closed arena,
    /// nor take a closed arena handle. Heap buffers carry no arena and skip the check.
    fn check_live(&self, args: &[Value]) -> Result<(), String> {
        for a in args {
            let dead = match a {
                Value::Bytes(b) => b.aid != u32::MAX && self.arenas[b.aid as usize].closed,
                Value::Arena(i) => self.arenas[*i].closed,
                _ => false,
            };
            if dead {
                return Err(ARENA_CLOSED_MSG.to_string());
            }
        }
        Ok(())
    }

    /// The guard for `==` and `!=`: like `check_live`, but it also looks inside structs, variants, results and Vecs, because a
    /// comparison reads every byte of a Bytes buffer held there.
    fn check_live_deep(&self, v: &Value) -> Result<(), String> {
        match v {
            Value::Record(_, fs) => fs.iter().try_for_each(|(_, x)| self.check_live_deep(x)),
            Value::Variant(_, _, tv) | Value::Vec(tv) => {
                if tv.flags & FLAG_BYTES != 0 {
                    tv.vals.iter().try_for_each(|x| self.check_live_deep(x))
                } else {
                    Ok(())
                }
            }
            Value::Ok(x) | Value::Err(x) => self.check_live_deep(x),
            other => self.check_live(std::slice::from_ref(other)),
        }
    }

    fn builtin(&mut self, me: usize, name: &str, args: Vec<Value>) -> Result<Builtin, String> {
        // A program's own function of a builtin's name is called instead (DECISIONS.md 70.13): no arm matches "".
        let shadowed = crate::checker::is_builtin_name(name) && self.fn_index.contains_key(name);
        if crate::checker::is_builtin_name(name) && !shadowed {
            self.guard_builtin_args(name, &args)?;
        }
        self.builtin_dispatch(me, name, shadowed, args)
    }

    /// The arena guard of a builtin call (no function of the program shadows the builtin).
    fn guard_builtin_args(&self, name: &str, args: &[Value]) -> Result<(), String> {
        if DEEP_GUARD_BUILTINS.contains(&name) {
            args.iter().try_for_each(|a| self.check_live_deep(a))
        } else if name == "__bench" {
            Ok(())
        } else {
            self.check_live(args)
        }
    }

    fn builtin_dispatch(&mut self, me: usize, name: &str, shadowed: bool, args: Vec<Value>) -> Result<Builtin, String> {
        let b = match if shadowed { "" } else { name } {
            "__bench" => Builtin::Value(Value::Unit), // lane 049: the measurement markers do nothing under the interpreter
            "__unit" => {
                // lane 144 R3: `__unit(kind, name, status, line, label, value, ...)` appends one typed record (no trace line).
                let text = |v: Option<&Value>| match v {
                    Some(Value::Str(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                let quoted = |v: &Value| match v {
                    Value::Str(s) => quote_text(s),
                    other => other.to_string(),
                };
                let line = match args.get(3) {
                    Some(Value::Int(n)) => *n as usize,
                    _ => 0,
                };
                let rest: Vec<&Value> = args.iter().skip(4).collect();
                let values = rest.chunks_exact(2).map(|p| (text(Some(p[0])), quoted(p[1]))).collect();
                self.units.push(UnitRecord { kind: text(args.first()), name: text(args.get(1)), status: text(args.get(2)), line, values });
                Builtin::Value(Value::Unit)
            }
            "print" => {
                let text = args.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ");
                self.log(format!("riverflow {} prints: {}", me, text));
                Builtin::Value(Value::Unit)
            }
            "eprint" => {
                // R-OUT-4 (lane 076, B-1272): a plain line on fd 2, no trace step and no step number.
                // Under `CAIMAN_TRACE=stderr` it stays in `trace` under `EPRINT_MARK` so `print_trace` interleaves it with
                // step lines; in every other mode it writes and flushes to stderr immediately (so infinite loops / timeouts
                // keep stderr) and ignores write errors (e.g. `/dev/full` or `EPIPE`, avoiding `eprintln!` exit 101).
                let text = args.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ");
                if std::env::var_os("CAIMAN_TRACE").is_some_and(|v| v == "stderr") {
                    self.trace.push(format!("{}{}", EPRINT_MARK, text));
                } else {
                    use std::io::Write;
                    let mut err = std::io::stderr().lock();
                    let _ = writeln!(err, "{}", text);
                    let _ = err.flush();
                }
                Builtin::Value(Value::Unit)
            }
            "raw_line" => {
                // R-OUT-1: a bare stdout line, no trace step.
                match &args[0] {
                    // Kept in the trace (unnumbered) so it stays in program order with the step lines (96.3).
                    Value::Bytes(b) => self.trace.push(String::from_utf8_lossy(&b.data[..]).into_owned()),
                    other => return Err(format!("`raw_line` expects Bytes, got {}", other)),
                }
                Builtin::Value(Value::Unit)
            }
            "log" => {
                // A log sink (R-SND-6); the subset writes it to the trace, like print.
                let text = args.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ");
                self.log(format!("riverflow {} logs: {}", me, text));
                Builtin::Value(Value::Unit)
            }
            "channel" => {
                if args.len() != 2 {
                    return Err(format!("`channel` takes 2 argument(s), got {}", args.len()));
                }
                let cap = want_int(name, &args[..1], 1)?;
                if cap < 1 {
                    return Err("channel capacity must be at least 1".to_string());
                }
                let policy = match &args[1] {
                    Value::Str(p) => {
                        Policy::from_name(p).ok_or_else(|| format!("unknown overflow policy `{}`", p))?
                    }
                    other => return Err(format!("`channel` expects a policy name, got {}", other)),
                };
                self.chans.push(Chan { cap: cap as usize, buf: VecDeque::new(), policy });
                Builtin::Value(Value::Chan(self.chans.len() - 1))
            }
            // Lane 351 (DECISIONS 117.351 D2): `__cls_audit_send` is `send` except that it never drops: on a full DropNewest or
            // DropOldest channel it answers Err(Full) and queues and drops nothing, as a full Fail channel does.
            "send" | "__cls_audit_send" => {
                want_arity(name, &args, 2)?;
                let c = match &args[0] {
                    Value::Chan(c) => *c,
                    other => return Err(format!("`{}` expects a channel first, got {}", name, other)),
                };
                // `send` returns a Result (R-CHN-5 as written, DECISIONS.md 19.6): Ok(()) when the
                // value is queued or dropped by policy, Err(Full) under Fail (R-CHN-4, 19.7).
                let sent = Value::Ok(Box::new(Value::Unit));
                if self.has_room(c) {
                    let v = args[1].clone();
                    self.push_msg(me, c, v);
                    Builtin::Value(sent)
                } else {
                    match self.chans[c].policy {
                        Policy::Block => {
                            self.suspend_on(me, Wait::Send(c));
                            Builtin::Block(args)
                        }
                        Policy::DropNewest | Policy::DropOldest if name == "__cls_audit_send" => {
                            self.log(format!("riverflow {} gets Err(Full) from full channel {}", me, c));
                            Builtin::Value(Value::Err(Box::new(full_error())))
                        }
                        Policy::DropNewest => {
                            self.log(format!("riverflow {} drops the new value on full channel {}", me, c));
                            Builtin::Value(sent)
                        }
                        Policy::DropOldest => {
                            self.chans[c].buf.pop_front();
                            self.wake_chan(c, false);
                            let v = args[1].clone();
                            self.push_msg(me, c, v);
                            self.log(format!("riverflow {} drops the oldest value on full channel {}", me, c));
                            Builtin::Value(sent)
                        }
                        Policy::Fail => {
                            self.log(format!("riverflow {} gets Err(Full) from full channel {}", me, c));
                            Builtin::Value(Value::Err(Box::new(full_error())))
                        }
                    }
                }
            }
            "recv" => {
                let c = want_chan(name, &args)?;
                if self.front_visible(c) {
                    let (v, _) = self.chans[c].buf.pop_front().expect("a visible message");
                    self.wake_chan(c, false);
                    Builtin::Value(v)
                } else {
                    self.suspend_on(me, Wait::Recv(c));
                    Builtin::Block(args)
                }
            }
            "try_recv" => {
                // Lane 135 N3: the receive that never waits; None when no message is visible yet.
                let c = want_chan(name, &args)?;
                if self.front_visible(c) {
                    let (v, _) = self.chans[c].buf.pop_front().expect("a visible message");
                    self.wake_chan(c, false);
                    Builtin::Value(Value::variant("Option", "Some", vec![v]))
                } else {
                    Builtin::Value(Value::variant("Option", "None", Vec::new()))
                }
            }
            "yield" => {
                want_arity(name, &args, 0)?;
                self.log(format!("riverflow {} yields", me));
                self.enqueue(me);
                self.dispatch(me);
                Builtin::Yield
            }
            "cancel" => {
                // R-CAN-1: a signal. It takes effect at the target's next cancellation point.
                want_arity(name, &args, 1)?;
                match &args[0] {
                    Value::Handle(h) => {
                        let t = h.id;
                        if self.tasks[t].status != Status::Done {
                            self.tasks[t].cancelled = true;
                            self.wake_cancelled(t);
                            self.log(format!("riverflow {} cancels riverflow {}", me, t));
                        }
                    }
                    other => return Err(format!("`cancel` expects a riverflow handle, got {}", other)),
                }
                drop(args);
                self.drain_detached(me);
                Builtin::Value(Value::Unit)
            }
            "race" => return self.race(me, args),
            "net_call" => {
                // Stub: the Net effect is checked statically, but no network is touched.
                let addr = want_str(name, &args)?;
                Builtin::Value(Value::Ok(Box::new(Value::Str(format!("stub response from {}", addr)))))
            }
            "now" => {
                want_arity(name, &args, 0)?;
                match self.sim.as_ref() {
                    // Seeded run (D-E): the logical tick plus this riverflow's clock skew.
                    Some(sim) => {
                        let skew = sim.skew.get(me).copied().unwrap_or(0);
                        Builtin::Value(Value::Int((sim.tick as i64 + skew).max(0) as i128))
                    }
                    // Logical stand-in for a clock: the scheduler step count. Not a wall clock.
                    None => Builtin::Value(Value::Int(self.step as i128)),
                }
            }
            // Lane 078 (DECISIONS 103.76 AD1, AD3): real clocks apart from `now()`. A seeded run reads a virtual time whose
            // start comes from the seed (no draw from the run's generator, so existing seeded schedules keep their bytes) and
            // that advances one millisecond per logical tick; an unseeded run reads the host.
            "wall_clock_ms" | "monotonic_ms" => {
                want_arity(name, &args, 0)?;
                let wall = name == "wall_clock_ms";
                // Lane 081 (AD3): under the test clock both clocks are the seed's start (seed 0 without one) plus the advance, still
                // between advances and independent of the ticks and the host, as `rt_tc_read` in the C runtime.
                if test_clock_on() {
                    let seed = self.sim.as_ref().map_or(0, |s| s.cfg.seed);
                    return Ok(Builtin::Value(Value::Int(virtual_clock_start(seed, wall) + self.tc_off)));
                }
                let ms: i128 = match self.sim.as_ref() {
                    Some(sim) => virtual_clock_start(sim.cfg.seed, wall) + sim.tick as i128,
                    None if wall => std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as i128),
                    None => {
                        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                        START.get_or_init(std::time::Instant::now).elapsed().as_millis() as i128
                    }
                };
                Builtin::Value(Value::Int(ms))
            }
            // Lane 081 (AD3): moves both test clocks by `ms`; the C runtime's `rt_tc_advance` has the same limits and message.
            "test_clock_advance" => {
                want_arity(name, &args, 1)?;
                if !test_clock_on() {
                    return Err("`test_clock_advance` needs a run made with --test-clock or CAIMAN_TEST_CLOCK=1".to_string());
                }
                let ms = int_of(name, &args[0])?;
                const TOTAL_MAX: i128 = 4_503_599_627_370_496;
                if ms < 0 || ms > TOTAL_MAX - self.tc_off {
                    return Err("test_clock_advance: ms must be at least 0 and the total at most 4503599627370496".to_string());
                }
                self.tc_off += ms;
                Builtin::Value(Value::Unit)
            }
            "_par_threads" => {
                want_arity(name, &args, 0)?;
                let n = std::env::var("CAIMAN_PAR_THREADS")
                    .ok()
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|&v| v >= 1)
                    .unwrap_or(4);
                Builtin::Value(Value::Int(n as i128))
            }
            // Lane 373 (B-1053): the interpreter keeps no counters, so every index of the record reads 0 and any other -1.
            "runtime_stat" => {
                want_arity(name, &args, 1)?;
                let i = int_of(name, &args[0])?;
                Builtin::Value(Value::Int(if (0..34).contains(&i) { 0 } else { -1 }))
            }
            "disk_write" => {
                want_arity(name, &args, 1)?;
                if self.disk.crashed {
                    return Ok(Builtin::Crash);
                }
                if self.disk_tick() {
                    self.crash();
                    return Ok(Builtin::Crash);
                }
                self.log(format!("riverflow {} writes {} to disk (unsynced)", me, args[0]));
                self.disk.pending.push(args[0].clone());
                Builtin::Value(Value::Unit)
            }
            "disk_sync" => {
                want_arity(name, &args, 0)?;
                if self.disk.crashed {
                    return Ok(Builtin::Crash);
                }
                if self.disk_tick() {
                    self.crash();
                    return Ok(Builtin::Crash);
                }
                let synced = std::mem::take(&mut self.disk.pending);
                self.disk.durable.extend(synced);
                let shown = self.disk.durable.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ");
                self.log(format!("riverflow {} syncs the disk: durable [{}]", me, shown));
                Builtin::Value(Value::Unit)
            }
            // R-OWN-6: `own(x)` changes a borrow to an owned value; at run time the value is unchanged.
            "own" => Builtin::Value(want_one(name, args)?),
            // Lane 342 (D1): the Classified wrapper is erased, so wrapping and the raw unwrap leave the value unchanged.
            "classify" | "__cls_unwrap" => Builtin::Value(want_one(name, args)?),
            // The boundary where untyped input enters: its text is the Raw value (R-DER-7).
            "raw_input" => Builtin::Value(want_one(name, args)?),
            "bytes_new_in" => {
                // R-REG-6: the buffer is charged to its arena before it is made; the range is checked first.
                let a = match &args[0] {
                    Value::Arena(a) => *a,
                    other => return Err(format!("`bytes_new_in` expects an arena, got {}", other)),
                };
                let n = match &args[1] {
                    Value::Int(n) => *n,
                    other => return Err(format!("`bytes_new_in` expects an Int size, got {}", other)),
                };
                if !(0..=BYTES_MAX).contains(&n) {
                    return Err("bytes size out of range".to_string());
                }
                self.charge(a, crate::layout::TEXT_HEADER + n as u64)?;
                match bytes_value("bytes_new", &args[1..])? {
                    Value::Bytes(mut b) => {
                        b.arena = true;
                        b.aid = a as u32;
                        Builtin::Value(Value::Bytes(b))
                    }
                    other => Builtin::Value(other),
                }
            }
            "__arvec_new_in" => {
                let a = match &args[0] {
                    Value::Arena(a) => *a,
                    other => return Err(format!("`__arvec_new_in` expects an arena, got {}", other)),
                };
                self.charge(a, 0)?;
                Builtin::Value(Value::Vec(std::rc::Rc::new(TaggedVals::empty())))
            }
            "__arvec_charge" => {
                let a = match &args[0] {
                    Value::Arena(a) => *a,
                    other => return Err(format!("`__arvec_charge` expects an arena, got {}", other)),
                };
                let n = match &args[1] {
                    Value::Int(n) => *n,
                    other => return Err(format!("`__arvec_charge` expects an Int size, got {}", other)),
                };
                self.charge(a, n.max(0) as u64)?;
                Builtin::Value(Value::Unit)
            }
            "__arvec_fill_in" => {
                let a = match &args[0] {
                    Value::Arena(a) => *a,
                    other => return Err(format!("`__arvec_fill_in` expects an arena, got {}", other)),
                };
                let n = int_of_vec("__arvec_fill_in", &args[1])?;
                if !(0..=VEC_MAX).contains(&n) {
                    return Err("vec size out of range".to_string());
                }
                let raw = if n > 0 { (n as u64) * arvec_elem_bytes(&args[2]) } else { 0 };
                self.charge(a, raw)?;
                Builtin::Value(vec_value("vec_fill", &args[1..])?)
            }
            "slice" if matches!(args.first(), Some(Value::Vec(_))) => Builtin::Value(vec_slice(&args)?),
            n if crate::checker::is_vec_builtin(n) => Builtin::Value(vec_value(n, &args)?),
            n if crate::checker::is_bytes_builtin(n) => Builtin::Value(bytes_value(n, &args)?),
        // A program's own function of the same name is called instead (see checker::is_conversion).
        "parse_int" if !self.fn_index.contains_key(name) => Builtin::Value(parse_int_value(&want_str(name, &args)?)),
        "int_str" if !self.fn_index.contains_key(name) => {
            Builtin::Value(Value::Str(int_of(name, &args[0])?.to_string()))
        }
        "len" if !self.fn_index.contains_key(name) => Builtin::Value(Value::Int(want_str(name, &args)?.len() as i128)),
        "parse_float" if !self.fn_index.contains_key(name) => Builtin::Value(parse_float_value(&want_str(name, &args)?)),
        "float" | "to_int" | "floor" | "ceil" | "round" | "sqrt" | "abs" | "float_bits" | "float_from_bits" if !self.fn_index.contains_key(name) => {
            Builtin::Value(float_builtin(name, &args[0])?)
        }
            n if crate::checker::is_host_builtin(n) => return self.host_builtin(me, n, args),
            "Ok" => Builtin::Value(Value::Ok(Box::new(want_one(name, args)?))),
            "Err" => Builtin::Value(Value::Err(Box::new(want_one(name, args)?))),
            "Some" => Builtin::Value(Value::variant("Option", "Some", vec![want_one(name, args)?])),
            "None" => Builtin::Value(Value::variant("Option", "None", Vec::new())),
            n if n.starts_with("__rt_ctx_") || n.starts_with("__rt_drain_") || n.starts_with("__syncx_") => {
                return self.exec_runtime_syncx_builtin(me, n, args);
            }
            _ => Builtin::User(args),
        };
        Ok(b)
    }

    /// `race(f, g, ...)` (R-SCP-2). The first call starts the branches and waits. Later calls (the
    /// call is retried on each resume) take the first branch to finish, cancel the rest, wait for
    /// them to end, and return the winner's result.
    fn race(&mut self, me: usize, args: Vec<Value>) -> Result<Builtin, String> {
        let names: Vec<String> = args
            .iter()
            .map(|v| match v {
                Value::Str(s) => s.clone(),
                _ => String::new(),
            })
            .collect();
        let st = match self.tasks[me].race.clone() {
            None => {
                let mut ids = Vec::new();
                for n in &names {
                    ids.push(self.spawn(me, n, Vec::new()));
                }
                self.tasks[me].race = Some(RaceState { ids: ids.clone(), winner: None });
                self.suspend_on(me, Wait::Race(ids));
                return Ok(Builtin::Block(args));
            }
            Some(st) => st,
        };
        let winner = match st.winner {
            Some(w) => Some(w),
            None => st.ids.iter().copied().find(|&t| self.tasks[t].status == Status::Done),
        };
        let w = match winner {
            None => {
                self.suspend_on(me, Wait::Race(st.ids.clone()));
                return Ok(Builtin::Block(args));
            }
            Some(w) => w,
        };
        let rest: Vec<usize> = st
            .ids
            .iter()
            .copied()
            .filter(|&t| t != w && self.tasks[t].status != Status::Done)
            .collect();
        if st.winner.is_none() {
            for &t in &rest {
                self.tasks[t].cancelled = true;
                self.wake_cancelled(t);
            }
            self.log(format!("riverflow {} takes riverflow {} first and cancels the others", me, w));
        }
        self.tasks[me].race = Some(RaceState { ids: st.ids.clone(), winner: Some(w) });
        if !rest.is_empty() {
            self.suspend_on(me, Wait::AllDone(rest));
            return Ok(Builtin::Block(args));
        }
        if self.tasks[w].cancelled {
            return Err(format!("race branch riverflow {} was cancelled and has no result", w));
        }
        if self.tasks[w].failed {
            return Err(format!("race branch riverflow {} failed and has no result", w));
        }
        self.tasks[w].joined = true;
        let v = self.tasks[w].result.take().unwrap_or(Value::Unit);
        self.tasks[me].race = None;
        for t in st.ids {
            if t != w && !self.tasks[t].joined {
                self.tasks[t].detached = true;
                self.unwind_abandoned_result(me, t);
            }
        }
        Ok(Builtin::Value(v))
    }

    pub(super) fn ctx_cancel_is_fired(&self, handle: i64) -> bool {
        let mut cur = handle;
        let mut guard = 0usize;
        while cur > 0 && guard < 1024 {
            guard += 1;
            let Some(slot) = self.ctx_rt.cancels.get((cur - 1) as usize) else {
                return false;
            };
            if !slot.valid {
                return false;
            }
            if slot.fired {
                return true;
            }
            cur = slot.parent;
        }
        false
    }

    fn ctx_cancel_release(&mut self, handle: i64) {
        if handle <= 0 {
            return;
        }
        if let Some(slot) = self.ctx_rt.cancels.get_mut((handle - 1) as usize) {
            slot.valid = false;
            slot.fired = false;
            slot.parent = 0;
        }
    }

    fn ctx_clock_ns(&self, me: usize) -> i128 {
        if let Some(sim) = &self.sim {
            let skew = sim.skew.get(me).copied().unwrap_or(0);
            let ticks = (sim.tick as i64 + skew).max(0) as i128;
            let base = virtual_clock_start(sim.cfg.seed, false) + if test_clock_on() { self.tc_off } else { 0 };
            base.saturating_mul(1_000_000).saturating_add(ticks.saturating_mul(1_000_000))
        } else if test_clock_on() {
            (virtual_clock_start(0, false) + self.tc_off).saturating_mul(1_000_000).saturating_add(self.unseeded_ns)
        } else {
            self.unseeded_ns
        }
    }

    fn ctx_cancel_fire(&mut self, handle: i64) {
        if handle <= 0 {
            return;
        }
        let idx = (handle - 1) as usize;
        if let Some(slot) = self.ctx_rt.cancels.get_mut(idx) {
            if !slot.valid {
                return;
            }
            slot.fired = true;
        }
        for i in 0..self.tasks.len() {
            let wake = match &self.tasks[i].status {
                Status::Waiting(Wait::Select { ctx_cancels, .. }) => ctx_cancels.iter().any(|h| *h > 0 && self.ctx_cancel_is_fired(*h)),
                _ => false,
            };
            if wake {
                self.tasks[i].ctx_cancel_latched = true;
                self.tasks[i].select_cancel_fired = true;
                self.enqueue(i);
            }
        }
    }

    fn ensure_chan(&mut self, slot: &mut Option<usize>, cap: usize, policy: Policy) -> usize {
        if let Some(c) = *slot {
            return c;
        }
        let c = self.chans.len();
        self.chans.push(Chan { cap, buf: VecDeque::new(), policy });
        *slot = Some(c);
        c
    }

    fn syncx_notify_chan(&mut self, c: usize) {
        let waiters = self
            .tasks
            .iter()
            .filter(|t| match &t.status {
                Status::Waiting(Wait::Recv(wc)) => *wc == c,
                Status::Waiting(Wait::Select { recv_chans, .. }) => recv_chans.contains(&c),
                _ => false,
            })
            .count()
            .max(1);
        if self.chans[c].cap < waiters {
            self.chans[c].cap = waiters;
        }
        let at = self.sim.as_ref().map_or(0, |s| s.tick);
        while self.chans[c].buf.len() < waiters {
            self.chans[c].buf.push_back((Value::Int(0), at));
        }
        self.wake_chan(c, true);
    }

    fn ensure_drain_tokens(&mut self) {
        if self.ctx_rt.drain_accept_tok == 0 {
            self.ctx_rt.cancels.push(CancelSlot { parent: 0, fired: false, valid: true });
            self.ctx_rt.drain_accept_tok = self.ctx_rt.cancels.len() as i64;
        }
        if self.ctx_rt.drain_inflight_tok == 0 {
            self.ctx_rt.cancels.push(CancelSlot { parent: 0, fired: false, valid: true });
            self.ctx_rt.drain_inflight_tok = self.ctx_rt.cancels.len() as i64;
        }
    }

    fn drain_push_phase(&mut self, phase: i64) {
        let mut slot = self.ctx_rt.drain_wait_chan;
        let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
        self.ctx_rt.drain_wait_chan = Some(c);
        if self.chans[c].buf.len() >= self.chans[c].cap {
            self.chans[c].buf.pop_front();
        }
        let at = self.sim.as_ref().map_or(0, |s| s.tick);
        self.chans[c].buf.push_back((Value::Int(phase as i128), at));
        self.wake_chan(c, true);
    }

    fn drain_fire_sig(&mut self, sig: i64, me: usize) {
        self.ensure_drain_tokens();
        if self.ctx_rt.drain_state == 0 {
            self.ctx_rt.drain_state = 1;
            self.ctx_rt.drain_sig = sig;
            self.ctx_rt.drain_dl_ns = (self.ctx_clock_ns(me) as i64).saturating_add(self.ctx_rt.drain_grace_ms.saturating_mul(1_000_000));
            self.ctx_cancel_fire(self.ctx_rt.drain_accept_tok);
            self.drain_push_phase(1);
        } else if self.ctx_rt.drain_state == 1 {
            self.ctx_rt.drain_state = 2;
            self.ctx_rt.drain_sig = sig;
            self.ctx_rt.drain_dl_ns = 0;
            self.ctx_cancel_fire(self.ctx_rt.drain_accept_tok);
            self.ctx_cancel_fire(self.ctx_rt.drain_inflight_tok);
            self.drain_push_phase(2);
        }
    }

    fn fire_pending_drain_signals(&mut self, me: usize) {
        if self.ctx_rt.drain_sim_trig.is_empty() {
            return;
        }
        let cur_tick = self.sim.as_ref().map_or(self.step, |s| s.tick);
        let mut due = Vec::new();
        let mut keep = Vec::new();
        for (at, sig) in self.ctx_rt.drain_sim_trig.drain(..) {
            if cur_tick >= at {
                due.push((at, sig));
            } else {
                keep.push((at, sig));
            }
        }
        self.ctx_rt.drain_sim_trig = keep;
        due.sort_by_key(|&(at, _)| at);
        for (_, sig) in due {
            self.drain_fire_sig(sig, me);
        }
    }

    fn syncx_bcast_alloc_sub(&mut self, id: usize) -> usize {
        let tail = self.syncx.bcasts.get(id).map_or(0, |b| b.tail);
        let sid = self.syncx.bcast_subs.len();
        self.syncx.bcast_subs.push((id, tail));
        sid
    }

    fn syncx_id(v: &Value) -> Result<usize, String> {
        match v {
            Value::Record(_, fs) => fs
                .iter()
                .find_map(|(k, fv)| match (k.as_str(), fv) {
                    ("id", Value::Int(n)) => Some(*n as usize),
                    _ => None,
                })
                .ok_or_else(|| format!("missing syncx id on {}", v)),
            other => Err(format!("expected syncx object, got {}", other)),
        }
    }

    fn syncx_token(v: &Value) -> Option<i64> {
        match v {
            Value::Record(_, fs) => fs.iter().find_map(|(k, fv)| match (k.as_str(), fv) {
                ("token", Value::Int(n)) => Some(*n as i64),
                _ => None,
            }),
            _ => None,
        }
    }

    fn syncx_field_int(fs: &[(String, Value)], key: &str) -> Option<i64> {
        fs.iter().find_map(|(k, v)| match (k.as_str(), v) {
            (k2, Value::Int(n)) if k2 == key => Some(*n as i64),
            _ => None,
        })
    }

    fn ctx_cancel_handle_val(fs: &[(String, Value)]) -> i64 {
        if let Some(ch) = fs.iter().find_map(|(k, v)| match (k.as_str(), v) {
            ("cancel_tok", Value::Record(_, tfs)) => Self::syncx_field_int(tfs, "handle"),
            _ => None,
        }) {
            return ch;
        }
        Self::syncx_field_int(fs, "cancel_handle").unwrap_or(0)
    }

    fn cleanup_builtin_resource(&mut self, name: &str, fs: &[(String, Value)]) {
        match name {
            "DeadlineScope" | "CancelScope" => {
                let ss = Self::syncx_field_int(fs, "stack_serial").unwrap_or(0);
                let ch = Self::syncx_field_int(fs, "owned_cancel_handle").unwrap_or(0);
                if ch > 0 {
                    self.ctx_cancel_fire(ch);
                    self.ctx_cancel_release(ch);
                }
                let me = self.current;
                if let Some(st) = self.ctx_rt.stacks.get_mut(me) {
                    if let Some(pos) = st.iter().rposition(|(s, _, _)| *s == ss) {
                        st.remove(pos);
                    }
                }
            }
            "MutexGuard" => {
                if let (Some(id), Some(tok)) = (Self::syncx_field_int(fs, "id"), Self::syncx_field_int(fs, "token")) {
                    if self.syncx.released_tokens.insert(tok) {
                        if let Some(m) = self.syncx.mutexes.get_mut(id as usize) {
                            if m.val.is_none() {
                                m.val = fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone()));
                            }
                            m.locked_token = None;
                            if let Some(wc) = m.wait_chan {
                                self.syncx_notify_chan(wc);
                            }
                        }
                    }
                }
            }
            "OnceTicket" => {
                if let (Some(id), Some(tok)) = (Self::syncx_field_int(fs, "id"), Self::syncx_field_int(fs, "token")) {
                    if self.syncx.released_tokens.insert(tok) {
                        if let Some(o) = self.syncx.onces.get_mut(id as usize) {
                            if o.in_flight == Some(tok) {
                                o.in_flight = None;
                                if let Some(wc) = o.wait_chan {
                                    self.syncx_notify_chan(wc);
                                }
                            }
                        }
                    }
                }
            }
            "PoolInitTicket" => {
                if let (Some(id), Some(tok)) = (Self::syncx_field_int(fs, "id"), Self::syncx_field_int(fs, "token")) {
                    if self.syncx.released_tokens.insert(tok) {
                        if let Some(p) = self.syncx.pools.get_mut(id as usize) {
                            p.in_use = p.in_use.saturating_sub(1);
                            if let Some(wc) = p.wait_chan {
                                self.syncx_notify_chan(wc);
                            }
                        }
                    }
                }
            }
            "Lease" => {
                if let (Some(id), Some(tok)) = (Self::syncx_field_int(fs, "syncx_pool_id"), Self::syncx_field_int(fs, "token")) {
                    if self.syncx.released_tokens.insert(tok) {
                        let val = fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone()));
                        if let Some(p) = self.syncx.pools.get_mut(id as usize) {
                            p.in_use = p.in_use.saturating_sub(1);
                            if p.clean_on_unwind {
                                if let Some(v) = val {
                                    p.idle.push_back(v);
                                }
                            }
                            if let Some(wc) = p.wait_chan {
                                self.syncx_notify_chan(wc);
                            }
                        }
                    }
                }
            }
            "SfLeader" => {
                if let Some(tok) = Self::syncx_field_int(fs, "token") {
                    if self.syncx.released_tokens.insert(tok) {
                        let waiters = match fs.iter().find_map(|(k, v)| (k == "id").then_some(v)) {
                            Some(Value::Int(id)) => {
                                let sf = &mut self.syncx.sfs[*id as usize];
                                if let Some(fid) = sf.active_tokens.remove(&tok) {
                                    let fl = &mut sf.flights[fid];
                                    if !fl.resolved {
                                        fl.resolved = true;
                                        if fl.in_map {
                                            fl.in_map = false;
                                            if fl.is_bytes {
                                                sf.bytes_map.remove(&fl.k_bytes);
                                            } else {
                                                sf.int_map.remove(&fl.k_int);
                                            }
                                        }
                                        std::mem::take(&mut fl.waiters)
                                    } else {
                                        Vec::new()
                                    }
                                } else {
                                    Vec::new()
                                }
                            }
                            _ => Vec::new(),
                        };
                        for tx_id in waiters {
                            if let Some(os) = self.syncx.oneshots.get_mut(tx_id) {
                                os.closed = true;
                                if let Some(wc) = os.wait_chan {
                                    self.syncx_notify_chan(wc);
                                }
                            }
                        }
                    }
                }
            }
            "EgWorker" => {
                if let (Some(id), Some(tok)) = (Self::syncx_field_int(fs, "id"), Self::syncx_field_int(fs, "token")) {
                    if self.syncx.released_tokens.insert(tok) {
                        let (sc, wc, done, ch) = {
                            let eg = &mut self.syncx.egs[id as usize];
                            eg.active = eg.active.saturating_sub(1);
                            let fire = if eg.first_err.is_none() { eg.cancel_h } else { 0 };
                            (eg.sem_chan, eg.wait_chan, eg.active == 0, fire)
                        };
                        if ch > 0 {
                            self.ctx_cancel_fire(ch);
                        }
                        if let Some(c) = sc {
                            self.syncx_notify_chan(c);
                        }
                        if done {
                            if let Some(c) = wc {
                                self.syncx_notify_chan(c);
                            }
                        }
                    }
                }
            }
            "OneshotTx" => {
                if let Some(id) = Self::syncx_field_int(fs, "id") {
                    if let Some(os) = self.syncx.oneshots.get_mut(id as usize) {
                        if !os.closed && os.val.is_none() {
                            os.closed = true;
                            if let Some(wc) = os.wait_chan {
                                self.syncx_notify_chan(wc);
                            }
                        }
                    }
                }
            }
            "OneshotRx" => {
                if let Some(id) = Self::syncx_field_int(fs, "id") {
                    if let Some(os) = self.syncx.oneshots.get_mut(id as usize) {
                        os.rx_closed = true;
                        os.val = None;
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn eval_select(&mut self, me: usize, arms: &[OpSelectArm], hdr_vals: &[Value]) -> Result<Option<(usize, Value)>, String> {
        let now_ns = self.ctx_clock_ns(me);
        let now_tick = self.sim.as_ref().map(|s| s.tick);
        let mut cursor = 0usize;
        struct ParsedArm<'a> {
            kind: OpSelectArm,
            chan: usize,
            val: Option<&'a Value>,
            ctx: Option<&'a Value>,
            ms: i64,
        }
        let mut parsed = Vec::with_capacity(arms.len());
        let mut has_default = false;
        let mut default_idx = 0usize;
        for (i, a) in arms.iter().enumerate() {
            match a {
                OpSelectArm::Recv => {
                    let c = match &hdr_vals[cursor] {
                        Value::Chan(c) => *c,
                        other => return Err(format!("`select` recv expects a channel, got {}", other)),
                    };
                    cursor += 1;
                    parsed.push(ParsedArm { kind: *a, chan: c, val: None, ctx: None, ms: 0 });
                }
                OpSelectArm::Send => {
                    let c = match &hdr_vals[cursor] {
                        Value::Chan(c) => *c,
                        other => return Err(format!("`select` send expects a channel, got {}", other)),
                    };
                    let v = &hdr_vals[cursor + 1];
                    cursor += 2;
                    parsed.push(ParsedArm { kind: *a, chan: c, val: Some(v), ctx: None, ms: 0 });
                }
                OpSelectArm::CtxDone => {
                    let ctx = &hdr_vals[cursor];
                    cursor += 1;
                    parsed.push(ParsedArm { kind: *a, chan: 0, val: None, ctx: Some(ctx), ms: 0 });
                }
                OpSelectArm::After => {
                    let ms = match &hdr_vals[cursor] {
                        Value::Int(n) => *n as i64,
                        other => return Err(format!("`select` after expects Int, got {}", other)),
                    };
                    cursor += 1;
                    parsed.push(ParsedArm { kind: *a, chan: 0, val: None, ctx: None, ms });
                }
                OpSelectArm::Default => {
                    has_default = true;
                    default_idx = i;
                    parsed.push(ParsedArm { kind: *a, chan: 0, val: None, ctx: None, ms: 0 });
                }
            }
        }

        let mut ready: Vec<usize> = Vec::new();
        let mut min_dl_ns: Option<i128> = None;
        let mut min_wake_tick: Option<u64> = None;
        let mut recv_chans = Vec::new();
        let mut send_chans = Vec::new();
        let mut ctx_cancels = Vec::new();

        for (i, pa) in parsed.iter().enumerate() {
            match pa.kind {
                OpSelectArm::Recv => {
                    recv_chans.push(pa.chan);
                    if self.front_visible(pa.chan) {
                        ready.push(i);
                    }
                }
                OpSelectArm::Send => {
                    send_chans.push(pa.chan);
                    if self.has_room(pa.chan) || self.chans[pa.chan].policy != Policy::Block {
                        ready.push(i);
                    }
                }
                OpSelectArm::CtxDone => {
                    let (dl_ns, ch) = match pa.ctx {
                        Some(Value::Record(_, fs)) => (
                            Self::syncx_field_int(fs, "deadline_ns").unwrap_or(0) as i128,
                            Self::ctx_cancel_handle_val(fs),
                        ),
                        _ => (0, 0),
                    };
                    if ch > 0 {
                        ctx_cancels.push(ch);
                    }
                    let canceled = (ch > 0 && self.ctx_cancel_is_fired(ch)) || (ch > 0 && self.tasks[me].select_cancel_fired);
                    let expired = dl_ns > 0 && now_ns >= dl_ns;
                    if canceled || expired {
                        ready.push(i);
                    } else if dl_ns > 0 {
                        min_dl_ns = Some(min_dl_ns.map_or(dl_ns, |m| m.min(dl_ns)));
                        if let Some(nt) = now_tick {
                            let rem_ms = ((dl_ns - now_ns + 999_999) / 1_000_000).max(1) as u64;
                            let wt = nt + rem_ms;
                            min_wake_tick = Some(min_wake_tick.map_or(wt, |m| m.min(wt)));
                        }
                    }
                }
                OpSelectArm::After => {
                    if pa.ms <= 0 {
                        ready.push(i);
                    } else if let Some(nt) = now_tick {
                        let wt = self.tasks[me].select_after_wake_tick.unwrap_or(nt + pa.ms as u64);
                        self.tasks[me].select_after_wake_tick = Some(wt);
                        if nt >= wt {
                            ready.push(i);
                        } else {
                            min_wake_tick = Some(min_wake_tick.map_or(wt, |m| m.min(wt)));
                        }
                    } else {
                        let dl = self.tasks[me].select_after_deadline_ns.unwrap_or(now_ns + (pa.ms as i128) * 1_000_000);
                        self.tasks[me].select_after_deadline_ns = Some(dl);
                        if now_ns >= dl {
                            ready.push(i);
                        } else {
                            min_dl_ns = Some(min_dl_ns.map_or(dl, |m| m.min(dl)));
                        }
                    }
                }
                OpSelectArm::Default => {}
            }
        }

        if !ready.is_empty() {
            let pick = if ready.len() == 1 {
                ready[0]
            } else if let Some(sim) = &mut self.sim {
                ready[sim.rng.below(ready.len() as u64) as usize]
            } else {
                ready[self.select_rng.below(ready.len() as u64) as usize]
            };
            let was_ctx_canceled = self.tasks[me].select_cancel_fired;
            self.tasks[me].select_deadline_ns = None;
            self.tasks[me].select_wake_tick = None;
            self.tasks[me].select_after_deadline_ns = None;
            self.tasks[me].select_after_wake_tick = None;
            self.tasks[me].select_cancel_fired = false;
            let payload = match parsed[pick].kind {
                OpSelectArm::Recv => {
                    let c = parsed[pick].chan;
                    let (v, _) = self.chans[c].buf.pop_front().expect("visible recv arm");
                    self.wake_chan(c, false);
                    v
                }
                OpSelectArm::Send => {
                    let c = parsed[pick].chan;
                    let v = parsed[pick].val.expect("send val").clone();
                    if self.has_room(c) {
                        self.push_msg(me, c, v);
                    } else {
                        match self.chans[c].policy {
                            Policy::Block => unreachable!("has_room checked"),
                            Policy::DropNewest | Policy::Fail => {}
                            Policy::DropOldest => {
                                self.chans[c].buf.pop_front();
                                self.wake_chan(c, false);
                                self.push_msg(me, c, v);
                            }
                        }
                    }
                    Value::Unit
                }
                OpSelectArm::CtxDone => {
                    let ch = match parsed[pick].ctx {
                        Some(Value::Record(_, fs)) => Self::ctx_cancel_handle_val(fs),
                        _ => 0,
                    };
                    if ch > 0 && (self.ctx_cancel_is_fired(ch) || was_ctx_canceled) {
                        Value::variant("CtxErr", "Canceled", Vec::new())
                    } else {
                        Value::variant("CtxErr", "DeadlineExceeded", Vec::new())
                    }
                }
                OpSelectArm::After | OpSelectArm::Default => Value::Unit,
            };
            return Ok(Some((pick, payload)));
        }

        if has_default {
            self.tasks[me].select_deadline_ns = None;
            self.tasks[me].select_wake_tick = None;
            self.tasks[me].select_after_deadline_ns = None;
            self.tasks[me].select_after_wake_tick = None;
            self.tasks[me].select_cancel_fired = false;
            return Ok(Some((default_idx, Value::Unit)));
        }

        self.tasks[me].select_deadline_ns = min_dl_ns;
        self.tasks[me].select_wake_tick = min_wake_tick;
        self.tasks[me].select_cancel_fired = false;
        self.suspend_on(
            me,
            Wait::Select {
                recv_chans,
                send_chans,
                ctx_cancels,
                wake_tick: min_wake_tick,
                wake_ns: min_dl_ns,
            },
        );
        Ok(None)
    }

    fn exec_runtime_syncx_builtin(&mut self, me: usize, name: &str, args: Vec<Value>) -> Result<Builtin, String> {
        let syncx_err = |variant: &str| Value::variant("SyncxErr", variant, Vec::new());
        let ok = |v: Value| Ok(Builtin::Value(v));
        match name {
            "__rt_ctx_clock_ns" => ok(Value::Int(self.ctx_clock_ns(me))),
            "__rt_ctx_cur_rf_num" => ok(Value::Int(me as i128)),
            "__rt_ctx_scope_enter" => {
                let dl = int_of(name, &args[0])? as i64;
                let ch = int_of(name, &args[1])? as i64;
                self.ctx_rt.next_scope_serial += 1;
                let serial = self.ctx_rt.next_scope_serial;
                if self.ctx_rt.stacks.len() <= me {
                    self.ctx_rt.stacks.resize_with(me + 1, Vec::new);
                }
                self.ctx_rt.stacks[me].push((serial, dl, ch));
                ok(Value::Int(serial as i128))
            }
            "__rt_ctx_cancel_new" => {
                let parent = int_of(name, &args[0])? as i64;
                self.ctx_rt.cancels.push(CancelSlot { parent, fired: false, valid: true });
                ok(Value::Int(self.ctx_rt.cancels.len() as i128))
            }
            "__rt_ctx_cancel_fire" => {
                let ch = int_of(name, &args[0])? as i64;
                self.ctx_cancel_fire(ch);
                ok(Value::Unit)
            }
            "__rt_ctx_cancel_is_fired" => {
                let ch = int_of(name, &args[0])? as i64;
                ok(Value::Bool(self.ctx_cancel_is_fired(ch)))
            }
            "__rt_ctx_scope_exit" => {
                let ss = int_of(name, &args[0])? as i64;
                let ch = int_of(name, &args[1])? as i64;
                if ch > 0 {
                    self.ctx_cancel_fire(ch);
                    self.ctx_cancel_release(ch);
                }
                if let Some(st) = self.ctx_rt.stacks.get_mut(me) {
                    if let Some(pos) = st.iter().rposition(|(s, _, _)| *s == ss) {
                        st.remove(pos);
                    }
                }
                ok(Value::Unit)
            }
            "__rt_ctx_was_canceled" => {
                let latched = std::mem::take(&mut self.tasks[me].ctx_cancel_latched);
                ok(Value::Bool(self.forced(me) || self.tasks[me].cancelled || latched))
            }
            "__rt_ctx_siphash" => {
                let k0 = int_of(name, &args[0])? as u64;
                let k1 = int_of(name, &args[1])? as u64;
                let a = int_of(name, &args[2])? as u64;
                let b = int_of(name, &args[3])? as u64;
                let sipround = |v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64| {
                    *v0 = v0.wrapping_add(*v1);
                    *v1 = v1.rotate_left(13);
                    *v1 ^= *v0;
                    *v0 = v0.rotate_left(32);
                    *v2 = v2.wrapping_add(*v3);
                    *v3 = v3.rotate_left(16);
                    *v3 ^= *v2;
                    *v0 = v0.wrapping_add(*v3);
                    *v3 = v3.rotate_left(21);
                    *v3 ^= *v0;
                    *v2 = v2.wrapping_add(*v1);
                    *v1 = v1.rotate_left(17);
                    *v1 ^= *v2;
                    *v2 = v2.rotate_left(32);
                };
                let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
                let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
                let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
                let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;
                for m in [a, b, 16u64 << 56] {
                    v3 ^= m;
                    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
                    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
                    v0 ^= m;
                }
                v2 ^= 0xff;
                for _ in 0..4 {
                    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
                }
                let out = v0 ^ v1 ^ v2 ^ v3;
                ok(Value::Int((out as i64) as i128))
            }
            "__rt_drain_install" => {
                let grace_ms = (int_of(name, &args[0])? as i64).clamp(0, 3_600_000);
                self.ensure_drain_tokens();
                self.ctx_rt.drain_installed = true;
                self.ctx_rt.drain_grace_ms = grace_ms;
                ok(Value::Int(1))
            }
            "__rt_drain_state" => {
                self.fire_pending_drain_signals(me);
                ok(Value::Int(self.ctx_rt.drain_state as i128))
            }
            "__rt_drain_sig" => ok(Value::Int(self.ctx_rt.drain_sig as i128)),
            "__rt_drain_dl_ns" => ok(Value::Int(self.ctx_rt.drain_dl_ns as i128)),
            "__rt_drain_accept_tok" => {
                self.ensure_drain_tokens();
                ok(Value::Int(self.ctx_rt.drain_accept_tok as i128))
            }
            "__rt_drain_inflight_tok" => {
                self.ensure_drain_tokens();
                ok(Value::Int(self.ctx_rt.drain_inflight_tok as i128))
            }
            "__rt_drain_trigger" => {
                let grace_ms = int_of(name, &args[0])? as i64;
                self.ensure_drain_tokens();
                if self.ctx_rt.drain_state == 0 {
                    let g = if grace_ms >= 0 { grace_ms.clamp(0, 3_600_000) } else { self.ctx_rt.drain_grace_ms };
                    self.ctx_rt.drain_state = 1;
                    self.ctx_rt.drain_sig = 0;
                    self.ctx_rt.drain_dl_ns = (self.ctx_clock_ns(me) as i64).saturating_add(g.saturating_mul(1_000_000));
                    self.ctx_cancel_fire(self.ctx_rt.drain_accept_tok);
                    self.drain_push_phase(1);
                }
                ok(Value::Unit)
            }
            "__rt_drain_wait_chan" => {
                let mut slot = self.ctx_rt.drain_wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.ctx_rt.drain_wait_chan = Some(c);
                ok(Value::Chan(c))
            }
            "__rt_drain_sim_schedule" => {
                let sig = int_of(name, &args[0])? as i64;
                let at_tick = (int_of(name, &args[1])? as i64).max(0) as u64;
                self.ctx_rt.drain_sim_trig.push((at_tick, sig));
                ok(Value::Unit)
            }
            "__syncx_vault_new" => {
                let id = self.syncx.mutexes.len();
                self.syncx.mutexes.push(SyncxMutex { val: Some(args[0].clone()), wait_chan: None, locked_token: None });
                ok(Value::Record("Mutex".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_vault_take" => {
                let id = Self::syncx_id(&args[0])?;
                let taken = self.syncx.mutexes[id].val.take();
                ok(match taken {
                    Some(v) => Value::variant("Option", "Some", vec![v]),
                    None => Value::variant("Option", "None", Vec::new()),
                })
            }
            "__syncx_vault_put" => {
                let id = Self::syncx_id(&args[0])?;
                self.syncx.mutexes[id].val = Some(args[1].clone());
                if let Some(wc) = self.syncx.mutexes[id].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Unit)
            }
            "__syncx_vault_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.mutexes[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.mutexes[id].wait_chan = Some(c);
                ok(Value::Chan(c))
            }
            "__syncx_guard_make" => {
                let id = Self::syncx_id(&args[0])?;
                self.syncx.next_token += 1;
                let tok = self.syncx.next_token;
                self.serial += 1;
                self.syncx.mutexes[id].locked_token = Some(tok);
                ok(Value::Record(
                    "MutexGuard".to_string(),
                    vec![
                        ("id".to_string(), Value::Int(id as i128)),
                        ("token".to_string(), Value::Int(tok as i128)),
                        ("val".to_string(), args[1].clone()),
                        (SERIAL.to_string(), Value::Int(self.serial as i128)),
                    ],
                ))
            }
            "__syncx_guard_get" => match &args[0] {
                Value::Record(_, fs) => ok(fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone())).unwrap_or(Value::Unit)),
                _ => ok(Value::Unit),
            },
            "__syncx_guard_set" => {
                if let Some(tok) = Self::syncx_token(&args[0]) {
                    if let Some(m) = self.syncx.mutexes.iter_mut().find(|m| m.locked_token == Some(tok)) {
                        m.val = Some(args[1].clone());
                    }
                }
                ok(Value::Unit)
            }
            "__syncx_guard_release" => {
                let mid = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && !self.syncx.released_tokens.insert(tok) {
                    return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                }
                let val = match &args[0] {
                    Value::Record(_, fs) => fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone())),
                    _ => None,
                };
                if self.syncx.mutexes[mid].val.is_none() {
                    self.syncx.mutexes[mid].val = val;
                }
                self.syncx.mutexes[mid].locked_token = None;
                if let Some(wc) = self.syncx.mutexes[mid].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Ok(Box::new(Value::Unit)))
            }
            "__syncx_rcu_new" => {
                let id = self.syncx.watches.len();
                self.syncx.watches.push(SyncxWatch { val: args[0].clone(), seq: 0, wait_chan: None });
                self.syncx.watch_subs.push(0);
                ok(Value::Record("WatchPair".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_rcu_load" => {
                if let Value::Record(tn, fs) = &args[0] {
                    if tn == "RwSnapshot" {
                        if let Some(v) = fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone())) {
                            return ok(v);
                        }
                    }
                }
                let id = Self::syncx_id(&args[0])?;
                ok(self.syncx.watches[id].val.clone())
            }
            "__syncx_rcu_snap" => {
                let id = Self::syncx_id(&args[0])?;
                let v = self.syncx.watches[id].val.clone();
                ok(Value::Record("RwSnapshot".to_string(), vec![("id".to_string(), Value::Int(id as i128)), ("val".to_string(), v)]))
            }
            "__syncx_rcu_sub" => {
                let id = Self::syncx_id(&args[0])?;
                let sub_id = self.syncx.watch_subs.len();
                let seq = self.syncx.watches[id].seq;
                self.syncx.watch_subs.push(seq);
                ok(Value::Record("WatchRx".to_string(), vec![("id".to_string(), Value::Int(id as i128)), ("sub_id".to_string(), Value::Int(sub_id as i128))]))
            }
            "__syncx_rcu_publish" => {
                let id = Self::syncx_id(&args[0])?;
                self.syncx.watches[id].val = args[1].clone();
                self.syncx.watches[id].seq += 1;
                let seq = self.syncx.watches[id].seq;
                if let Some(wc) = self.syncx.watches[id].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Int(seq as i128))
            }
            "__syncx_rcu_seq" => {
                let id = Self::syncx_id(&args[0])?;
                ok(Value::Int(self.syncx.watches[id].seq as i128))
            }
            "__syncx_rcu_seen_seq" => {
                let sub_id = match &args[0] {
                    Value::Record(_, fs) => Self::syncx_field_int(fs, "sub_id").unwrap_or(0) as usize,
                    _ => 0,
                };
                ok(Value::Int(self.syncx.watch_subs.get(sub_id).copied().unwrap_or(0) as i128))
            }
            "__syncx_rcu_mark_seen" => {
                let sub_id = match &args[0] {
                    Value::Record(_, fs) => Self::syncx_field_int(fs, "sub_id").unwrap_or(0) as usize,
                    _ => 0,
                };
                let seq = int_of(name, &args[1])? as i64;
                if let Some(slot) = self.syncx.watch_subs.get_mut(sub_id) {
                    *slot = seq;
                }
                ok(Value::Unit)
            }
            "__syncx_rcu_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.watches[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.watches[id].wait_chan = Some(c);
                ok(Value::Chan(c))
            }
            "__syncx_oneshot_new" => {
                let id = self.syncx.oneshots.len();
                self.syncx.oneshots.push(SyncxOneshot { val: None, closed: false, rx_closed: false, wait_chan: None });
                ok(Value::Record("OneshotPair".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_oneshot_tx" => {
                let id = Self::syncx_id(&args[0])?;
                self.serial += 1;
                ok(Value::Record(
                    "OneshotTx".to_string(),
                    vec![("id".to_string(), Value::Int(id as i128)), (SERIAL.to_string(), Value::Int(self.serial as i128))],
                ))
            }
            "__syncx_oneshot_rx" => {
                let id = Self::syncx_id(&args[0])?;
                self.serial += 1;
                ok(Value::Record(
                    "OneshotRx".to_string(),
                    vec![("id".to_string(), Value::Int(id as i128)), (SERIAL.to_string(), Value::Int(self.serial as i128))],
                ))
            }
            "__syncx_oneshot_send" => {
                let id = Self::syncx_id(&args[0])?;
                let os = &mut self.syncx.oneshots[id];
                if os.closed || os.rx_closed || os.val.is_some() {
                    return ok(Value::Bool(false));
                }
                os.val = Some(args[1].clone());
                os.closed = true;
                if let Some(wc) = os.wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Bool(true))
            }
            "__syncx_oneshot_abort" => {
                let id = Self::syncx_id(&args[0])?;
                let os = &mut self.syncx.oneshots[id];
                let first = !os.closed && os.val.is_none();
                os.closed = true;
                if let Some(wc) = os.wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Bool(first))
            }
            "__syncx_oneshot_try_recv" => {
                let id = Self::syncx_id(&args[0])?;
                let os = &mut self.syncx.oneshots[id];
                if let Some(v) = os.val.take() {
                    ok(Value::Ok(Box::new(v)))
                } else if os.closed {
                    ok(Value::Err(Box::new(syncx_err("RecvClosed"))))
                } else {
                    ok(Value::Err(Box::new(syncx_err("Full"))))
                }
            }
            "__syncx_oneshot_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.oneshots[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.oneshots[id].wait_chan = Some(c);
                if self.syncx.oneshots[id].val.is_some() || self.syncx.oneshots[id].closed {
                    self.syncx_notify_chan(c);
                }
                ok(Value::Chan(c))
            }
            "__syncx_oneshot_close_rx" => {
                let id = Self::syncx_id(&args[0])?;
                self.syncx.oneshots[id].rx_closed = true;
                self.syncx.oneshots[id].val = None;
                ok(Value::Unit)
            }
            "__syncx_once_new" => {
                let id = self.syncx.onces.len();
                self.syncx.onces.push(SyncxOnce { val: None, in_flight: None, wait_chan: None });
                ok(Value::Record("OnceCell".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_once_get" => {
                let id = Self::syncx_id(&args[0])?;
                ok(match &self.syncx.onces[id].val {
                    Some(v) => Value::variant("Option", "Some", vec![v.clone()]),
                    None => Value::variant("Option", "None", Vec::new()),
                })
            }
            "__syncx_once_start" => {
                let id = Self::syncx_id(&args[0])?;
                if let Some(v) = self.syncx.onces[id].val.clone() {
                    return ok(Value::variant("Option", "Some", vec![Value::variant("OnceAcquire", "Ready", vec![v])]));
                }
                if self.syncx.onces[id].in_flight.is_some() {
                    return ok(Value::variant("Option", "None", Vec::new()));
                }
                self.syncx.next_token += 1;
                let tok = self.syncx.next_token;
                self.serial += 1;
                self.syncx.onces[id].in_flight = Some(tok);
                let ticket = Value::Record(
                    "OnceTicket".to_string(),
                    vec![
                        ("id".to_string(), Value::Int(id as i128)),
                        ("token".to_string(), Value::Int(tok as i128)),
                        (SERIAL.to_string(), Value::Int(self.serial as i128)),
                    ],
                );
                ok(Value::variant("Option", "Some", vec![Value::variant("OnceAcquire", "Init", vec![ticket])]))
            }
            "__syncx_once_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.onces[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.onces[id].wait_chan = Some(c);
                if self.syncx.onces[id].val.is_some() {
                    self.syncx_notify_chan(c);
                }
                ok(Value::Chan(c))
            }
            "__syncx_once_commit" => {
                let id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && !self.syncx.released_tokens.insert(tok) {
                    return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                }
                if self.syncx.onces[id].val.is_none() {
                    self.syncx.onces[id].val = Some(args[1].clone());
                }
                self.syncx.onces[id].in_flight = None;
                if let Some(wc) = self.syncx.onces[id].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Ok(Box::new(Value::Unit)))
            }
            "__syncx_once_abort" => {
                let id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && !self.syncx.released_tokens.insert(tok) {
                    return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                }
                self.syncx.onces[id].in_flight = None;
                if let Some(wc) = self.syncx.onces[id].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Ok(Box::new(Value::Unit)))
            }
            "__syncx_bcast_new" => {
                let cap = int_of(name, &args[0])?.max(1) as usize;
                let id = self.syncx.bcasts.len();
                self.syncx.bcasts.push(SyncxBcast { cap, head: 0, tail: 0, buf: VecDeque::new(), closed: false, wait_chan: None });
                let sub_id = self.syncx_bcast_alloc_sub(id);
                ok(Value::Record("BroadcastPair".to_string(), vec![("id".to_string(), Value::Int(id as i128)), ("sub_id".to_string(), Value::Int(sub_id as i128))]))
            }
            "__syncx_bcast_sub" => {
                let id = Self::syncx_id(&args[0])?;
                let sid = self.syncx_bcast_alloc_sub(id);
                ok(Value::Record("BroadcastRx".to_string(), vec![("id".to_string(), Value::Int(id as i128)), ("sub_id".to_string(), Value::Int(sid as i128))]))
            }
            "__syncx_bcast_send" => {
                let id = Self::syncx_id(&args[0])?;
                let bc = &mut self.syncx.bcasts[id];
                if bc.closed {
                    return ok(Value::Int(0));
                }
                let seq = bc.tail;
                bc.tail += 1;
                bc.buf.push_back((seq, args[1].clone()));
                while bc.buf.len() > bc.cap {
                    bc.buf.pop_front();
                    bc.head += 1;
                }
                if let Some(wc) = bc.wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Int(self.syncx.bcast_subs.iter().filter(|(bi, _)| *bi == id).count() as i128))
            }
            "__syncx_bcast_close" => {
                let id = Self::syncx_id(&args[0])?;
                self.syncx.bcasts[id].closed = true;
                if let Some(wc) = self.syncx.bcasts[id].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Unit)
            }
            "__syncx_bcast_try_recv" => {
                let id = Self::syncx_id(&args[0])?;
                let sub_id = match &args[0] {
                    Value::Record(_, fs) => Self::syncx_field_int(fs, "sub_id").unwrap_or(0) as usize,
                    _ => 0,
                };
                let cur_pos = self.syncx.bcast_subs[sub_id].1;
                let bc = &self.syncx.bcasts[id];
                if cur_pos < bc.head {
                    let missed = bc.head - cur_pos;
                    self.syncx.bcast_subs[sub_id].1 = bc.head;
                    return ok(Value::Err(Box::new(Value::variant("SyncxErr", "Lagged", vec![Value::Int(missed as i128)]))));
                }
                if let Some((_, val)) = bc.buf.iter().find(|(s, _)| *s == cur_pos) {
                    let v = val.clone();
                    self.syncx.bcast_subs[sub_id].1 = cur_pos + 1;
                    ok(Value::Ok(Box::new(v)))
                } else if bc.closed {
                    ok(Value::Err(Box::new(syncx_err("Closed"))))
                } else {
                    ok(Value::Err(Box::new(syncx_err("Full"))))
                }
            }
            "__syncx_bcast_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.bcasts[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.bcasts[id].wait_chan = Some(c);
                ok(Value::Chan(c))
            }
            "__syncx_pool_new" => {
                let max = int_of(name, &args[0])?.max(1) as usize;
                let _ttl = int_of(name, &args[1])?;
                let clean_on_unwind = match &args[2] {
                    Value::Bool(b) => *b,
                    other => return Err(format!("`__syncx_pool_new` expects Bool clean_on_unwind, got {}", other)),
                };
                let id = self.syncx.pools.len();
                self.syncx.pools.push(SyncxPool { max, in_use: 0, idle: VecDeque::new(), wait_chan: None, clean_on_unwind });
                ok(Value::Record("Pool".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_pool_acquire" => {
                let id = Self::syncx_id(&args[0])?;
                let pool = &mut self.syncx.pools[id];
                if let Some(val) = pool.idle.pop_back() {
                    pool.in_use += 1;
                    self.syncx.next_token += 1;
                    let tok = self.syncx.next_token;
                    self.serial += 1;
                    let lease = Value::Record(
                        "Lease".to_string(),
                        vec![
                            ("syncx_pool_id".to_string(), Value::Int(id as i128)),
                            ("token".to_string(), Value::Int(tok as i128)),
                            ("val".to_string(), val),
                            (SERIAL.to_string(), Value::Int(self.serial as i128)),
                        ],
                    );
                    ok(Value::Ok(Box::new(Value::variant("PoolAcquire", "Hit", vec![lease]))))
                } else if pool.in_use + pool.idle.len() < pool.max {
                    pool.in_use += 1;
                    self.syncx.next_token += 1;
                    let tok = self.syncx.next_token;
                    self.serial += 1;
                    let tk = Value::Record(
                        "PoolInitTicket".to_string(),
                        vec![
                            ("id".to_string(), Value::Int(id as i128)),
                            ("token".to_string(), Value::Int(tok as i128)),
                            (SERIAL.to_string(), Value::Int(self.serial as i128)),
                        ],
                    );
                    ok(Value::Ok(Box::new(Value::variant("PoolAcquire", "Init", vec![tk]))))
                } else {
                    ok(Value::Err(Box::new(syncx_err("PoolExhausted"))))
                }
            }
            "__syncx_pool_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.pools[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.pools[id].wait_chan = Some(c);
                ok(Value::Chan(c))
            }
            "__syncx_pool_commit" => {
                let id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && !self.syncx.released_tokens.insert(tok) {
                    return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                }
                self.syncx.next_token += 1;
                let ntok = self.syncx.next_token;
                self.serial += 1;
                ok(Value::Ok(Box::new(Value::Record(
                    "Lease".to_string(),
                    vec![
                        ("syncx_pool_id".to_string(), Value::Int(id as i128)),
                        ("token".to_string(), Value::Int(ntok as i128)),
                        ("val".to_string(), args[1].clone()),
                        (SERIAL.to_string(), Value::Int(self.serial as i128)),
                    ],
                ))))
            }
            "__syncx_pool_abort" => {
                let id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && self.syncx.released_tokens.insert(tok) {
                    self.syncx.pools[id].in_use = self.syncx.pools[id].in_use.saturating_sub(1);
                    if let Some(wc) = self.syncx.pools[id].wait_chan {
                        self.syncx_notify_chan(wc);
                    }
                }
                ok(Value::Unit)
            }
            "__syncx_lease_get" => match &args[0] {
                Value::Record(_, fs) => ok(fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone())).unwrap_or(Value::Unit)),
                _ => ok(Value::Unit),
            },
            "__syncx_lease_return" | "__syncx_lease_evict" => {
                let id = match &args[0] {
                    Value::Record(_, fs) => Self::syncx_field_int(fs, "syncx_pool_id").unwrap_or(0) as usize,
                    _ => 0,
                };
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && !self.syncx.released_tokens.insert(tok) {
                    return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                }
                self.syncx.pools[id].in_use = self.syncx.pools[id].in_use.saturating_sub(1);
                if name == "__syncx_lease_return" {
                    if let Value::Record(_, fs) = &args[0] {
                        if let Some(v) = fs.iter().find_map(|(k, v)| (k == "val").then_some(v.clone())) {
                            self.syncx.pools[id].idle.push_back(v);
                        }
                    }
                }
                if let Some(wc) = self.syncx.pools[id].wait_chan {
                    self.syncx_notify_chan(wc);
                }
                ok(Value::Ok(Box::new(Value::Unit)))
            }
            "__syncx_sf_new" => {
                let max_flights = if let Some(a) = args.first() {
                    int_of(name, a)?.max(0) as usize
                } else {
                    65536
                };
                let id = self.syncx.sfs.len();
                self.syncx.sfs.push(SyncxSf { max_flights, ..Default::default() });
                ok(Value::Record("Singleflight".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_sf_enter_int" | "__syncx_sf_enter_bytes" => {
                let sf_id = Self::syncx_id(&args[0])?;
                let wtx_id = Self::syncx_id(&args[2])?;
                if name == "__syncx_sf_enter_int" {
                    let key = int_of(name, &args[1])? as i64;
                    let sf = &mut self.syncx.sfs[sf_id];
                    if let Some(&fid) = sf.int_map.get(&key) {
                        sf.flights[fid].waiters.push(wtx_id);
                        return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                    }
                    let active_cnt = sf.flights.iter().filter(|f| !f.resolved).count();
                    if active_cnt >= sf.max_flights {
                        if let Some(os) = self.syncx.oneshots.get_mut(wtx_id) {
                            os.closed = true;
                            if let Some(wc) = os.wait_chan {
                                self.syncx_notify_chan(wc);
                            }
                        }
                        return ok(Value::Err(Box::new(syncx_err("Full"))));
                    }
                    self.syncx.next_token += 1;
                    let tok = self.syncx.next_token;
                    self.serial += 1;
                    let fid = if let Some(idx) = sf.flights.iter().position(|f| !f.in_map && f.resolved) {
                        sf.flights[idx] = SyncxSfFlight {
                            in_map: true,
                            resolved: false,
                            is_bytes: false,
                            k_int: key,
                            k_bytes: Vec::new(),
                            waiters: vec![wtx_id],
                        };
                        idx
                    } else {
                        let idx = sf.flights.len();
                        sf.flights.push(SyncxSfFlight {
                            in_map: true,
                            resolved: false,
                            is_bytes: false,
                            k_int: key,
                            k_bytes: Vec::new(),
                            waiters: vec![wtx_id],
                        });
                        idx
                    };
                    sf.int_map.insert(key, fid);
                    sf.active_tokens.insert(tok, fid);
                    ok(Value::Ok(Box::new(Value::Record(
                        "SfLeader".to_string(),
                        vec![
                            ("id".to_string(), Value::Int(sf_id as i128)),
                            ("token".to_string(), Value::Int(tok as i128)),
                            (SERIAL.to_string(), Value::Int(self.serial as i128)),
                        ],
                    ))))
                } else {
                    let key = bytes_arg(name, &args[1])?.to_vec();
                    let sf = &mut self.syncx.sfs[sf_id];
                    if let Some(&fid) = sf.bytes_map.get(&key) {
                        sf.flights[fid].waiters.push(wtx_id);
                        return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                    }
                    let active_cnt = sf.flights.iter().filter(|f| !f.resolved).count();
                    if active_cnt >= sf.max_flights {
                        if let Some(os) = self.syncx.oneshots.get_mut(wtx_id) {
                            os.closed = true;
                            if let Some(wc) = os.wait_chan {
                                self.syncx_notify_chan(wc);
                            }
                        }
                        return ok(Value::Err(Box::new(syncx_err("Full"))));
                    }
                    self.syncx.next_token += 1;
                    let tok = self.syncx.next_token;
                    self.serial += 1;
                    let fid = if let Some(idx) = sf.flights.iter().position(|f| !f.in_map && f.resolved) {
                        sf.flights[idx] = SyncxSfFlight {
                            in_map: true,
                            resolved: false,
                            is_bytes: true,
                            k_int: 0,
                            k_bytes: key.clone(),
                            waiters: vec![wtx_id],
                        };
                        idx
                    } else {
                        let idx = sf.flights.len();
                        sf.flights.push(SyncxSfFlight {
                            in_map: true,
                            resolved: false,
                            is_bytes: true,
                            k_int: 0,
                            k_bytes: key.clone(),
                            waiters: vec![wtx_id],
                        });
                        idx
                    };
                    sf.bytes_map.insert(key, fid);
                    sf.active_tokens.insert(tok, fid);
                    ok(Value::Ok(Box::new(Value::Record(
                        "SfLeader".to_string(),
                        vec![
                            ("id".to_string(), Value::Int(sf_id as i128)),
                            ("token".to_string(), Value::Int(tok as i128)),
                            (SERIAL.to_string(), Value::Int(self.serial as i128)),
                        ],
                    ))))
                }
            }
            "__syncx_sf_finish" => {
                let sf_id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && !self.syncx.released_tokens.insert(tok) {
                    return ok(Value::Err(Box::new(syncx_err("AlreadyResolved"))));
                }
                let sf = &mut self.syncx.sfs[sf_id];
                let waiters = if let Some(fid) = sf.active_tokens.remove(&tok) {
                    let fl = &mut sf.flights[fid];
                    if !fl.resolved {
                        fl.resolved = true;
                        if fl.in_map {
                            fl.in_map = false;
                            if fl.is_bytes {
                                sf.bytes_map.remove(&fl.k_bytes);
                            } else {
                                sf.int_map.remove(&fl.k_int);
                            }
                        }
                        std::mem::take(&mut fl.waiters)
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                let count = waiters.len() as i128;
                for wtx_id in waiters {
                    let outcome = Value::variant("SfOutcome", "Shared", vec![args[1].clone(), Value::Int(count)]);
                    let os = &mut self.syncx.oneshots[wtx_id];
                    os.val = Some(outcome);
                    os.closed = true;
                    if let Some(wc) = os.wait_chan {
                        self.syncx_notify_chan(wc);
                    }
                }
                ok(Value::Ok(Box::new(Value::Int(count))))
            }
            "__syncx_sf_forget_int" => {
                let sf_id = Self::syncx_id(&args[0])?;
                let key = int_of(name, &args[1])? as i64;
                let sf = &mut self.syncx.sfs[sf_id];
                if let Some(fid) = sf.int_map.remove(&key) {
                    sf.flights[fid].in_map = false;
                    ok(Value::Bool(true))
                } else {
                    ok(Value::Bool(false))
                }
            }
            "__syncx_sf_forget_bytes" => {
                let sf_id = Self::syncx_id(&args[0])?;
                let key = bytes_arg(name, &args[1])?.to_vec();
                let sf = &mut self.syncx.sfs[sf_id];
                if let Some(fid) = sf.bytes_map.remove(&key) {
                    sf.flights[fid].in_map = false;
                    ok(Value::Bool(true))
                } else {
                    ok(Value::Bool(false))
                }
            }
            "__syncx_eg_new" => {
                let lim_raw = int_of(name, &args[1])?;
                let limit = if lim_raw <= 0 { usize::MAX } else { lim_raw as usize };
                let parent_ch = match &args[0] {
                    Value::Record(_, fs) => Self::ctx_cancel_handle_val(fs),
                    _ => 0,
                };
                self.ctx_rt.cancels.push(CancelSlot { parent: parent_ch, fired: false, valid: true });
                let child_ch = self.ctx_rt.cancels.len() as i64;
                let ctx = match args[0].clone() {
                    Value::Record(tn, mut fs) => {
                        if let Some((_, Value::Record(_, tfs))) = fs.iter_mut().find(|(k, _)| k == "cancel_tok") {
                            if let Some((_, v)) = tfs.iter_mut().find(|(k, _)| k == "handle") {
                                *v = Value::Int(child_ch as i128);
                            } else {
                                tfs.push(("handle".to_string(), Value::Int(child_ch as i128)));
                            }
                        } else if let Some((_, v)) = fs.iter_mut().find(|(k, _)| k == "cancel_handle") {
                            *v = Value::Int(child_ch as i128);
                        } else {
                            fs.push(("cancel_handle".to_string(), Value::Int(child_ch as i128)));
                        }
                        Value::Record(tn, fs)
                    }
                    other => other,
                };
                let id = self.syncx.egs.len();
                self.syncx.egs.push(SyncxEg { ctx, cancel_h: child_ch, limit, active: 0, sem_chan: None, wait_chan: None, first_err: None });
                ok(Value::Record("ErrGroup".to_string(), vec![("id".to_string(), Value::Int(id as i128))]))
            }
            "__syncx_eg_ctx" => {
                let id = Self::syncx_id(&args[0])?;
                ok(self.syncx.egs[id].ctx.clone())
            }
            "__syncx_eg_checkout" => {
                let id = Self::syncx_id(&args[0])?;
                if self.syncx.egs[id].active < self.syncx.egs[id].limit {
                    self.syncx.egs[id].active += 1;
                    self.syncx.next_token += 1;
                    let tok = self.syncx.next_token;
                    self.serial += 1;
                    ok(Value::Ok(Box::new(Value::Record(
                        "EgWorker".to_string(),
                        vec![
                            ("id".to_string(), Value::Int(id as i128)),
                            ("token".to_string(), Value::Int(tok as i128)),
                            (SERIAL.to_string(), Value::Int(self.serial as i128)),
                        ],
                    ))))
                } else {
                    ok(Value::Err(Box::new(syncx_err("Full"))))
                }
            }
            "__syncx_eg_sem_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.egs[id].sem_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.egs[id].sem_chan = Some(c);
                ok(Value::Chan(c))
            }
            "__syncx_eg_wait_chan" => {
                let id = Self::syncx_id(&args[0])?;
                let mut slot = self.syncx.egs[id].wait_chan;
                let c = self.ensure_chan(&mut slot, 64, Policy::DropOldest);
                self.syncx.egs[id].wait_chan = Some(c);
                if self.syncx.egs[id].active == 0 {
                    self.syncx_notify_chan(c);
                }
                ok(Value::Chan(c))
            }
            "__syncx_eg_ok" => {
                let id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && self.syncx.released_tokens.insert(tok) {
                    let (sc, wc, done) = {
                        let eg = &mut self.syncx.egs[id];
                        eg.active = eg.active.saturating_sub(1);
                        (eg.sem_chan, eg.wait_chan, eg.active == 0)
                    };
                    if let Some(c) = sc {
                        self.syncx_notify_chan(c);
                    }
                    if done {
                        if let Some(c) = wc {
                            self.syncx_notify_chan(c);
                        }
                    }
                }
                ok(Value::Unit)
            }
            "__syncx_eg_fail" => {
                let id = Self::syncx_id(&args[0])?;
                let tok = Self::syncx_token(&args[0]).unwrap_or(0);
                if tok != 0 && self.syncx.released_tokens.insert(tok) {
                    let (sc, wc, done, fire_ch) = {
                        let eg = &mut self.syncx.egs[id];
                        let mut fire_ch = 0;
                        if eg.first_err.is_none() {
                            eg.first_err = Some(args[1].clone());
                            fire_ch = eg.cancel_h;
                        }
                        eg.active = eg.active.saturating_sub(1);
                        (eg.sem_chan, eg.wait_chan, eg.active == 0, fire_ch)
                    };
                    if fire_ch > 0 {
                        self.ctx_cancel_fire(fire_ch);
                    }
                    if let Some(c) = sc {
                        self.syncx_notify_chan(c);
                    }
                    if done {
                        if let Some(c) = wc {
                            self.syncx_notify_chan(c);
                        }
                    }
                }
                ok(Value::Unit)
            }
            "__syncx_eg_wait" => {
                let id = Self::syncx_id(&args[0])?;
                match self.syncx.egs[id].first_err.clone() {
                    Some(e) => ok(Value::Err(Box::new(e))),
                    None => ok(Value::Ok(Box::new(Value::Unit))),
                }
            }
            _ => Err(format!("unknown compiler intrinsic `{}`", name)),
        }
    }

    /// Run riverflow `me` until it suspends, finishes or fails.
    fn run_task(&mut self, me: usize) -> Step {
        let mut frames = std::mem::take(&mut self.tasks[me].frames);
        let start = self.tasks[me].start.take();
        if self.forced(me) {
            // Cancelled before it ran, or while blocked: unwind instead of resuming (R-CAN-1).
            if let Some(args) = start {
                // Never ran (lane 522, B-1209): bind the arguments the first step would have bound, so the unwind below
                // runs each resource's `on_unwind` as it does for a riverflow cancelled at its first suspension (R-OWN-9).
                let name = self.tasks[me].name.clone();
                if let Err(msg) = self.enter(&mut frames, &name, args, Entry::Plain) {
                    return Step::Failed(msg);
                }
            }
            self.begin_unwind(me, &mut frames);
        } else if let Some(args) = start {
            let name = self.tasks[me].name.clone();
            if let Err(msg) = self.enter(&mut frames, &name, args, Entry::Plain) {
                return Step::Failed(msg);
            }
        }
        let step = if self.mir.is_some() { self.exec_mir(me, &mut frames) } else { self.exec(me, &mut frames) };
        if matches!(step, Step::Failed(_)) {
            self.close_frames(&mut frames);
        }
        self.tasks[me].frames = frames;
        step
    }

    fn exec(&mut self, me: usize, frames: &mut Vec<Frame>) -> Step {
        let code = std::rc::Rc::clone(&self.code);
        loop {
            // The deadline of a running `on_unwind` (R-OWN-9): when it runs out, the unwind is abandoned.
            let expired = match self.tasks[me].unwinding.as_mut() {
                Some(u) => match u.budget {
                    Some(b) if b <= 0 => true,
                    Some(b) => {
                        u.budget = Some(b - 1);
                        false
                    }
                    None => false,
                },
                None => false,
            };
            if expired {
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
            let pc = frame.pc;
            frame.pc = pc + 1;
            let func = frame.func;
            let op = &code[func].ops[pc];
            self.ops += 1;
            if self.ops % 4096 == 0 {
                if let Some(d) = self.deadline {
                    if std::time::Instant::now() >= d {
                        self.timed_out = true;
                        return Step::Failed(timeout_msg(me, &code[func].name, "the unit ran past --timeout-ms"));
                    }
                }
            }

            match op {
                Op::Push(v) => top(frames).stack.push(fast_clone(v)),
                Op::Load(slot) => {
                    let f = top(frames);
                    let v = fast_clone(&f.env[*slot]);
                    f.stack.push(v);
                }
                Op::LoadStatic(idx) => {
                    let v = self.statics[*idx].1.clone();
                    top(frames).stack.push(v);
                }
                Op::Fail(msg) => return Step::Failed(msg.clone()),
                Op::Bind(slot) => {
                    let f = top(frames);
                    let v = pop(f);
                    f.env[*slot] = v;
                }
                Op::BindPair(a, b) => {
                    let f = top(frames);
                    let v = pop(f);
                    match &v {
                        Value::Record(tn, fs) if tn == "WatchPair" => {
                            let id = fs.iter().find_map(|(k, x)| (k == "id").then_some(x.clone())).unwrap_or(Value::Int(0));
                            f.env[*a] = Value::Record("WatchTx".to_string(), vec![("id".to_string(), id.clone())]);
                            f.env[*b] = Value::Record("WatchRx".to_string(), vec![("id".to_string(), id), ("sub_id".to_string(), Value::Int(0))]);
                        }
                        Value::Record(tn, fs) if tn == "OneshotPair" => {
                            let id = fs.iter().find_map(|(k, x)| (k == "id").then_some(x.clone())).unwrap_or(Value::Int(0));
                            self.serial += 1;
                            let s_tx = self.serial;
                            self.serial += 1;
                            let s_rx = self.serial;
                            f.env[*a] = Value::Record(
                                "OneshotTx".to_string(),
                                vec![("id".to_string(), id.clone()), (SERIAL.to_string(), Value::Int(s_tx as i128))],
                            );
                            f.env[*b] = Value::Record(
                                "OneshotRx".to_string(),
                                vec![("id".to_string(), id), (SERIAL.to_string(), Value::Int(s_rx as i128))],
                            );
                        }
                        Value::Record(tn, fs) if tn == "BroadcastPair" => {
                            let id = fs.iter().find_map(|(k, x)| (k == "id").then_some(x.clone())).unwrap_or(Value::Int(0));
                            let sub_id = fs.iter().find_map(|(k, x)| (k == "sub_id").then_some(x.clone())).unwrap_or(Value::Int(0));
                            f.env[*a] = Value::Record("BroadcastTx".to_string(), vec![("id".to_string(), id.clone())]);
                            f.env[*b] = Value::Record("BroadcastRx".to_string(), vec![("id".to_string(), id), ("sub_id".to_string(), sub_id)]);
                        }
                        _ => {
                            f.env[*a] = fast_clone(&v);
                            f.env[*b] = v;
                        }
                    }
                }
                Op::TakeVar(slot, back) => {
                    let f = top(frames);
                    let v = std::mem::replace(&mut f.env[*slot], Value::Unit);
                    let at = f.stack.len() - back;
                    f.stack.insert(at, Value::VarArg(*slot, Box::new(v)));
                }
                Op::Move { slot, is_borrow } => {
                    // A resource leaves its binding: the slot is emptied, so unwinding skips it (R-OWN-9).
                    // A borrowed parameter is not owned, so it is only read here.
                    let f = top(frames);
                    let s = &mut f.env[*slot];
                    let v = fast_clone(s);
                    if (holds_serial(&v) || holds_handle(&v)) && !*is_borrow {
                        *s = Value::Unit;
                    }
                    f.stack.push(v);
                }
                Op::Decode { target, fields } => {
                    let raw = pop(top(frames));
                    top(frames).stack.push(decode_value(target, fields, &raw));
                }
                Op::Destructure(fields) => match pop(top(frames)) {
                    Value::Record(_, fs) => {
                        let f = top(frames);
                        for (name, slot) in fields {
                            match fs.iter().find(|(k, _)| k == name) {
                                Some((_, x)) => f.env[*slot] = x.clone(),
                                None => return Step::Failed(format!("no field `{}` to destructure", name)),
                            }
                        }
                    }
                    other => return Step::Failed(format!("destructuring a non-struct {}", other)),
                },
                Op::Pop => {
                    pop(top(frames));
                    self.drain_detached(me);
                }
                Op::PopEnv(base, count) => {
                    clear_env(&mut top(frames).env[*base..*base + *count], 0);
                    self.drain_detached(me);
                }
                Op::NewArena { budgeted } => {
                    let budget = if *budgeted {
                        match pop(top(frames)) {
                            Value::Int(n) => Some(n as u64),
                            other => return Step::Failed(format!("arena budget is not an Int: {}", other)),
                        }
                    } else {
                        None
                    };
                    self.arenas.push(ArenaState { budget, used: 0, closed: false });
                    let f = top(frames);
                    f.arenas.push(self.arenas.len() - 1);
                    f.stack.push(Value::Arena(self.arenas.len() - 1));
                }
                Op::EndArena(slot) => {
                    let f = top(frames);
                    let keep = f.arenas.len().saturating_sub(1);
                    close_to(&mut self.arenas, f, keep);
                    f.env[*slot] = Value::Unit;
                    self.drain_detached(me);
                }
                Op::ArenaCharge { plan } => {
                    let arena = match pop(top(frames)) {
                        Value::Arena(a) if self.arenas[a].closed => return Step::Failed(ARENA_CLOSED_MSG.to_string()),
                        Value::Arena(a) => a,
                        other => return Step::Failed(format!("`new_in` expects an arena, got {}", other)),
                    };
                    let size = match top(frames).stack.last() {
                        Some(Value::Record(_, fields)) => plan.size(|f| match fields.iter().find(|(n, _)| n == f) {
                            Some((_, Value::Str(s))) => s.len() as u64,
                            Some((_, Value::Bytes(b))) => b.data.len() as u64,
                            _ => 0,
                        }),
                        _ => plan.size(|_| 0),
                    };
                    if let Err(msg) = self.charge(arena, size) {
                        return Step::Failed(msg);
                    }
                }
                Op::Neg(ty) => {
                    let r = match pop(top(frames)) {
                        Value::Float(x) => Ok(Value::Float(-x)),
                        Value::Int(n) => checked_int(-n, *ty, "integer overflow").map(Value::Int),
                        other => Err(format!("cannot negate {}", other)),
                    };
                    match r {
                        Ok(v) => top(frames).stack.push(v),
                        Err(m) => return Step::Failed(m),
                    }
                }
                Op::Bin(bop, ty) => {
                    let f = top(frames);
                    let r = pop(f);
                    let l = pop(f);
                    if let (Value::Int(a), Value::Int(b)) = (&l, &r) {
                        if let Some(v) = int_fast(*bop, *ty, *a, *b) {
                            f.stack.push(v);
                            continue;
                        }
                    }
                    if matches!(bop, BinOp::Eq | BinOp::NotEq) {
                        if let Err(m) = self.check_live_deep(&l).and_then(|_| self.check_live_deep(&r)) {
                            return Step::Failed(m);
                        }
                    }
                    match binary(*bop, *ty, l, r) {
                        Ok(v) => top(frames).stack.push(v),
                        Err(m) => return Step::Failed(m),
                    }
                }
                Op::Unwrap(after) => match pop(top(frames)) {
                    Value::Ok(v) => {
                        let f = top(frames);
                        f.stack.push(*v);
                        f.pc = *after;
                    }
                    Value::Err(v) => top(frames).stack.push(*v),
                    other => return Step::Failed(format!("`?` applied to a non-Result value {}", other)),
                },
                Op::EarlyErr => {
                    let v = pop(top(frames));
                    self.err_exit(me, frames, v);
                }
                Op::JumpIfNot(target) => match pop(top(frames)) {
                    Value::Bool(true) => {}
                    Value::Bool(false) => top(frames).pc = *target,
                    other => return Step::Failed(format!("`if` condition is not a Bool: {}", other)),
                },
                Op::Jump(target) => top(frames).pc = *target,
                Op::Return => {
                    let v = pop(top(frames));
                    self.pop_frame(me, frames, v);
                }
                Op::Call { name, argc } => {
                    let args = take_args(top(frames), *argc);
                    let kind = self.call_kind[func][pc];
                    let answer = match kind {
                        CALL_USER => Ok(Builtin::User(args)),
                        CALL_BUILTIN_NOGUARD => self.builtin_dispatch(me, name, false, args),
                        CALL_BUILTIN | CALL_BUILTIN_DEEP => {
                            let guard = if kind == CALL_BUILTIN { self.check_live(&args) } else { args.iter().try_for_each(|a| self.check_live_deep(a)) };
                            match guard {
                                Ok(()) => self.builtin_dispatch(me, name, false, args),
                                Err(m) => Err(m),
                            }
                        }
                        _ => {
                            let named = crate::checker::is_builtin_name(name);
                            let defined = self.fn_index.contains_key(name.as_str());
                            if named && !defined {
                                self.call_kind[func][pc] = if DEEP_GUARD_BUILTINS.contains(&name.as_str()) {
                                    CALL_BUILTIN_DEEP
                                } else if name == "__bench" {
                                    CALL_BUILTIN_NOGUARD
                                } else {
                                    CALL_BUILTIN
                                };
                            }
                            self.builtin(me, name, args)
                        }
                    };
                    match answer {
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
                            // Retry this same call on resume: rewind to it and restore its operands.
                            let f = top(frames);
                            f.pc = pc;
                            f.stack.extend(args);
                            return Step::Suspended;
                        }
                        Ok(Builtin::User(args)) => {
                            if kind == CALL_UNKNOWN && self.fn_index.contains_key(name.as_str()) {
                                self.call_kind[func][pc] = CALL_USER;
                            }
                            // R-CAN-2: function entry is a cancellation point.
                            if self.forced(me) {
                                self.begin_unwind_with_args(me, frames, &args);
                                continue;
                            }
                            if let Err(m) = self.enter(frames, name, args, Entry::Plain) {
                                return Step::Failed(m);
                            }
                        }
                        Err(m) => return Step::Failed(m),
                    }
                }
                Op::TailCall { argc, extra, callee, .. } => {
                    // The skipped operations are paid when the frame returns (`pop_frame`): `ops` and the deadline then
                    // count what the plain call costs (`ops` is compared across the AST and MIR engines, and MIR
                    // does not reuse frames).
                    top(frames).owed += *extra as i64;
                    let args = take_args(top(frames), *argc);
                    // R-CAN-2: function entry is a cancellation point, as for any call.
                    if self.forced(me) {
                        self.begin_unwind_with_args(me, frames, &args);
                        continue;
                    }
                    let cur = top(frames).func;
                    let func = if self.code[cur].name == *callee {
                        cur
                    } else {
                        match self.fn_index.get(callee.as_str()) {
                            Some(i) => *i,
                            None => return Step::Failed(format!("unknown function `{}`", callee)),
                        }
                    };
                    let f = top(frames);
                    f.func = func;
                    let nslots = self.code[func].nslots;
                    f.env.clear();
                    f.env.extend(args);
                    f.env.resize(nslots, Value::Unit);
                    f.pc = 0;
                    f.stack.clear();
                    f.tries.clear();
                    f.loops.clear();
                    f.withs.clear();
                    f.var_back.clear();
                    self.drain_detached(me);
                }
                Op::Spawn { name, argc } => {
                    let args = take_args(top(frames), *argc);
                    let id = self.spawn(me, name, args);
                    let h = self.spawn_handle(id);
                    top(frames).stack.push(h);
                }
                Op::Join => {
                    let h = pop(top(frames));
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
                        // Wait, then retry the join with the same handle.
                        let f = top(frames);
                        f.pc = pc;
                        f.stack.push(Value::Handle(hr));
                        self.suspend_on(me, Wait::Join(t));
                        return Step::Suspended;
                    }
                }
                Op::MkRecord { name, fields } => {
                    let f = top(frames);
                    let vals = take_args(f, fields.len());
                    let mut named: Vec<(String, Value)> = fields.iter().cloned().zip(vals).collect();
                    // A field not written is unset (a `Cell` starts unset, R-REG-5); the checker rejects
                    // a literal that omits a field it needs.
                    // The fields are kept in declaration order (DECISIONS.md 22.1): display and `==`
                    // do not depend on the order the literal wrote them.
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
                    f.stack.push(Value::Record(name.clone(), named));
                }
                Op::MkVariant { ty, name, argc } => {
                    let f = top(frames);
                    let payload = take_args(f, *argc);
                    f.stack.push(Value::variant(ty.clone(), name.clone(), payload));
                }
                Op::Field(name) => {
                    let v = pop(top(frames));
                    let found = match v {
                        Value::Record(_, fs) => fs.into_iter().find(|(k, _)| k == name).map(|(_, x)| x),
                        other => return Step::Failed(format!("field `{}` read from {}", name, other)),
                    };
                    match found {
                        Some(x) => top(frames).stack.push(x),
                        None => return Step::Failed(format!("no field `{}`", name)),
                    }
                }
                Op::CellGet => {
                    let v = pop(top(frames));
                    if let Value::Unset = v {
                        return Step::Failed("Cell read before it is set".to_string());
                    }
                    top(frames).stack.push(v);
                }
                Op::Mutate { slot, name, path, argc } => {
                    let f = top(frames);
                    let args = take_args(f, *argc);
                    // The guard, like the MIR executor: the arguments and the buffer being changed.
                    let live = self.check_live(&args).and_then(|_| self.check_live(std::slice::from_ref(&f.env[*slot])));
                    if let Err(msg) = live {
                        return Step::Failed(msg);
                    }
                    let buf = match mut_field_path(&mut f.env[*slot], path) {
                        Some(b) => b,
                        None => return Step::Failed(format!("`{}` has no field `{}`", name, path.join("."))),
                    };
                    let result = if name == "__arvec_push_in" {
                        let a = match args.first() {
                            Some(Value::Arena(a)) => *a,
                            Some(other) => return Step::Failed(format!("`__arvec_push_in` expects an arena, got {}", other)),
                            None => return Step::Failed("`__arvec_push_in` expects an arena and a value".to_string()),
                        };
                        let elem = match args.get(1) {
                            Some(v) => v.clone(),
                            None => return Step::Failed("`__arvec_push_in` expects a value".to_string()),
                        };
                        let cur_len = match buf {
                            Value::Vec(items) => items.len(),
                            other => return Step::Failed(format!("`__arvec_push_in` expects a Vec, got {}", other)),
                        };
                        if cur_len == 0 || (cur_len >= 4 && cur_len.is_power_of_two()) {
                            let next_cap = if cur_len == 0 { 4 } else { cur_len * 2 };
                            if let Err(msg) = self.charge(a, (next_cap as u64) * arvec_elem_bytes(&elem)) {
                                return Step::Failed(msg);
                            }
                        }
                        let buf2 = match mut_field_path(&mut top(frames).env[*slot], path) {
                            Some(b) => b,
                            None => return Step::Failed(format!("`{}` has no field `{}`", name, path.join("."))),
                        };
                        vec_mutate(buf2, "vec_push", vec![elem])
                    } else if crate::checker::is_host_builtin(name) {
                        self.host_mutate(me, name, args, buf)
                    } else if name == "bytes_put_text_int" {
                        bytes_put_text_int(buf, args)
                    } else if matches!(name.as_str(), "vec_push" | "vec_pop" | "vec_swap" | "vec_clear") {
                        vec_mutate(buf, name, args)
                    } else {
                        bytes_mutate(buf, name, args).map(|()| Value::Unit)
                    };
                    match result {
                        Ok(v) => top(frames).stack.push(v),
                        Err(msg) => return Step::Failed(msg),
                    }
                }
                Op::Index(name) => {
                    let f = top(frames);
                    let idx = pop(f);
                    let base = pop(f);
                    match vec_index(&base, &idx, name) {
                        Ok(x) => top(frames).stack.push(x),
                        Err(msg) => return Step::Failed(msg),
                    }
                }
                Op::SetIndex { slot, var, vec_path, path } => {
                    let f = top(frames);
                    let value = pop(f);
                    let idx = pop(f);
                    let target = match mut_field_path(&mut f.env[*slot], vec_path) {
                        Some(v) => v,
                        None => return Step::Failed(format!("`{}` has no Vec at `{}`", var, vec_path.join("."))),
                    };
                    if let Err(msg) = vec_set(target, &idx, var, path, value) {
                        return Step::Failed(msg);
                    }
                    self.drain_detached(me);
                }
                Op::VecLit(n) => {
                    let items = take_args(top(frames), *n);
                    top(frames).stack.push(Value::vec(items));
                }
                Op::SetPath { slot, var, path } => {
                    let f = top(frames);
                    let value = pop(f);
                    if !set_path(&mut f.env[*slot], path, value) {
                        return Step::Failed(format!("cannot assign field `{}` of `{}`", path.join("."), var));
                    }
                    self.drain_detached(me);
                }
                Op::Close => {
                    let v = pop(top(frames));
                    let r = self.close_value(v);
                    top(frames).stack.push(r);
                }
                Op::BindWith(slot) => {
                    let f = top(frames);
                    let v = pop(f);
                    f.env[*slot] = v;
                    f.withs.push(*slot);
                }
                Op::WithClose { mode, after } => {
                    let f = top(frames);
                    let at = match f.withs.last() {
                        Some(a) => *a,
                        None => return Step::Failed("a `with` close with no open `with` block".to_string()),
                    };
                    let v = std::mem::replace(&mut f.env[at], Value::Unit);
                    let r = if holds_serial(&v) { self.close_value(v) } else { Value::Ok(Box::new(Value::Unit)) };
                    let f = top(frames);
                    // A `return` of an `Err` keeps its error and drops the close result (R-OWN-12).
                    let kept = *mode == WithMode::Ret && matches!(f.stack.last(), Some(Value::Err(_)));
                    match r {
                        Value::Err(e) if !kept => f.stack.push(*e),
                        _ => {
                            f.withs.pop();
                            f.pc = *after;
                        }
                    }
                    self.drain_detached(me);
                }
                Op::WithErr => {
                    let f = top(frames);
                    let v = pop(f);
                    let at = f.withs.pop().unwrap_or(0);
                    // The error leaves as `?` at the `with` does: a `try` opened inside the block is not where it goes.
                    while f.tries.last().map_or(false, |t| t.env > at) {
                        f.tries.pop();
                    }
                    self.err_exit(me, frames, v);
                }
                Op::TryBegin { env, end } => {
                    let f = top(frames);
                    let mark = TryMark { env: *env, stack: f.stack.len(), end: *end, loops: f.loops.len(), arenas: f.arenas.len() };
                    f.tries.push(mark);
                }
                Op::TryEnd => {
                    top(frames).tries.pop();
                }
                Op::SetVar(slot) => {
                    let f = top(frames);
                    let v = pop(f);
                    f.env[*slot] = v;
                    self.drain_detached(me);
                }
                Op::LoopEnter(env) => {
                    let f = top(frames);
                    let depth = (f.stack.len(), *env, f.tries.len(), f.arenas.len());
                    f.loops.push(depth);
                }
                Op::Break(target) => {
                    let f = top(frames);
                    let (stack, env, tries, arenas) = match f.loops.last() {
                        Some(d) => *d,
                        None => return Step::Failed("`break` outside a loop".to_string()),
                    };
                    f.stack.truncate(stack);
                    forget_withs(f, env);
                    clear_env(&mut f.env, env);
                    f.tries.truncate(tries);
                    close_to(&mut self.arenas, f, arenas);
                    f.pc = *target;
                    self.drain_detached(me);
                }
                Op::LoopExit => {
                    top(frames).loops.pop();
                }
                Op::Continue(target) => {
                    let f = top(frames);
                    let (stack, env, tries, arenas) = match f.loops.last() {
                        Some(d) => *d,
                        None => return Step::Failed("`continue` outside a loop".to_string()),
                    };
                    f.stack.truncate(stack);
                    forget_withs(f, env);
                    clear_env(&mut f.env, env);
                    f.tries.truncate(tries);
                    close_to(&mut self.arenas, f, arenas);
                    f.pc = *target;
                    self.drain_detached(me);
                }
                Op::Not => {
                    let f = top(frames);
                    match pop(f) {
                        Value::Bool(b) => f.stack.push(Value::Bool(!b)),
                        other => return Step::Failed(format!("`!` needs a Bool, found {}", other)),
                    }
                }
                Op::BitNot(ty) => {
                    let f = top(frames);
                    match pop(f) {
                        Value::Int(a) => f.stack.push(Value::Int(bit_not(a, *ty))),
                        other => return Step::Failed(format!("`~` needs an integer, found {}", other)),
                    }
                }
                Op::ShortCircuit { or, target } => {
                    let f = top(frames);
                    match pop(f) {
                        Value::Bool(b) => {
                            if b == *or {
                                f.stack.push(Value::Bool(b));
                                f.pc = *target;
                            }
                        }
                        other => return Step::Failed(format!("`&&` and `||` need Bool operands, found {}", other)),
                    }
                }
                Op::Arm { scrut, emptied, pat, next } => {
                    let f = top(frames);
                    let v = f.env[*scrut].clone();
                    let mut moved_out = false;
                    match pat {
                        ArmPat::Any => {}
                        ArmPat::Whole(slot) => {
                            moved_out = holds_serial(&v);
                            f.env[*slot] = v;
                        }
                        ArmPat::Variant { name, binds } => {
                            let (vname, payload): (String, Vec<Value>) = match v {
                                Value::Variant(_, vn, ps) => (vn, std::rc::Rc::try_unwrap(ps).map(|tv| tv.vals).unwrap_or_else(|shared| shared.vals.clone())),
                                Value::Ok(p) => ("Ok".to_string(), vec![*p]),
                                Value::Err(p) => ("Err".to_string(), vec![*p]),
                                other => return Step::Failed(format!("`match` on a non-enum value {}", other)),
                            };
                            if vname != *name {
                                f.pc = *next;
                            } else {
                                for (b, val) in binds.iter().zip(payload) {
                                    if let Some(slot) = b {
                                        moved_out |= holds_serial(&val);
                                        f.env[*slot] = val;
                                    }
                                }
                            }
                        }
                    }
                    if moved_out {
                        for &i in emptied {
                            f.env[i] = Value::Unit;
                        }
                    }
                    self.drain_detached(me);
                }
                Op::MatchFail => return Step::Failed("no `match` arm matched".to_string()),
                Op::Select { arms, targets } => {
                    let mut n_ops = 0usize;
                    for a in arms {
                        n_ops += match a {
                            OpSelectArm::Recv | OpSelectArm::CtxDone | OpSelectArm::After => 1,
                            OpSelectArm::Send => 2,
                            OpSelectArm::Default => 0,
                        };
                    }
                    let hdr_vals = take_args(top(frames), n_ops);
                    let has_default = arms.contains(&OpSelectArm::Default);
                    if !has_default && self.forced(me) {
                        self.begin_unwind_with_args(me, frames, &hdr_vals);
                        continue;
                    }
                    match self.eval_select(me, arms, &hdr_vals) {
                        Ok(Some((win_idx, payload))) => {
                            if matches!(arms[win_idx], OpSelectArm::Recv | OpSelectArm::CtxDone) {
                                top(frames).stack.push(payload);
                            }
                            top(frames).pc = targets[win_idx];
                            self.drain_detached(me);
                        }
                        Ok(None) => {
                            let f = top(frames);
                            f.pc = pc;
                            f.stack.extend(hdr_vals);
                            return Step::Suspended;
                        }
                        Err(m) => return Step::Failed(m),
                    }
                }
            }
        }
    }

    fn finish(&mut self, id: usize) {
        self.tasks[id].status = Status::Done;
        if self.tasks[id].unwinding.is_some() {
            let after = if self.tasks[id].failed { "failure" } else { "cancellation" };
            self.log(format!("riverflow {} finishes after {}", id, after));
        } else {
            self.log(format!("riverflow {} finishes", id));
        }
        if id == 0 {
            self.drain_detached(0);
            // Root finished: the program ends. Unfinished riverflows are abandoned, not joined.
            for i in 1..self.tasks.len() {
                if self.tasks[i].status != Status::Done {
                    self.tasks[i].status = Status::Done;
                    self.log(format!("riverflow {} abandoned at exit", i));
                }
            }
            self.halted = true;
        } else {
            self.hand_on_woken(); // lane 470 (B-838): a woken sender that finishes without sending passes its slot on
            self.wake_done();
            if let Some(st) = self.tasks[id].race.take() {
                for s in st.ids {
                    if Some(s) != st.winner && !self.tasks[s].joined {
                        self.tasks[s].detached = true;
                        if self.tasks[s].status == Status::Done {
                            self.unwind_abandoned_result(id, s);
                        }
                    }
                }
            }
            self.drain_detached(id);
            if self.tasks[id].detached && !self.tasks[id].joined {
                self.unwind_abandoned_result(id, id);
            }
            self.dispatch(id);
        }
    }

    fn fail(&mut self, id: usize, msg: String) {
        let fname = self.tasks[id].name.clone();
        // The main program is riverflow 0: its stop is named by the function only (layer 0 to 3 text has no riverflow).
        // A timeout names the function that was running (B-800), so it arrives with its prefix already made.
        let error = if msg.starts_with(RUNTIME_ERROR_IN) {
            msg.clone()
        } else if id == 0 {
            format!("runtime error in `{}`: {}", fname, msg)
        } else {
            format!("runtime error in riverflow {} (`{}`): {}", id, fname, msg)
        };
        self.log(format!("riverflow {} fails: {}", id, msg));
        // Lane 284 (F1, F3): a failure in main ends the run (so does the runner's deadline); any other ends only its
        // riverflow, which unwinds like a cancelled one and then finishes. An on_unwind that fails is abandoned like one
        // past its deadline (F4): its frames go and the next one starts.
        if id == 0 || self.timed_out {
            self.error = Some(error);
            self.halted = true;
            return;
        }
        self.failures.push(error);
        let mut frames = std::mem::take(&mut self.tasks[id].frames);
        if let Some(u) = self.tasks[id].unwinding.as_mut() {
            u.budget = None;
            self.close_host_in_frames(&frames);
            frames.clear();
        } else {
            self.tasks[id].failed = true;
            self.unwind_failed(id, &mut frames);
        }
        self.tasks[id].frames = frames;
    }
}

/// The error `send` returns on a full channel under the Fail policy (R-CHN-4).
fn full_error() -> Value {
    Value::variant("Full", "Full", Vec::new())
}

/// The value of `decode[T](raw)` (R-DER-7). The raw text is `name=value;` pairs; each declared field
/// of `T` is read by its type (`Int`, `Bool`, `Float`, a fixed-width integer, else `Str`). A missing or ill-typed field
/// is `Err`. A fixed-width integer parses as an integer and must lie in the width's range (DECISIONS.md 24.2).
fn decode_value(target: &str, fields: &[(String, String)], raw: &Value) -> Value {
    let text = match raw {
        Value::Str(t) => t.clone(),
        _ => return Value::Err(Box::new(Value::variant("DecodeError", "Malformed", Vec::new()))),
    };
    let pairs: Vec<(&str, &str)> = text.split(';').filter_map(|kv| kv.split_once('=')).collect();
    let mut out = Vec::new();
    for (name, ty) in fields {
        let raw_field = match pairs.iter().find(|(k, _)| k == name) {
            Some((_, v)) => *v,
            None => return Value::Err(Box::new(Value::variant("DecodeError", "Missing", Vec::new()))),
        };
        let v = match ty.as_str() {
            "Int" => match raw_field.parse::<i64>() {
                Ok(n) => Value::Int(n as i128),
                Err(_) => return Value::Err(Box::new(Value::variant("DecodeError", "Malformed", Vec::new()))),
            },
            w if int_ty_named(w).is_some() => {
                let (lo, hi) = int_ty_named(w).expect("checked above").range();
                match raw_field.parse::<i128>() {
                    Ok(n) if lo <= n && n <= hi => Value::Int(n),
                    _ => return Value::Err(Box::new(Value::variant("DecodeError", "Malformed", Vec::new()))),
                }
            }
            "Bool" => match raw_field {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Value::Err(Box::new(Value::variant("DecodeError", "Malformed", Vec::new()))),
            },
            // A Float field reads the RFC 8259 number text of parse_float (R-FLT-6); any other text is Malformed.
            "Float" => match json_float(raw_field.as_bytes()) {
                Some(x) => Value::Float(x),
                None => return Value::Err(Box::new(Value::variant("DecodeError", "Malformed", Vec::new()))),
            },
            _ => Value::Str(raw_field.to_string()),
        };
        out.push((name.clone(), v));
    }
    Value::Ok(Box::new(Value::Record(target.to_string(), out)))
}

/// The fixed-width integer type named `name` (`Int8` and the rest), or None.
fn int_ty_named(name: &str) -> Option<IntTy> {
    Some(match name {
        "Int8" => IntTy::Int8,
        "Int16" => IntTy::Int16,
        "Int32" => IntTy::Int32,
        "Int64" => IntTy::Int64,
        "UInt8" => IntTy::UInt8,
        "UInt16" => IntTy::UInt16,
        "UInt32" => IntTy::UInt32,
        "UInt64" => IntTy::UInt64,
        _ => return None,
    })
}

/// The depth rule's levels from `CAIMAN_STACK_MB` (read once, when the scheduler is built).
fn stack_levels() -> usize {
    levels_for(std::env::var("CAIMAN_STACK_MB").ok().as_deref())
}

/// The levels for a `CAIMAN_STACK_MB` value: C `atol` (leading whitespace, sign, leading digits); a value that is not
/// above zero, or unset, means 128 MB. L = (S - 262144 - 4096) / 128 with S in bytes.
fn levels_for(env: Option<&str>) -> usize {
    let t = env.unwrap_or("").trim_start();
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let n = digits
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .fold(0u64, |acc, b| acc.saturating_mul(10).saturating_add((b - b'0') as u64));
    let mb = if neg || n == 0 { 128 } else { n };
    let s = mb.saturating_mul(1_048_576);
    (s.saturating_sub(262_144 + 4_096) / 128) as usize
}

fn new_task(name: &str, start: Option<Vec<Value>>) -> Task {
    Task {
        name: name.to_string(),
        status: Status::Ready,
        frames: Vec::new(),
        start,
        cancelled: false,
        unwinding: None,
        failed: false,
        result: None,
        detached: false,
        joined: false,
        race: None,
        queued: false,
        wait_seq: 0,
        select_deadline_ns: None,
        select_wake_tick: None,
        select_after_deadline_ns: None,
        select_after_wake_tick: None,
        select_cancel_fired: false,
        ctx_cancel_latched: false,
        select_val: None,
    }
}

/// The simulated host I/O of the interpreter (DECISIONS.md 25.4). Files are in memory and last for the run;
/// a socket is not simulated, so a socket call returns `Err(IoError)` and the trace says why (R-IO-2).
#[derive(Default)]
struct HostSim {
    /// The simulated file contents, by path. `file_open` creates an empty file when there is none.
    files: BTreeMap<String, Vec<u8>>,
    /// The handles opened so far: the path each one names, `None` once it is closed.
    handles: Vec<Option<String>>,
    /// The handles opened by `file_open_read`: writes on them return `Err(IoError)` (R-IO-1; the C
    /// backend opens them with O_RDONLY).
    read_only: std::collections::BTreeSet<usize>,
    /// The handles opened on a directory by `file_open_read` (B-1391): `file_read_at` fails with `Failed` (EISDIR).
    dir_handles: std::collections::BTreeSet<usize>,
    /// The command-line arguments after the program file, for `arg(i)`.
    args: Vec<String>,
    /// The directories made by `dir_create`, by normalized path (lane 074). A directory also exists as an implicit
    /// ancestor of a file or another directory, so `file_create` never needs its parent made first.
    dirs: std::collections::BTreeSet<String>,
    /// The modification time (ms since the Unix epoch) of each file, by path (lane 074).
    mtimes: BTreeMap<String, i64>,
    /// How many files `file_unlink` has detached. The content of a detached file is kept under a key that a
    /// directory listing never shows, so open handles still read it (POSIX unlink).
    detached: usize,
    /// The directory locks of `dir_lock` (lane 075): the lock key (the path text without a leading `./` or a trailing
    /// `/`) to the handle that holds it. A lock is held while that handle is open; closing the File releases it. A
    /// symlink or a `..` naming the same directory is not recognised (documented divergence from the kernel's flock).
    locks: BTreeMap<String, usize>,
}

/// A host path with repeated and trailing `/` removed (lane 074); a lone `/` stays. No `.` or `..` is resolved.
fn norm_path(p: &str) -> String {
    let t = p.split('/').filter(|c| !c.is_empty()).collect::<Vec<_>>().join("/");
    if p.starts_with('/') { format!("/{}", t) } else { t }
}

/// The proper ancestors of a normalized path (lane 074): `a/b/c` has `a` and `a/b`, `/a` has `/`.
fn path_ancestors(p: &str) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    if p.starts_with('/') && p != "/" {
        out.insert("/".to_string());
    }
    for (i, c) in p.char_indices() {
        if c == '/' && i > 0 {
            let a = norm_path(&p[..i]);
            if !a.is_empty() && a != "/" {
                out.insert(a);
            }
        }
    }
    out.into_iter().collect()
}

/// The limits of the kernel the interpreter models (lane 370, DECISIONS 117.370): Linux NAME_MAX, the longest name a path may
/// hold, and PATH_MAX minus the final NUL, the longest path. Measured on the lane host: 255 and 4,095 bytes pass, 256 and
/// 4,096 give ENAMETOOLONG (C answers `Err(Failed)`). Other systems and the portable layer have other limits.
const HOST_NAME_MAX: usize = 255;
const HOST_PATH_MAX: usize = 4095;

/// Whether the kernel refuses `raw` with ENAMETOOLONG: a name over `HOST_NAME_MAX` bytes, or a whole path over
/// `HOST_PATH_MAX` bytes, counted on the string as given (before `norm_path`, as the kernel counts the string it gets).
fn path_too_long(raw: &str) -> bool {
    raw.len() > HOST_PATH_MAX || raw.split('/').any(|c| c.len() > HOST_NAME_MAX)
}

/// Where `dir_create` stops on a path that is too long: C makes each level from the top (the prefix before each `/`, then
/// the whole path), so the levels before the first one over a limit exist. `None` when no level is over a limit; else the
/// length of the longest prefix that passes (0 when the first level is already over).
fn dir_levels_ok_len(raw: &str) -> Option<usize> {
    if !path_too_long(raw) {
        return None;
    }
    let mut ok = 0;
    for (i, c) in raw.char_indices() {
        if c == '/' && i > 0 {
            if path_too_long(&raw[..i]) {
                return Some(ok);
            }
            ok = i;
        }
    }
    Some(ok)
}

/// A path resolved on the string alone (lane 370b, B-1391, B-1390): `.` and empty components dropped, `..` removed with
/// the name before it (clamped at `/` for absolute paths, or counted in `up` above the working directory for relative
/// paths). Returns the key and the key of every level walked (`a/x/../y` walks `a`, `a/x`, `a/y`; `missing/..` walks
/// `missing` then `.`). `None` for an empty path.
fn lex_key(raw: &str) -> Option<(String, Vec<String>)> {
    if raw.is_empty() {
        return None;
    }
    let abs = raw.starts_with('/');
    let mut up: usize = 0;
    let mut stack: Vec<&str> = Vec::new();
    let mut levels = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() && !abs {
                    up += 1;
                }
            }
            name => {
                stack.push(name);
                if abs {
                    levels.push(format!("/{}", stack.join("/")));
                } else if up == 0 {
                    levels.push(stack.join("/"));
                } else {
                    levels.push(format!("{}{}", "../".repeat(up), stack.join("/")));
                }
            }
        }
    }
    if abs {
        let key = if stack.is_empty() { "/".to_string() } else { format!("/{}", stack.join("/")) };
        return Some((key, levels));
    }
    if up == 0 && stack.is_empty() {
        return Some((".".to_string(), levels));
    }
    let mut parts = vec![".."; up];
    parts.extend(stack);
    Some((parts.join("/"), levels))
}

/// The key of a path in `HostSim.files` and `dirs`: `lex_key`, else `norm_path`.
fn host_key(raw: &str) -> String {
    lex_key(raw).map_or_else(|| norm_path(raw), |(k, _)| k)
}

/// What the kernel's walk of a path gives against the directories the interpreter models (lane 370b).
enum Walk {
    /// Every component resolved: the key of the path (`host_key`).
    Key(String),
    /// ENAMETOOLONG: a path over `HOST_PATH_MAX` bytes, or a name over `HOST_NAME_MAX` bytes looked up in a directory that exists.
    TooLong,
    /// ENOENT: a name (of any length) looked up below a directory nobody made, or a `..` out of one.
    NoEntry,
    /// ENOTDIR: a name looked up below a file, or a `..` out of one.
    NotDir,
}

/// Where the walk of a relative path stands after a component: in a directory, in one nobody made, or at a file.
#[derive(Clone, Copy, PartialEq)]
enum Here {
    Dir,
    Missing,
    File,
}

/// The time now in ms since the Unix epoch, for `file_mtime` (lane 074). A wall clock: the interpreter's `now` is logical.
fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl HostSim {
    /// Whether the normalized path `d` is a directory (lane 074, B-1391, B-1390): the working directory `.`, `/`, `..`
    /// ancestors, a directory made by `dir_create`, an existing host directory for an absolute path, or a proper ancestor
    /// of a file or directory. A path that is a file is never a directory.
    fn dir_exists(&self, d: &str) -> bool {
        if d.is_empty() || self.files.contains_key(d) {
            return false;
        }
        if d == "." || d == "/" || d.split('/').all(|c| c == "..") {
            return true;
        }
        if self.dirs.contains(d) {
            return true;
        }
        if d.starts_with('/') && std::path::Path::new(d).is_dir() {
            return true;
        }
        let prefix = format!("{}/", d);
        self.files.keys().chain(self.dirs.iter()).any(|k| k.len() > prefix.len() && k.starts_with(&prefix))
    }

    /// Whether `raw` ends in `/` after a file's name (`f/`): the kernel answers ENOTDIR, which is NotFound (lane 074).
    fn slash_on_file(&self, raw: &str) -> bool {
        raw.len() > 1 && raw.ends_with('/') && self.files.contains_key(&host_key(raw))
    }

    /// The kernel's walk of `raw`, folder by folder, against the directories a program can have made (lane 370, B-720, B-1119;
    /// lane 370b; B-1391; B-1390). A path over `HOST_PATH_MAX` bytes is refused before the walk. Each component is then looked up
    /// in the folder the walk is in: `.` stays, `..` leaves it (clamped at `/` for absolute paths), a name over `HOST_NAME_MAX`
    /// bytes is `TooLong` when that folder exists, and any name below a folder nobody made is `NoEntry` (below a file, `NotDir`)
    /// whatever its length, because the walk has stopped there. Absolute paths walk from `/` checking virtual directories and
    /// existing host directories (`std::path::Path::is_dir`), so creating or opening below a missing absolute parent gives `NoEntry`.
    fn walk(&self, raw: &str) -> Walk {
        if raw.is_empty() {
            return Walk::NoEntry;
        }
        if raw.len() > HOST_PATH_MAX {
            return Walk::TooLong;
        }
        let abs = raw.starts_with('/');
        let mut up: usize = 0;
        let mut stack: Vec<&str> = Vec::new();
        let mut here = Here::Dir;
        for seg in raw.split('/') {
            match seg {
                "" => {}
                "." => match here {
                    Here::Dir => {}
                    Here::Missing => return Walk::NoEntry,
                    Here::File => return Walk::NotDir,
                },
                ".." => match here {
                    Here::Dir => {
                        if stack.pop().is_none() && !abs {
                            up += 1;
                        }
                    }
                    Here::Missing => return Walk::NoEntry,
                    Here::File => return Walk::NotDir,
                },
                name => {
                    match here {
                        Here::Missing => return Walk::NoEntry,
                        Here::File => return Walk::NotDir,
                        Here::Dir => {}
                    }
                    if name.len() > HOST_NAME_MAX {
                        return Walk::TooLong;
                    }
                    stack.push(name);
                    let key = if abs {
                        format!("/{}", stack.join("/"))
                    } else if up == 0 {
                        stack.join("/")
                    } else {
                        format!("{}{}", "../".repeat(up), stack.join("/"))
                    };
                    here = if self.files.contains_key(&key) {
                        Here::File
                    } else if self.dir_exists(&key) {
                        Here::Dir
                    } else {
                        Here::Missing
                    };
                }
            }
        }
        if abs {
            return Walk::Key(if stack.is_empty() { "/".to_string() } else { format!("/{}", stack.join("/")) });
        }
        if up == 0 && stack.is_empty() {
            return Walk::Key(".".to_string());
        }
        let mut parts = vec![".."; up];
        parts.extend(stack);
        Walk::Key(parts.join("/"))
    }

    /// The cause a file create or open must fail with before it touches `files` (lane 074): a directory in the way is
    /// Failed (EISDIR), a file as a parent is NotFound (ENOTDIR). `None` when the path is free.
    fn file_path_blocked(&self, raw: &str) -> Option<&'static str> {
        let p = host_key(raw);
        if self.dir_exists(&p) {
            return Some("Failed");
        }
        if path_ancestors(&p).iter().any(|a| self.files.contains_key(a)) {
            return Some("NotFound");
        }
        None
    }

    /// `dir_create(path)`: mkdir -p. The error is the cause of `IoError` (lane 074). A level over the name or path limit is
    /// `Failed` and the levels before it are made, as in C (lane 370).
    fn dir_create(&mut self, raw: &str) -> Result<(), &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        if raw.is_empty() {
            return Err("NotFound");
        }
        if let Some(ok) = dir_levels_ok_len(raw) {
            if ok > 0 {
                self.make_levels(&raw[..ok], true)?;
            }
            return Err("Failed");
        }
        self.make_levels(raw, false)
    }

    /// The levels of `raw` made as a unit (lane 074). `parent`: the path is a parent level of a longer one, where a file in
    /// the way is NotFound (ENOTDIR) and not Failed (EEXIST), as `rt_os_mkdir_parent` answers.
    fn make_levels(&mut self, raw: &str, parent: bool) -> Result<(), &'static str> {
        // Each level C makes is a prefix of `raw`: with `.` or `..` in it, `a/x/../y` makes `a`, `a/x` and `a/y`.
        let (p, levels) = lex_key(raw).unwrap_or_else(|| (norm_path(raw), Vec::new()));
        if self.slash_on_file(raw) {
            return Err("NotFound");
        }
        // C makes a level for each prefix of `raw` that ends before a `/`; a file at one of those is a parent, ENOTDIR (NotFound),
        // and only the whole path being a file is EEXIST (Failed). Several prefixes can resolve to one file (`f/../f`).
        let file_before_slash = raw.char_indices().any(|(i, c)| c == '/' && i > 0 && lex_key(&raw[..i]).is_some_and(|(k, _)| self.files.contains_key(&k)));
        if self.files.contains_key(&p) {
            return Err(if parent || file_before_slash { "NotFound" } else { "Failed" });
        }
        let anc = path_ancestors(&p);
        if anc.iter().chain(levels.iter()).any(|a| self.files.contains_key(a)) {
            return Err("NotFound");
        }
        self.dirs.extend(anc);
        self.dirs.extend(levels);
        self.dirs.insert(p);
        Ok(())
    }

    /// `dir_sync(path)`: the directory exists, so the sync is a no-op (lane 074).
    fn dir_sync(&self, raw: &str) -> Result<(), &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        let p = match self.walk(raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.dir_exists(&p) {
            Ok(())
        } else {
            // A file path or a missing one: the C backend's open(O_DIRECTORY) gives ENOENT or ENOTDIR, both NotFound.
            Err("NotFound")
        }
    }

    /// `dir_list(path)`: the entries as 2-byte big-endian length then name, sorted bytewise (lane 074).
    fn dir_list(&self, raw: &str) -> Result<Vec<u8>, &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        let p = match self.walk(raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if !self.dir_exists(&p) {
            return Err("NotFound");
        }
        let mut names = std::collections::BTreeSet::new();
        if p == "." {
            for k in self.files.keys().chain(self.dirs.iter()) {
                if k.starts_with('/') || k.starts_with('\0') {
                    continue;
                }
                let name = k.split('/').next().unwrap_or("");
                if !name.is_empty() && name != "." && name != ".." {
                    names.insert(name.as_bytes().to_vec());
                }
            }
        } else {
            let prefix = if p == "/" { "/".to_string() } else { format!("{}/", p) };
            for k in self.files.keys().chain(self.dirs.iter()) {
                if let Some(rest) = k.strip_prefix(prefix.as_str()) {
                    let name = rest.split('/').next().unwrap_or("");
                    if !name.is_empty() && name != "." && name != ".." && !name.starts_with('\0') {
                        names.insert(name.as_bytes().to_vec());
                    }
                }
            }
        }
        let mut out = Vec::new();
        for n in &names {
            if n.contains(&0) || n.len() > 65535 {
                return Err("Failed");
            }
            out.extend_from_slice(&(n.len() as u16).to_be_bytes());
            out.extend_from_slice(n);
        }
        Ok(out)
    }

    /// `file_unlink(path)`: removes the name; the open handles keep the content (lane 074).
    fn file_unlink(&mut self, raw: &str) -> Result<(), &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        // ENOENT on the way is a done unlink (a missing name is Ok); a file on the way is ENOTDIR, NotFound.
        let p = match self.walk(raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry => return Ok(()),
            Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.slash_on_file(raw) || path_ancestors(&p).iter().any(|a| self.files.contains_key(a)) {
            return Err("NotFound");
        }
        if let Some(content) = self.files.remove(&p) {
            // No open handle: nothing can read the content again, so it is dropped now.
            if !self.handles.iter().any(|h| h.as_deref() == Some(p.as_str())) {
                self.mtimes.remove(&p);
                return Ok(());
            }
            self.detached += 1;
            let key = format!("\u{0}unlinked:{}", self.detached);
            self.files.insert(key.clone(), content);
            for h in self.handles.iter_mut() {
                if h.as_deref() == Some(p.as_str()) {
                    *h = Some(key.clone());
                }
            }
            if let Some(t) = self.mtimes.remove(&p) {
                self.mtimes.insert(key, t);
            }
            return Ok(());
        }
        if self.dir_exists(&p) {
            return Err("Failed");
        }
        Ok(())
    }

    /// `file_mtime(path)`: the modification time of a file in ms (lane 074).
    fn file_mtime(&self, raw: &str) -> Result<i64, &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        let p = match self.walk(raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.slash_on_file(raw) {
            return Err("NotFound");
        }
        if self.files.contains_key(&p) {
            Ok(self.mtimes.get(&p).copied().unwrap_or(0))
        } else if self.dir_exists(&p) {
            // stat accepts a directory: its time is when it was made, else now.
            Ok(self.mtimes.get(&p).copied().unwrap_or_else(now_ms))
        } else {
            Err("NotFound")
        }
    }
}

/// The directory a path names a file in (lane 075; the C runtime's `rt_parent_of`): the text before the last `/`, `/` when
/// that text is empty and there is a slash, `.` when there is no slash.
fn parent_text(p: &str) -> &str {
    match p.rfind('/') {
        None => ".",
        Some(0) => "/",
        Some(i) => &p[..i],
    }
}

impl HostSim {
    /// `dir_lock(path)` (lane 075, B-1268): the key and the sentinel handle path, or the cause. Resolves `.`, `..`,
    /// trailing `/`, absolute paths, and `NAME_MAX`/`PATH_MAX` with `walk` (R-IO-9). A directory that does not exist
    /// (or is a file) is NotFound; a directory whose lock is held by an open File is Failed.
    fn dir_lock_key(&self, raw: &str) -> Result<String, &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        let key = match self.walk(raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.slash_on_file(raw) || !self.dir_exists(&key) {
            return Err("NotFound");
        }
        if self.locks.get(&key).is_some_and(|h| self.handles.get(*h).is_some_and(|s| s.is_some())) {
            return Err("Failed");
        }
        Ok(key)
    }

    /// Moves the file `fp` onto `tp` (both normalized, `fp` a file): a file at `tp` is detached as `file_unlink` does, so
    /// its open handles keep its bytes; handles on `fp` follow the file to `tp`, as a descriptor follows an inode.
    fn move_file(&mut self, fp: &str, tp: &str) -> Result<(), &'static str> {
        if fp == tp {
            return Ok(());
        }
        self.file_unlink(tp)?;
        let content = self.files.remove(fp).unwrap_or_default();
        self.files.insert(tp.to_string(), content);
        let t = self.mtimes.remove(fp).unwrap_or_else(now_ms);
        self.mtimes.insert(tp.to_string(), t);
        for h in self.handles.iter_mut() {
            if h.as_deref() == Some(fp) {
                *h = Some(tp.to_string());
            }
        }
        Ok(())
    }

    /// `file_rename(from, to)` (lane 075, B-1268): the same parent text, `from` an existing file, `to` not a directory.
    /// Walks both paths with `walk` so `.`, `..`, absolute paths, and `NAME_MAX`/`PATH_MAX` match C.
    fn file_rename(&mut self, from: &str, to: &str) -> Result<(), &'static str> {
        if from.contains('\0') || to.contains('\0') || parent_text(from) != parent_text(to) {
            return Err("Failed");
        }
        let fp = match self.walk(from) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        let tp = match self.walk(to) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.slash_on_file(from) || self.slash_on_file(to) || path_ancestors(&fp).iter().any(|a| self.files.contains_key(a)) {
            return Err("NotFound");
        }
        if !self.files.contains_key(&fp) {
            // A directory is not renamed by this model (the C runtime would rename it): Failed; nothing at all is NotFound.
            return Err(if self.dir_exists(&fp) { "Failed" } else { "NotFound" });
        }
        if self.dir_exists(&tp) {
            return Err("Failed");
        }
        self.move_file(&fp, &tp)
    }

    /// `file_replace(path, data)` (lane 075, B-1268): `<path>.tmp` is walked and written in place (so 252-255 byte names
    /// enforce `NAME_MAX` on `.tmp` as C does), then renamed onto walked `path`.
    fn file_replace(&mut self, raw: &str, data: Vec<u8>) -> Result<(), &'static str> {
        if raw.contains('\0') {
            return Err("Failed");
        }
        let tmp_raw = format!("{}.tmp", raw);
        let tmp = match self.walk(&tmp_raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.dir_exists(&tmp) {
            return Err("Failed");
        }
        self.files.insert(tmp.clone(), data);
        self.mtimes.insert(tmp.clone(), now_ms());
        let tp = match self.walk(raw) {
            Walk::TooLong => return Err("Failed"),
            Walk::NoEntry | Walk::NotDir => return Err("NotFound"),
            Walk::Key(k) => k,
        };
        if self.slash_on_file(raw) {
            return Err("NotFound");
        }
        if self.dir_exists(&tp) {
            // The rename onto a directory fails and leaves the temporary file, as the C runtime does.
            return Err("Failed");
        }
        self.move_file(&tmp, &tp)
    }
}

/// The result of a path operation that returns Unit (lane 074).
fn unit_result(r: Result<(), &'static str>) -> Value {
    match r {
        Ok(()) => Value::Ok(Box::new(Value::Unit)),
        Err(cause) => Value::Err(Box::new(io_cause(cause))),
    }
}

/// The message of a socket call in the interpreter. The C backend performs the call instead.
const HOST_NO_SOCKETS: &str = "host I/O needs the C backend";

/// `parse_int(s)` (R-CNV-1): an optional sign then decimal digits. Empty text is `Short`, any other character is
/// `Format`, and a value outside `Int` (64 bits) is `Range`. The C backend's `rt_parse_int` gives the same answers.
fn parse_int_value(s: &str) -> Value {
    let err = |v: &str| Value::Err(Box::new(Value::variant("ConvertError", v, Vec::new())));
    let body = s.strip_prefix('-').or_else(|| s.strip_prefix('+')).unwrap_or(s);
    if s.is_empty() {
        return err("Short");
    }
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return err("Format");
    }
    match s.parse::<i128>() {
        Ok(n) if n >= i64::MIN as i128 && n <= i64::MAX as i128 => Value::Ok(Box::new(Value::Int(n))),
        _ => err("Range"),
    }
}

/// Whether `t` is a number of the RFC 8259 grammar over the whole text: `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`.
/// No `+`, no spaces, no hex, no `inf` or `NaN`, and empty text is not a number. The C runtime's rt_json_number is the same.
fn json_number(t: &[u8]) -> bool {
    let digits = |i: &mut usize| {
        let from = *i;
        while *i < t.len() && t[*i].is_ascii_digit() {
            *i += 1;
        }
        *i > from
    };
    let mut i = 0;
    if t.first() == Some(&b'-') {
        i = 1;
    }
    match t.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            digits(&mut i);
        }
        _ => return false,
    }
    if t.get(i) == Some(&b'.') {
        i += 1;
        if !digits(&mut i) {
            return false;
        }
    }
    if matches!(t.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(t.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !digits(&mut i) {
            return false;
        }
    }
    i == t.len()
}

/// The value of a number token (R-FLT-6, R-FLT-8): `None` unless `json_number` accepts it. Overflow gives an infinity and
/// underflow zero or a subnormal, as `str::parse` does; the C backend's strtod gives the same bits.
fn json_float(t: &[u8]) -> Option<f64> {
    if !json_number(t) {
        return None;
    }
    std::str::from_utf8(t).ok()?.parse::<f64>().ok()
}

/// `parse_float(s)` (R-FLT-6): the value of a JSON number text, or `Format` for any other text (empty text included).
/// `Range` is never produced. The C backend's `rt_parse_float` gives the same answers.
fn parse_float_value(s: &str) -> Value {
    match json_float(s.as_bytes()) {
        Some(x) => Value::Ok(Box::new(Value::Float(x))),
        None => Value::Err(Box::new(Value::variant("ConvertError", "Format", Vec::new()))),
    }
}

/// The `IoError` value (R-IO-4): a field-less error. `cause` is one of `types::IO_CAUSES` (lane 192).
fn io_cause(cause: &str) -> Value {
    debug_assert!(crate::types::IO_CAUSES.contains(&cause));
    Value::variant("IoError", cause, Vec::new())
}

/// The `IoError` of a failure with no more specific cause: `Failed`.
fn io_error() -> Value {
    io_cause("Failed")
}

/// The handle a host resource value (`File`, `Conn` or `Listener`) carries, or `None` for any other value.
fn host_handle(v: &Value) -> Option<usize> {
    match v {
        Value::Record(name, fs) if matches!(name.as_str(), "File" | "Conn" | "Listener") => {
            fs.iter().find_map(|(k, v)| match (k.as_str(), v) {
                ("fd", Value::Int(n)) => Some(*n as usize),
                _ => None,
            })
        }
        _ => None,
    }
}

impl Sched {
    /// The path of an open `File` value, or `None` when the value is closed or is not a file.
    fn open_path(&self, v: &Value) -> Option<String> {
        let h = host_handle(v)?;
        self.host.handles.get(h)?.clone()
    }

    /// Whether a `File` value was opened by `file_open_read` (R-IO-1): its writes fail.
    fn is_read_only(&self, v: &Value) -> bool {
        host_handle(v).is_some_and(|h| self.host.read_only.contains(&h))
    }

    /// A host builtin that does not change a buffer (R-IO-1 to R-IO-3). The checker has checked the types.
    fn host_builtin(&mut self, me: usize, name: &str, args: Vec<Value>) -> Result<Builtin, String> {
        let v = match name {
            "arg" => {
                let i = int_of(name, &args[0])?;
                let s = if i >= 0 { self.host.args.get(i as usize).cloned().unwrap_or_default() } else { String::new() };
                Value::Str(s)
            }
            // Lane 135 N4: the interpreter has no sockets, so there is no wait to bound; the call checks its argument only.
            "net_deadline" => {
                int_of(name, &args[0])?;
                Value::Unit
            }
            "exit" => {
                let code = int_of(name, &args[0])? as i64;
                self.log(format!("riverflow {} exits with status {}", me, code));
                return Ok(Builtin::Exit(code));
            }
            "file_open" | "file_open_append" | "file_create" | "file_open_read" => {
                let raw = want_str(name, &args)?;
                // Lane 370: a NUL byte in the path is Failed in all four, as in the five lane 074 calls (the C backend refuses it
                // before the system call; it used to cut the path there). Then the kernel's walk (`HostSim::walk`, lane 370b): a path
                // or name over the Linux limits is Failed (ENAMETOOLONG) when the walk gets that far, a folder nobody made or a file
                // as a folder is NotFound (ENOENT, ENOTDIR). The path is kept by its key, so every spelling of it is one file.
                if raw.contains('\0') {
                    return Ok(Builtin::Value(Value::Err(Box::new(io_cause("Failed")))));
                }
                let path = match self.host.walk(&raw) {
                    Walk::TooLong => return Ok(Builtin::Value(Value::Err(Box::new(io_cause("Failed"))))),
                    Walk::NoEntry | Walk::NotDir => return Ok(Builtin::Value(Value::Err(Box::new(io_cause("NotFound"))))),
                    Walk::Key(k) => k,
                };
                // A trailing `/` after the walk: a create or open for writing is EISDIR (Failed) whatever is at the name, and a read of a
                // file with a `/` after its name is ENOTDIR (NotFound), as in C (lane 370b; the old model made the file).
                if raw.len() > 1 && raw.ends_with('/') {
                    if name != "file_open_read" {
                        return Ok(Builtin::Value(Value::Err(Box::new(io_cause("Failed")))));
                    }
                    if self.host.files.contains_key(&path) {
                        return Ok(Builtin::Value(Value::Err(Box::new(io_cause("NotFound")))));
                    }
                }
                // Lane 074: a directory at the path (EISDIR) or a file as a parent (ENOTDIR) fails a create, as in C.
                if name != "file_open_read" && !self.host.files.contains_key(&path) {
                    if let Some(cause) = self.host.file_path_blocked(&path) {
                        return Ok(Builtin::Value(Value::Err(Box::new(io_cause(cause)))));
                    }
                }
                match name {
                    // Creates a missing file; keeps the contents of one that exists (the C backend's O_CREAT, no O_TRUNC).
                    "file_open" | "file_open_append" => {
                        if !self.host.files.contains_key(&path) {
                            self.host.files.insert(path.clone(), Vec::new());
                            self.host.mtimes.insert(path.clone(), now_ms());
                        }
                    }
                    // Creates an empty file, dropping any contents (R-IO-1).
                    "file_create" => {
                        self.host.files.insert(path.clone(), Vec::new());
                        self.host.mtimes.insert(path.clone(), now_ms());
                    }
                    // Fails when neither a file nor a directory exists at `path` (R-IO-1, R-IO-9, B-1391).
                    _ => {
                        if !self.host.files.contains_key(&path) && !self.host.dir_exists(&path) {
                            return Ok(Builtin::Value(Value::Err(Box::new(io_cause("NotFound")))));
                        }
                    }
                }
                let is_dir = name == "file_open_read" && !self.host.files.contains_key(&path);
                self.host.handles.push(Some(path));
                let h = self.host.handles.len() - 1;
                if name == "file_open_read" {
                    self.host.read_only.insert(h);
                    if is_dir {
                        self.host.dir_handles.insert(h);
                    }
                }
                self.serial += 1;
                let rec = Value::Record(
                    "File".to_string(),
                    vec![("fd".to_string(), Value::Int(h as i128)), (SERIAL.to_string(), Value::Int(self.serial as i128))],
                );
                Value::Ok(Box::new(rec))
            }
            "file_append" => match self.open_path(&args[0]) {
                None => Value::Err(Box::new(io_error())),
                Some(path) => {
                    let buf = bytes_arg(name, &args[1])?;
                    let r = span(name, buf.len(), int_of(name, &args[2])?, int_of(name, &args[3])?)?;
                    if self.is_read_only(&args[0]) {
                        return Ok(Builtin::Value(Value::Err(Box::new(io_cause("Denied")))));
                    }
                    let n = r.len();
                    let data = buf[r].to_vec();
                    self.host.files.entry(path.clone()).or_default().extend_from_slice(&data);
                    self.host.mtimes.insert(path, now_ms());
                    Value::Ok(Box::new(Value::Int(n as i128)))
                }
            },
            "file_sync" => match self.open_path(&args[0]) {
                None => Value::Err(Box::new(io_error())),
                Some(_) => Value::Ok(Box::new(Value::Unit)),
            },
            "file_size" => match self.open_path(&args[0]) {
                None => Value::Err(Box::new(io_error())),
                Some(path) => Value::Ok(Box::new(Value::Int(self.host.files.get(&path).map_or(0, |c| c.len()) as i128))),
            },
            "file_truncate" => {
                let size = int_of(name, &args[1])?;
                match self.open_path(&args[0]) {
                    Some(path) if size >= 0 && !self.is_read_only(&args[0]) => {
                        self.host.files.entry(path.clone()).or_default().resize(size as usize, 0);
                        self.host.mtimes.insert(path, now_ms());
                        Value::Ok(Box::new(Value::Unit))
                    }
                    Some(_) if size >= 0 => Value::Err(Box::new(io_cause("Denied"))),
                    _ => Value::Err(Box::new(io_error())),
                }
            }
            // Lane 075: the lock is a read-only File on a sentinel path; closing it frees the lock.
            "dir_lock" => match self.host.dir_lock_key(&want_str(name, &args)?) {
                Err(cause) => Value::Err(Box::new(io_cause(cause))),
                Ok(key) => {
                    self.host.handles.push(Some(format!("\0lock:{}", key)));
                    let h = self.host.handles.len() - 1;
                    self.host.read_only.insert(h);
                    self.host.dir_handles.insert(h);
                    self.host.locks.insert(key, h);
                    self.serial += 1;
                    let rec = Value::Record(
                        "File".to_string(),
                        vec![("fd".to_string(), Value::Int(h as i128)), (SERIAL.to_string(), Value::Int(self.serial as i128))],
                    );
                    Value::Ok(Box::new(rec))
                }
            },
            "file_rename" => {
                want_arity(name, &args, 2)?;
                match (&args[0], &args[1]) {
                    (Value::Str(a), Value::Str(b)) => unit_result(self.host.file_rename(a, b)),
                    _ => return Err(format!("`{}` expects two Str", name)),
                }
            }
            "file_replace" => {
                let path = match &args[0] {
                    Value::Str(s) => s.clone(),
                    other => return Err(format!("`{}` expects a Str, got {}", name, other)),
                };
                let buf = bytes_arg(name, &args[1])?;
                let r = span(name, buf.len(), int_of(name, &args[2])?, int_of(name, &args[3])?)?;
                let data = buf[r].to_vec();
                unit_result(self.host.file_replace(&path, data))
            }
            "dir_create" => unit_result(self.host.dir_create(&want_str(name, &args)?)),
            "dir_sync" => unit_result(self.host.dir_sync(&want_str(name, &args)?)),
            "file_unlink" => unit_result(self.host.file_unlink(&want_str(name, &args)?)),
            "file_mtime" => match self.host.file_mtime(&want_str(name, &args)?) {
                Ok(t) => Value::Ok(Box::new(Value::Int(t as i128))),
                Err(cause) => Value::Err(Box::new(io_cause(cause))),
            },
            "dir_list" => match self.host.dir_list(&want_str(name, &args)?) {
                Ok(bytes) => Value::Ok(Box::new(heap_bytes(bytes))),
                Err(cause) => Value::Err(Box::new(io_cause(cause))),
            },
            // The socket calls: the buffer of tcp_write is still checked, as the C backend checks it first.
            "tcp_write" => {
                span(name, bytes_arg(name, &args[1])?.len(), int_of(name, &args[2])?, int_of(name, &args[3])?)?;
                self.socket_unsupported(me, name)
            }
            "tcp_read" => {
                let buf = match &args[1] {
                    Value::Bytes(buf) => buf,
                    other => return Err(format!("`{}` needs a Bytes buffer, found {}", name, other)),
                };
                write_check(buf, int_of(name, &args[2])?, int_of(name, &args[3])?)?;
                self.socket_unsupported(me, name)
            }
            "stdin_read" => {
                let buf = match &args[0] {
                    Value::Bytes(buf) => buf,
                    other => return Err(format!("`{}` needs a Bytes buffer, found {}", name, other)),
                };
                write_check(buf, int_of(name, &args[1])?, int_of(name, &args[2])?)?;
                self.socket_unsupported(me, name)
            }
            "tcp_sendfile" => {
                int_of(name, &args[2])?;
                int_of(name, &args[3])?;
                self.socket_unsupported(me, name)
            }
            "tcp_listen" | "tcp_accept" | "tcp_connect" | "tcp_peer_ip4" | "tcp_listener_port" => self.socket_unsupported(me, name),
            // Lane 303: the address-taking socket calls check their arguments as the C backend does, then stop like the old ones.
            "tcp_listen_at" | "tcp_connect_to" => {
                int_of(name, &args[1])?;
                self.socket_unsupported(me, name)
            }
            other => return Err(format!("`{}` is not a host builtin", other)),
        };
        Ok(Builtin::Value(v))
    }

    /// A socket call in the interpreter: `Err(IoError)`, with a trace line that names the reason.
    fn socket_unsupported(&mut self, me: usize, name: &str) -> Value {
        self.log(format!("riverflow {} {}: {}", me, name, HOST_NO_SOCKETS));
        Value::Err(Box::new(io_error()))
    }

    /// A host builtin that changes the buffer `slot` in place: `file_read_at` reads a file into it, and
    /// `tcp_read` (no sockets here) returns `Err(IoError)`. Each returns the value of the call.
    fn host_mutate(&mut self, me: usize, name: &str, args: Vec<Value>, slot: &mut Value) -> Result<Value, String> {
        let buf = match slot {
            Value::Bytes(buf) => buf,
            other => return Err(format!("`{}` needs a Bytes buffer, found {}", name, other)),
        };
        match name {
            "file_read_at" => {
                // file_read_at(f, pos, b, off, n): the write range is checked first, as in the C backend (R-BYT-1).
                // The filled length grows only by the count read; an error leaves it unchanged.
                let pos = int_of(name, &args[1])?;
                let r = write_check(buf, int_of(name, &args[2])?, int_of(name, &args[3])?)?;
                let path = match self.open_path(&args[0]) {
                    Some(p) if pos >= 0 => p,
                    _ => return Ok(Value::Err(Box::new(io_error()))),
                };
                if host_handle(&args[0]).is_some_and(|h| self.host.dir_handles.contains(&h)) {
                    return Ok(Value::Err(Box::new(io_cause("Failed"))));
                }
                let content = self.host.files.get(&path).map(|c| c.as_slice()).unwrap_or(&[]);
                let start = (pos as usize).min(content.len());
                let end = (start + r.len()).min(content.len());
                let data = content[start..end].to_vec();
                put(buf, r.start..r.start + data.len(), &data);
                Ok(Value::Ok(Box::new(Value::Int(data.len() as i128))))
            }
            "tcp_read" => {
                write_check(buf, int_of(name, &args[1])?, int_of(name, &args[2])?)?;
                Ok(self.socket_unsupported(me, name))
            }
            // Lane 303: standard input is host input, so the interpreter stops it like a socket (DECISIONS 25.4, 117.303).
            "stdin_read" => {
                // The buffer is not among `args`: they are (off, n).
                write_check(buf, int_of(name, &args[0])?, int_of(name, &args[1])?)?;
                Ok(self.socket_unsupported(me, name))
            }
            other => Err(format!("`{}` changes no buffer", other)),
        }
    }
}

/// Start of the virtual clocks of a seeded run (lane 078): a splitmix64 hash of the seed. The wall clock starts at a date
/// between 2023-11 and 2033 (milliseconds since the Unix epoch); the monotonic clock starts below 10^9 ms.
/// Lane 081 (DECISIONS 103.76 AD3): 0 = not read yet, 1 = off, 2 = on. `--test-clock` sets it; otherwise CAIMAN_TEST_CLOCK=1 is read
/// at the first clock read or advance (not at start-up), so a run that never touches a clock never looks.
static TEST_CLOCK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_test_clock(on: bool) {
    TEST_CLOCK.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

fn test_clock_on() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    match TEST_CLOCK.load(Relaxed) {
        0 => {
            let on = std::env::var("CAIMAN_TEST_CLOCK").map_or(false, |v| v == "1");
            TEST_CLOCK.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
        v => v == 2,
    }
}

fn virtual_clock_start(seed: u64, wall: bool) -> i128 {
    let mut z = seed.wrapping_add(if wall { 0x9E37_79B9_7F4A_7C15 } else { 0xD1B5_4A32_D192_ED03 });
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    if wall {
        1_700_000_000_000 + (z % 300_000_000_000) as i128
    } else {
        (z % 1_000_000_000) as i128
    }
}

fn want_arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        return Err(format!("`{}` takes {} argument(s), got {}", name, n, args.len()));
    }
    Ok(())
}

fn want_int(name: &str, args: &[Value], n: usize) -> Result<i64, String> {
    want_arity(name, args, n)?;
    match &args[0] {
        Value::Int(i) => i64::try_from(*i).map_err(|_| format!("{}: {} is out of the Int range", name, i)),
        other => Err(format!("`{}` expects an Int, got {}", name, other)),
    }
}

fn want_str(name: &str, args: &[Value]) -> Result<String, String> {
    want_arity(name, args, 1)?;
    match &args[0] {
        Value::Str(s) => Ok(s.clone()),
        other => Err(format!("`{}` expects a Str, got {}", name, other)),
    }
}

fn want_chan(name: &str, args: &[Value]) -> Result<usize, String> {
    want_arity(name, args, 1)?;
    match &args[0] {
        Value::Chan(c) => Ok(*c),
        other => Err(format!("`{}` expects a channel, got {}", name, other)),
    }
}

fn want_one(name: &str, args: Vec<Value>) -> Result<Value, String> {
    want_arity(name, &args, 1)?;
    Ok(args.into_iter().next().expect("one argument"))
}

/// The largest Bytes buffer, in bytes (R-BYT-4): 16 MiB. The C backend uses the same limit.
/// The largest Bytes buffer (R-BYT-4, DECISIONS.md 27.3): 2^28 bytes. A failed allocation is a run-time error.
const BYTES_MAX: i128 = 1 << 28;

/// The builtins that change a buffer in place (R-BYT-1, R-IO-1, R-IO-3), and the position of that buffer
/// among their arguments. `None` for every other name.
pub(crate) fn mutator_buffer(name: &str) -> Option<usize> {
    match name {
        "bytes_set" | "bytes_copy" | "bytes_put_i16" | "bytes_put_i32" | "bytes_put_i64" | "bytes_put_be"
        | "bytes_put_text_int" | "bytes_clear" | "bytes_truncate" | "bytes_push_be" | "bytes_push_copy" => Some(0),
        "file_read_at" => Some(2),
        "tcp_read" => Some(1),
        "stdin_read" => Some(0),
        "vec_push" | "vec_pop" | "vec_swap" | "vec_clear" => Some(0),
        "__arvec_push_in" => Some(1),
        _ => None,
    }
}

pub(crate) fn arvec_elem_bytes(v: &Value) -> u64 {
    match v {
        Value::Str(_) | Value::Bytes(_) => crate::layout::TEXT_HEADER + crate::layout::REF,
        Value::Record(_, fs) => ((fs.len().max(1) * 8) as u64).max(8),
        Value::Variant(_, _, ps) => ((ps.len().max(1) * 8 + 8) as u64).max(16),
        _ => 8,
    }
}

fn bytes_arg<'a>(name: &str, v: &'a Value) -> Result<&'a [u8], String> {
    match v {
        Value::Bytes(b) => Ok(b.data.as_slice()),
        other => Err(format!("`{}` expects a Bytes buffer, got {}", name, other)),
    }
}

fn int_of(name: &str, v: &Value) -> Result<i128, String> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(format!("`{}` expects an Int, got {}", name, other)),
    }
}

/// The write check of R-BYT-1 for `w` bytes at `off`: off <= len and off + w <= cap. Nothing changes; the caller raises
/// the filled length with `put` once the bytes are known. The error text is the C one.
fn write_check(buf: &Buf, off: i128, w: i128) -> Result<std::ops::Range<usize>, String> {
    if off < 0 || w < 0 || off > buf.data.len() as i128 || w > buf.cap as i128 - off {
        return Err("bytes index out of range".to_string());
    }
    let start = off as usize;
    Ok(start..start + w as usize)
}

/// The growth of a push of `w` bytes at the filled length (R-BYT-10): the range it fills. A buffer whose capacity is
/// too small takes cap' = min(2^28, max(2 cap, need)); a need above 2^28, or any growth of an arena buffer, is an error.
/// The texts are the C ones (rt_bytes_push_room, rt_bytes_grow).
fn push_room(buf: &mut Buf, w: i128) -> Result<std::ops::Range<usize>, String> {
    let off = buf.data.len();
    if w < 0 || w > BYTES_MAX - off as i128 {
        return Err("bytes size out of range".to_string());
    }
    let need = off + w as usize;
    if need > buf.cap {
        if buf.arena {
            return Err("bytes arena buffer cannot grow".to_string());
        }
        buf.cap = (2 * buf.cap).max(need).min(BYTES_MAX as usize);
    }
    Ok(off..need)
}

/// Writes `bytes` at `r`, raising the filled length to the end of the range. The bytes between the old length and
/// `r.start` cannot be there (the write check keeps `r.start <= len`), so the zeroed fill is only ever overwritten.
fn put(buf: &mut Buf, r: std::ops::Range<usize>, bytes: &[u8]) {
    if r.end > buf.data.len() {
        std::rc::Rc::make_mut(&mut buf.data).resize(r.end, 0);
    }
    std::rc::Rc::make_mut(&mut buf.data)[r].copy_from_slice(bytes);
}

/// The span `off .. off + n` of a buffer of `len` bytes, or the run-time error of R-BYT-4 (the text is the C one).
fn span(_name: &str, len: usize, off: i128, n: i128) -> Result<std::ops::Range<usize>, String> {
    if off < 0 || n < 0 || off > len as i128 || n > len as i128 - off {
        // The same text as the C runtime (rt_bytes_chk), so both engines print the same trace.
        return Err("bytes index out of range".to_string());
    }
    let start = off as usize;
    Ok(start..start + n as usize)
}

/// The width in bytes of a big-endian accessor, from its name.
fn accessor_width(name: &str) -> usize {
    match name {
        "bytes_get_i8" => 1,
        "bytes_get_i16" | "bytes_put_i16" | "bytes_get_u16" => 2,
        "bytes_get_i32" | "bytes_put_i32" | "bytes_get_u32" => 4,
        _ => 8,
    }
}

/// CRC-32C (Castagnoli): reflected polynomial 0x82F63B78, initial value and final xor 0xFFFFFFFF.
/// The check value of "123456789" is 0xE3069283.
pub fn crc32c(data: &[u8]) -> u32 {
    crc32c_update(0, data)
}

/// The byte table of the reflected polynomial, built at compile time (one lookup per byte).
const CRC32C_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = (c >> 1) ^ (0x82F6_3B78 & (c & 1).wrapping_neg());
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// Continues a CRC-32C over `data` (lane 076): `crc` is a value `crc32c` or this function returned, 0 for the empty prefix.
/// The state inside is the raw one, so the seed is inverted on the way in and the result on the way out.
pub fn crc32c_update(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    for &b in data {
        c = CRC32C_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// CH64 v1 (B-2392): non-cryptographic 64-bit hash, big-endian 8-byte word steps + tail + fmix64.
pub fn ch64(data: &[u8]) -> u64 {
    const K0: u64 = 0x9E37_79B9_7F4A_7C15;
    const K1: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const K2: u64 = 0x1656_67B1_9E37_79F9;
    const F1: u64 = 0xFF51_AFD7_ED55_8CCD;
    const F2: u64 = 0xC4CE_B9FE_1A85_EC53;
    let n = data.len();
    let mut h = K2 ^ (n as u64).wrapping_mul(K0);
    let mut i = 0;
    while n - i >= 8 {
        let w = u64::from_be_bytes(data[i..i + 8].try_into().unwrap());
        h = (h ^ w.wrapping_mul(K1)).rotate_left(31).wrapping_mul(K0);
        i += 8;
    }
    if i < n {
        let mut t = 0u64;
        for &b in &data[i..n] {
            t = (t << 8) | b as u64;
        }
        h = (h ^ t.wrapping_mul(K2)).rotate_left(27).wrapping_mul(K0);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(F1);
    h ^= h >> 33;
    h = h.wrapping_mul(F2);
    h ^= h >> 33;
    h
}

/// The pure Bytes builtins (R-BYT-1 to R-BYT-3). The checker has checked the arity and the types.
/// The largest Vec `vec_fill` makes (2^26 elements): a longer request is a run-time error, not an allocation.
const VEC_MAX: i128 = 1 << 26;

/// The name an index error gives the Vec: the base's name, or `Vec` for any other base and for a hidden name (`tmp#N` of templower,
/// the parser's `for#idx`), which the source cannot hold (T65 fix round 2, review F2; R-TMP-1).
fn vec_name(base: &Expr) -> String {
    match &base.kind {
        ExprKind::Var(n) if !n.contains('#') => n.clone(),
        _ => "Vec".to_string(),
    }
}

fn int_of_vec(name: &str, v: &Value) -> Result<i128, String> {
    match v {
        Value::Int(n) => Ok(*n),
        other => Err(format!("`{}` expects an Int, got {}", name, other)),
    }
}

/// `v[i]` (Vec stage A): the element, or E1410 when `i` is outside `0..len`.
fn vec_index(base: &Value, idx: &Value, name: &str) -> Result<Value, String> {
    let (Value::Vec(items), Value::Int(i)) = (base, idx) else {
        return Err(format!("`{}` is not a Vec, or its index is not an Int", name));
    };
    usize::try_from(*i)
        .ok()
        .and_then(|k| items.get(k))
        .cloned()
        .ok_or_else(|| format!("index out of range: `{}` has {} element(s), index {}", name, items.len(), i))
}

/// `v[i] = value` or `v[i].f = value` (Vec stage A): the element is replaced, or its field at `path`; E1410 on a miss.
fn vec_set(root: &mut Value, idx: &Value, var: &str, path: &[String], value: Value) -> Result<(), String> {
    let Value::Vec(items) = root else { return Err(format!("`{}` is not a Vec", var)) };
    let i = int_of_vec(var, idx)?;
    let len = items.len();
    let k = usize::try_from(i)
        .ok()
        .filter(|k| *k < len)
        .ok_or_else(|| format!("index out of range: `{}` has {} element(s), index {}", var, len, i))?;
    let tv = std::rc::Rc::make_mut(items);
    if path.is_empty() {
        tv.set(k, value);
        Ok(())
    } else {
        let old_f = val_flags(&tv.vals[k]);
        if set_path(&mut tv.vals[k], path, value) {
            if old_f == 0 {
                tv.flags |= val_flags(&tv.vals[k]);
            } else {
                tv.recompute_flags();
            }
            Ok(())
        } else {
            Err(format!("cannot assign field `{}` of an element of `{}`", path.join("."), var))
        }
    }
}

/// The Vec mutators (Vec stage A): `vec_push`, `vec_pop`, `vec_swap`, `vec_clear`, on the Vec in `slot`.
fn vec_mutate(slot: &mut Value, name: &str, args: Vec<Value>) -> Result<Value, String> {
    let Value::Vec(items) = slot else { return Err(format!("`{}` expects a Vec", name)) };
    let mut args = args.into_iter();
    match name {
        "vec_push" => {
            let x = args.next().ok_or("`vec_push` takes a value")?;
            std::rc::Rc::make_mut(items).push(x);
            Ok(Value::Unit)
        }
        "vec_pop" => {
            let tv = std::rc::Rc::make_mut(items);
            let popped = tv.vals.pop();
            if let Some(ref x) = popped {
                if val_flags(x) != 0 {
                    tv.recompute_flags();
                }
            }
            Ok(match popped {
                Some(x) => Value::variant("Option", "Some", vec![x]),
                None => Value::variant("Option", "None", Vec::new()),
            })
        }
        "vec_clear" => {
            let tv = std::rc::Rc::make_mut(items);
            tv.vals.clear();
            tv.flags = 0;
            Ok(Value::Unit)
        }
        "vec_swap" => {
            let i = int_of_vec(name, &args.next().ok_or("`vec_swap` takes two indexes")?)?;
            let j = int_of_vec(name, &args.next().ok_or("`vec_swap` takes two indexes")?)?;
            let len = items.len();
            let ok = |k: i128| usize::try_from(k).ok().filter(|k| *k < len);
            match (ok(i), ok(j)) {
                (Some(a), Some(b)) => {
                    std::rc::Rc::make_mut(items).vals.swap(a, b);
                    Ok(Value::Unit)
                }
                _ => Err(format!("index out of range: `vec_swap` on a Vec of {} element(s), indexes {} and {}", len, i, j)),
            }
        }
        other => Err(format!("`{}` is not a Vec mutator", other)),
    }
}

/// The Vec builtins that make or read a Vec (Vec stage A).
fn vec_value(name: &str, args: &[Value]) -> Result<Value, String> {
    match name {
        "vec_new" => Ok(Value::Vec(std::rc::Rc::new(TaggedVals::empty()))),
        "vec_fill" => {
            let n = int_of_vec(name, &args[0])?;
            if !(0..=VEC_MAX).contains(&n) {
                return Err("vec size out of range".to_string());
            }
            let n = n as usize;
            let flags = if n > 0 { val_flags(&args[1]) } else { 0 };
            Ok(Value::Vec(std::rc::Rc::new(TaggedVals { flags, vals: vec![args[1].clone(); n] })))
        }
        "vec_len" => match &args[0] {
            Value::Vec(items) => Ok(Value::Int(items.len() as i128)),
            other => Err(format!("`vec_len` expects a Vec, got {}", other)),
        },
        other => Err(format!("`{}` is not a Vec builtin", other)),
    }
}

/// `slice(v, off, n)` of a Vec (Vec stage A): a copy of the range. A borrow is read-only and freezes its root (R-SLC-2),
/// so the copy is what the borrow would show.
fn vec_slice(args: &[Value]) -> Result<Value, String> {
    let Value::Vec(items) = &args[0] else { return Err("`slice` expects a Vec".to_string()) };
    let off = int_of_vec("slice", &args[1])?;
    let n = int_of_vec("slice", &args[2])?;
    let r = span("slice", items.len(), off, n)?;
    let vals = items[r].to_vec();
    let tv = if items.flags == 0 {
        TaggedVals { flags: 0, vals }
    } else {
        TaggedVals::new(vals)
    };
    Ok(Value::Vec(std::rc::Rc::new(tv)))
}

fn bytes_value(name: &str, args: &[Value]) -> Result<Value, String> {
    let buf = |i: usize| bytes_arg(name, &args[i]);
    let int = |i: usize| int_of(name, &args[i]);
    Ok(match name {
        "bytes_new" => {
            let n = int(0)?;
            if !(0..=BYTES_MAX).contains(&n) {
                return Err("bytes size out of range".to_string());
            }
            let mut v: Vec<u8> = Vec::new();
            v.try_reserve_exact(n as usize).map_err(|_| "bytes allocation failed".to_string())?;
            v.resize(n as usize, 0);
            heap_bytes(v)
        }
        // bytes_with_cap(n) (R-BYT-10): empty, capacity n. The Vec stays empty; bytes past len are never read.
        "bytes_with_cap" => {
            let n = int(0)?;
            if !(0..=BYTES_MAX).contains(&n) {
                return Err("bytes size out of range".to_string());
            }
            Value::Bytes(Buf { data: std::rc::Rc::new(Vec::new()), cap: n as usize, arena: false, aid: u32::MAX })
        }
        "bytes_cap" => match &args[0] {
            Value::Bytes(b) => Value::Int(b.cap as i128),
            other => return Err(format!("`bytes_cap` expects a Bytes buffer, got {}", other)),
        },
        "bytes_from_str" => match &args[0] {
            Value::Str(s) if (s.len() as i128) <= BYTES_MAX => heap_bytes(s.as_bytes().to_vec()),
            Value::Str(_) => return Err("bytes size out of range".to_string()),
            other => return Err(format!("`bytes_from_str` expects a Str, got {}", other)),
        },
        // slice(b, off, n) (R-SLC-1): the range is checked once, here. The checker keeps the root unchanged while the
        // slice is in scope, so a read-only copy of the range reads the same bytes as the C pair {p + off, n}.
        // str_from_bytes(b) copies the bytes into a new Str when they are valid UTF-8 (the text a Str holds), else Err(IoError).
        "str_from_bytes" => match String::from_utf8(buf(0)?.to_vec()) {
            Ok(s) => Value::Ok(Box::new(Value::Str(s))),
            Err(_) => Value::Err(Box::new(io_error())),
        },
        // path_from_bytes(b) (lane 074): a new Str; empty is Short, a NUL byte or invalid UTF-8 is Format (ConvertError).
        "path_from_bytes" => {
            let bytes = buf(0)?;
            let convert_error = |cause: &str| Value::Err(Box::new(Value::variant("ConvertError", cause, Vec::new())));
            if bytes.is_empty() {
                convert_error("Short")
            } else if bytes.contains(&0) {
                convert_error("Format")
            } else {
                match std::str::from_utf8(bytes) {
                    Ok(s) => Value::Ok(Box::new(Value::Str(s.to_string()))),
                    Err(_) => convert_error("Format"),
                }
            }
        }
        "bytes_eq_str" => match &args[1] {
            Value::Str(s) => Value::Bool(buf(0)? == s.as_bytes()),
            other => return Err(format!("`bytes_eq_str` expects a Str, got {}", other)),
        },
        "slice" => {
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, int(2)?)?;
            // A slice of an arena buffer stays tied to that arena: it is a copy of the range, and its uses are checked too.
            let aid = match &args[0] {
                Value::Bytes(b) => b.aid,
                _ => u32::MAX,
            };
            match heap_bytes(data[r].to_vec()) {
                Value::Bytes(mut b) => {
                    b.aid = aid;
                    Value::Bytes(b)
                }
                other => other,
            }
        }
        "bytes_len" => Value::Int(buf(0)?.len() as i128),
        "bytes_get" => {
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, 1)?;
            Value::Int(data[r.start] as i128)
        }
        "bytes_get_i16" | "bytes_get_i32" | "bytes_get_i64" => {
            let w = accessor_width(name);
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, w as i128)?;
            let u = data[r].iter().fold(0u64, |acc, b| (acc << 8) | *b as u64);
            Value::Int(match w {
                2 => (u as u16 as i16) as i128,
                4 => (u as u32 as i32) as i128,
                _ => (u as i64) as i128,
            })
        }
        // The wide readers (lane 435, B-1086): big-endian like `bytes_get_i16`; Int8 is signed, the others unsigned
        // (a UInt64 at or above 2^63 is exact in the i128 of `Value::Int`).
        "bytes_get_i8" | "bytes_get_u16" | "bytes_get_u32" | "bytes_get_u64" => {
            let w = accessor_width(name);
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, w as i128)?;
            let u = data[r].iter().fold(0u64, |acc, b| (acc << 8) | *b as u64);
            Value::Int(if w == 1 { (u as u8 as i8) as i128 } else { u as i128 })
        }
        "bytes_eq" => {
            let a = buf(0)?;
            let ra = span(name, a.len(), int(1)?, int(4)?)?;
            let b = buf(2)?;
            let rb = span(name, b.len(), int(3)?, int(4)?)?;
            Value::Bool(a[ra] == b[rb])
        }
        // bytes_parse_float(b, off, n) (R-FLT-8): None for a bad token, n < 1, off < 0 or a range outside the buffer.
        "bytes_parse_float" => {
            let data = buf(0)?;
            let (off, n) = (int(1)?, int(2)?);
            let inside = n >= 1 && off >= 0 && off <= data.len() as i128 && n <= data.len() as i128 - off;
            match if inside { json_float(&data[off as usize..(off + n) as usize]) } else { None } {
                Some(x) => Value::variant("Option", "Some", vec![Value::Float(x)]),
                None => Value::variant("Option", "None", Vec::new()),
            }
        }
        "bytes_get_be" => {
            let w = int(2)?;
            if !(1..=8).contains(&w) {
                return Err("bytes width out of range".to_string());
            }
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, w)?;
            // Width 8 with the top bit set does not fit Int: it reads as the two's-complement Int, as the C backend does (fuzz finding F2).
            Value::Int(data[r].iter().fold(0u64, |acc, b| (acc << 8) | *b as u64) as i64 as i128)
        }
        // R-BYT-8 keeps every value; a UInt64 above Int's maximum has no Int, so it stops (lane 026, fuzz finding F1).
        "widen" => {
            let v = int(0)?;
            if v > i64::MAX as i128 {
                return Err("integer overflow".to_string());
            }
            Value::Int(v)
        }
        "crc32c" => {
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, int(2)?)?;
            Value::Int(crc32c(&data[r]) as i128)
        }
        "crc32c_update" => {
            let data = buf(1)?;
            let r = span(name, data.len(), int(2)?, int(3)?)?;
            Value::Int(crc32c_update(int(0)? as u32, &data[r]) as i128)
        }
        "wrapping_add" => Value::Int(((int(0)? as i64).wrapping_add(int(1)? as i64)) as i128),
        "wrapping_sub" => Value::Int(((int(0)? as i64).wrapping_sub(int(1)? as i64)) as i128),
        "wrapping_mul" => Value::Int(((int(0)? as i64).wrapping_mul(int(1)? as i64)) as i128),
        "bytes_hash64" => {
            let data = buf(0)?;
            let r = span(name, data.len(), int(1)?, int(2)?)?;
            Value::Int(ch64(&data[r]) as i64 as i128)
        }
        "str_hash64" => match &args[0] {
            Value::Str(s) => Value::Int(ch64(s.as_bytes()) as i64 as i128),
            other => return Err(format!("`str_hash64` expects a Str, got {}", other)),
        },
        _ => return Err(format!("`{}` is not a pure Bytes builtin", name)),
    })
}

/// `bytes_put_text_int(b, off, n)` (R-BYT-9): writes the decimal digits of `n` (with `-` when negative) at `off`,
/// and returns the offset after them. The range is checked like every Bytes access (R-BYT-4).
fn bytes_put_text_int(slot: &mut Value, args: Vec<Value>) -> Result<Value, String> {
    let name = "bytes_put_text_int";
    let buf = match slot {
        Value::Bytes(buf) => buf,
        other => return Err(format!("`{}` needs a Bytes buffer, found {}", name, other)),
    };
    let off = int_of(name, &args[0])?;
    let digits = int_of(name, &args[1])?.to_string().into_bytes();
    let r = write_check(buf, off, digits.len() as i128)?;
    let end = r.end;
    put(buf, r, &digits);
    Ok(Value::Int(end as i128))
}

/// The in-place Bytes builtins (R-BYT-1). `slot` is the buffer's binding; `args` are the operands after it.
/// A shared buffer is copied first (`Rc::make_mut`), so other holders of the same value do not change.
fn bytes_mutate(slot: &mut Value, name: &str, args: Vec<Value>) -> Result<(), String> {
    let buf = match slot {
        Value::Bytes(buf) => buf,
        other => return Err(format!("`{}` needs a Bytes buffer, found {}", name, other)),
    };
    match name {
        "bytes_set" => {
            let r = write_check(buf, int_of(name, &args[0])?, 1)?;
            let v = int_of(name, &args[1])?;
            put(buf, r, &[v as u8]);
        }
        "bytes_put_be" => {
            let w = int_of(name, &args[1])?;
            if !(1..=8).contains(&w) {
                return Err("bytes width out of range".to_string());
            }
            let r = write_check(buf, int_of(name, &args[0])?, w)?;
            let v = int_of(name, &args[2])?;
            let be = (v as i64 as u64).to_be_bytes();
            put(buf, r, &be[8 - w as usize..]);
        }
        "bytes_put_i16" | "bytes_put_i32" | "bytes_put_i64" => {
            let w = accessor_width(name);
            let r = write_check(buf, int_of(name, &args[0])?, w as i128)?;
            let v = int_of(name, &args[1])?;
            let be = (v as i64 as u64).to_be_bytes();
            put(buf, r, &be[8 - w..]);
        }
        "bytes_copy" => {
            // bytes_copy(dst, doff, src, soff, n): the operands are doff, src, soff, n.
            let doff = int_of(name, &args[0])?;
            let soff = int_of(name, &args[2])?;
            let n = int_of(name, &args[3])?;
            let src = match &args[1] {
                Value::Bytes(s) => s.clone(),
                other => return Err(format!("`{}` expects a Bytes source, got {}", name, other)),
            };
            let rs = span(name, src.data.len(), soff, n)?;
            let rd = write_check(buf, doff, n)?;
            let chunk = src.data[rs].to_vec();
            put(buf, rd, &chunk);
        }
        "bytes_clear" => {
            // R-BYT-10: the filled length becomes 0; the capacity stays and no byte is touched.
            buf.data = std::rc::Rc::new(Vec::new());
        }
        "bytes_truncate" => {
            // bytes_truncate(b, n): the filled length becomes n; n above the length is out of range. Capacity and data stay.
            let n = int_of(name, &args[0])?;
            if n < 0 || n > buf.data.len() as i128 {
                return Err("bytes index out of range".to_string());
            }
            std::rc::Rc::make_mut(&mut buf.data).truncate(n as usize);
        }
        "bytes_push_be" => {
            // bytes_push_be(b, w, v): the operands are w and v; the value is appended at the filled length.
            let w = int_of(name, &args[0])?;
            if !(1..=8).contains(&w) {
                return Err("bytes width out of range".to_string());
            }
            let v = int_of(name, &args[1])?;
            let r = push_room(buf, w)?;
            let be = (v as i64 as u64).to_be_bytes();
            put(buf, r, &be[8 - w as usize..]);
        }
        "bytes_push_copy" => {
            // bytes_push_copy(b, src, soff, n): the operands are src, soff and n.
            let src = match &args[0] {
                Value::Bytes(s) => s.clone(),
                other => return Err(format!("`{}` expects a Bytes source, got {}", name, other)),
            };
            let rs = span(name, src.data.len(), int_of(name, &args[1])?, int_of(name, &args[2])?)?;
            let r = push_room(buf, rs.len() as i128)?;
            let chunk = src.data[rs].to_vec();
            put(buf, r, &chunk);
        }
        _ => return Err(format!("`{}` is not an in-place Bytes builtin", name)),
    }
    Ok(())
}

/// `float(n)`, `to_int(x)`, `floor(x)`, `ceil(x)`, `round(x)`, `sqrt(x)`, `abs(x)`. `to_int` truncates toward zero and stops
/// the program for NaN, an infinity, or a value outside `Int`; `round` is half away from zero.
fn float_builtin(name: &str, arg: &Value) -> Result<Value, String> {
    match (name, arg) {
        ("float", Value::Int(n)) => Ok(Value::Float(*n as i64 as f64)),
        ("to_int", Value::Float(x)) => {
            if x.is_nan() || *x >= 9223372036854775808.0 || *x < -9223372036854775808.0 {
                Err("float out of range for Int".to_string())
            } else {
                Ok(Value::Int(x.trunc() as i128))
            }
        }
        ("floor", Value::Float(x)) => Ok(Value::Float(x.floor())),
        ("ceil", Value::Float(x)) => Ok(Value::Float(x.ceil())),
        ("round", Value::Float(x)) => Ok(Value::Float(x.round())),
        ("sqrt", Value::Float(x)) => Ok(Value::Float(x.sqrt())),
        ("abs", Value::Float(x)) => Ok(Value::Float(x.abs())),
        ("float_bits", Value::Float(x)) => {
            let bits = if x.is_nan() { 0x7ff8_0000_0000_0000u64 } else { x.to_bits() };
            Ok(Value::Int(bits as i64 as i128))
        }
        ("float_from_bits", Value::Int(b)) => {
            let u = (*b as i64) as u64;
            let x = f64::from_bits(u);
            let out = if x.is_nan() { f64::from_bits(0x7ff8_0000_0000_0000u64) } else { x };
            Ok(Value::Float(out))
        }
        _ => Err(format!("`{}` does not apply to {}", name, arg)),
    }
}

/// The result of an integer operation, which must lie in the range of its type (DECISIONS.md 22.2). The
/// operands are at most 64 bits wide, so the exact result fits in `i128`.
fn checked_int(n: i128, ty: IntTy, msg: &str) -> Result<i128, String> {
    let (lo, hi) = ty.range();
    if n < lo || n > hi {
        Err(msg.to_string())
    } else {
        Ok(n)
    }
}

/// The shift count check of R-OPS-4: 0 up to the width of the left operand, exclusive.
fn shift_count(c: i128, ty: IntTy) -> Result<(), String> {
    if c < 0 || c >= ty.bits() as i128 {
        return Err("shift out of range".to_string());
    }
    Ok(())
}

/// The low bits of `v` read as a value of the type: truncated to its width, then sign-extended when signed.
fn wrap_bits(v: u128, ty: IntTy) -> i128 {
    let bits = ty.bits();
    let mask = if bits == 128 { u128::MAX } else { (1u128 << bits) - 1 };
    let u = v & mask;
    if ty.signed() && (u >> (bits - 1)) & 1 == 1 {
        (u as i128) - (1i128 << bits)
    } else {
        u as i128
    }
}

/// `~a` in the width of the type: the complement for signed values, `max - a` for unsigned ones (R-OPS-3).
fn bit_not(a: i128, ty: IntTy) -> i128 {
    if ty.signed() {
        !a
    } else {
        ty.range().1 - a
    }
}

fn binary(op: BinOp, ty: IntTy, l: Value, r: Value) -> Result<Value, String> {
    let overflow = "integer overflow";
    match (op, &l, &r) {
        // IEEE arithmetic: no overflow, no division error (`x / 0.0` is `inf` or `NaN`); a comparison with NaN is false.
        (BinOp::Add, Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
        (BinOp::Sub, Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
        (BinOp::Mul, Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
        (BinOp::Div, Value::Float(a), Value::Float(b)) => Ok(Value::Float(a / b)),
        (BinOp::Lt, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(a < b)),
        (BinOp::Le, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(a <= b)),
        (BinOp::Gt, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(a > b)),
        (BinOp::Ge, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(a >= b)),
        (BinOp::Add, Value::Int(a), Value::Int(b)) => checked_int(a + b, ty, overflow).map(Value::Int),
        (BinOp::Sub, Value::Int(a), Value::Int(b)) => checked_int(a - b, ty, overflow).map(Value::Int),
        // `UInt64::MAX * UInt64::MAX` does not fit the interpreter's 128 bits: that product is an overflow of the type too
        // (lane 021: it panicked in a debug build, and wrapped to a negative value, out of range by luck, in release).
        (BinOp::Mul, Value::Int(a), Value::Int(b)) => match a.checked_mul(*b) {
            Some(n) => checked_int(n, ty, overflow).map(Value::Int),
            None => Err(overflow.to_string()),
        },
        (BinOp::Div, Value::Int(_), Value::Int(0)) => Err("division by zero or overflow".to_string()),
        (BinOp::Div, Value::Int(a), Value::Int(b)) => {
            checked_int(a / b, ty, "division by zero or overflow").map(Value::Int)
        }
        // `%` fails exactly when `/` does: a zero divisor, or a quotient outside the type (MIN % -1). R-OPS-1.
        (BinOp::Rem, Value::Int(_), Value::Int(0)) => Err("division by zero or overflow".to_string()),
        (BinOp::Rem, Value::Int(a), Value::Int(b)) => {
            checked_int(a / b, ty, "division by zero or overflow")?;
            Ok(Value::Int(a % b))
        }
        (BinOp::Add, Value::Str(a), Value::Str(b)) => Ok(Value::Str(format!("{}{}", a, b))),
        (BinOp::Lt, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a < b)),
        (BinOp::Le, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a <= b)),
        (BinOp::Gt, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a > b)),
        (BinOp::Ge, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(a >= b)),
        // Bitwise operators on two values in range of one type stay in range (both sign-extend), so no check.
        (BinOp::BitAnd, Value::Int(a), Value::Int(b)) => Ok(Value::Int(a & b)),
        (BinOp::BitOr, Value::Int(a), Value::Int(b)) => Ok(Value::Int(a | b)),
        (BinOp::BitXor, Value::Int(a), Value::Int(b)) => Ok(Value::Int(a ^ b)),
        // A shift count outside 0 to the width minus one is a run-time error (R-OPS-4). `<<` drops the bits that
        // leave the width (two's complement, no overflow trap); `>>` is arithmetic for signed and logical for
        // unsigned types, which the sign of the stored value already gives.
        (BinOp::Shl, Value::Int(a), Value::Int(c)) => {
            shift_count(*c, ty)?;
            Ok(Value::Int(wrap_bits((*a as u128) << (*c as u32), ty)))
        }
        (BinOp::Shr, Value::Int(a), Value::Int(c)) => {
            shift_count(*c, ty)?;
            Ok(Value::Int(a >> (*c as u32)))
        }
        (BinOp::Eq, _, _) => Ok(Value::Bool(l == r)),
        (BinOp::NotEq, _, _) => Ok(Value::Bool(l != r)),
        _ => Err(format!("operator {:?} does not apply to {} and {}", op, l, r)),
    }
}

/// A literal of a `static` as a value (R-SND-7).
fn lit_value(l: &Lit) -> Value {
    match l {
        Lit::Int(n) => Value::Int(*n as i128),
        Lit::Float(x) => Value::Float(*x),
        Lit::Str(s) => Value::Str(s.clone()),
        Lit::Bool(b) => Value::Bool(*b),
    }
}

/// Run `main` under the deterministic scheduler and return its trace.
pub fn run(prog: &Program) -> RunOutput {
    run_with(prog, None)
}

/// Run `main` with the command-line arguments that `arg(i)` returns (DECISIONS.md 25.4).
pub fn run_args(prog: &Program, args: Vec<String>) -> RunOutput {
    run_full(prog, None, args)
}

/// Run `main`. With `sim`, the run is seeded (see the module notes); without it, the trace is the
/// same as `run` always gave.
pub fn run_with(prog: &Program, sim: Option<SimConfig>) -> RunOutput {
    run_full(prog, sim, Vec::new())
}

/// Run `main` as one unit of the test runner (`args` are its `arg(i)`), with a cooperative deadline (the runner's
/// `--timeout-ms`): once `deadline` has passed, the run stops at the next check (every 4096 operations) with `timed_out`
/// set. Without a deadline it is the plain run.
pub fn run_unit_until(prog: &Program, sim: Option<SimConfig>, args: Vec<String>, deadline: Option<std::time::Instant>) -> RunOutput {
    run_code(prog, sim, args, None, deadline)
}

fn run_full(prog: &Program, sim: Option<SimConfig>, args: Vec<String>) -> RunOutput {
    run_code(prog, sim, args, None, None)
}

/// Like `run_args`, but executes the lowered MIR instead of the AST's bytecode (lane 017, `--run-mir`). Everything
/// else (scheduler, channels, builtins, trace) is the same code.
#[cfg(test)]
pub fn run_mir(prog: &Program, mir: &crate::mir::MirProgram, sim: Option<SimConfig>, args: Vec<String>) -> RunOutput {
    run_code(prog, sim, args, Some(mir), None)
}

/// `run_mir` with the cooperative deadline of `run_unit_until` (`--run-mir --timeout-ms`, lane 186).
pub fn run_mir_until(prog: &Program, mir: &crate::mir::MirProgram, sim: Option<SimConfig>, args: Vec<String>, deadline: Option<std::time::Instant>) -> RunOutput {
    run_code(prog, sim, args, Some(mir), deadline)
}

/// Test hooks on `close()`, for the tests of R-OWN-12 (lane 156); every normal run has them off. `CAIMAN_CLOSE_TRACE=1` writes
/// `close <Type>` to stderr at each close, explicit or done by a `with`, so a test counts them. `CAIMAN_CLOSE_FAIL=<Type>` makes
/// each close of that resource type return `Err` of the first variant of its `closes` enum (a variant without a payload): no
/// close fails otherwise, and the paths of a failing close need a run. cgen.rs reads the same variables when it emits C.
#[derive(Default)]
struct CloseHooks {
    trace: bool,
    fail: Option<(String, Value)>,
}

fn close_hooks(prog: &Program) -> CloseHooks {
    let trace = std::env::var("CAIMAN_CLOSE_TRACE").map_or(false, |v| v == "1");
    let fail = close_fail(prog).map(|(t, closes, first)| (t, Value::variant(closes, first, Vec::new())));
    CloseHooks { trace, fail }
}

/// The resource type `CAIMAN_CLOSE_FAIL` names, with its `closes` enum and that enum's first variant, which must have no
/// payload (it is the error a hooked close returns); `None` when the variable is unset or names no such type.
pub fn close_fail(prog: &Program) -> Option<(String, String, String)> {
    let t = std::env::var("CAIMAN_CLOSE_FAIL").ok()?;
    let closes = prog.structs.iter().find(|s| s.resource && s.name == t)?.closes.clone()?;
    let (first, payload) = prog.enums.iter().find(|e| e.name == closes)?.variants.first()?.clone();
    payload.is_empty().then_some((t, closes, first))
}

fn run_code(prog: &Program, sim: Option<SimConfig>, args: Vec<String>, mir: Option<&crate::mir::MirProgram>, deadline: Option<std::time::Instant>) -> RunOutput {
    if !prog.fns.iter().any(|f| f.name == "main") {
        return RunOutput { trace: vec![], units: vec![], error: Some("no `main` function".to_string()), failures: vec![], exit_status: None, ops: 0, timed_out: false };
    }
    let mut unwinders: HashMap<String, (String, Option<i64>)> = prog
        .structs
        .iter()
        .filter(|s| s.resource)
        .filter_map(|s| s.unwind.as_ref().map(|u| (s.name.clone(), (u.fn_name.clone(), u.deadline))))
        .collect();
    // Host resources have no user `on_unwind` function; `next_unwind` closes their handles directly (as C's `HOST_UNWIND`).
    for hn in ["File", "Conn", "Listener"] {
        unwinders.entry(hn.to_string()).or_insert_with(|| (String::new(), None));
    }
    for sn in [
        "MutexGuard",
        "OnceTicket",
        "PoolInitTicket",
        "Lease",
        "SfLeader",
        "EgWorker",
        "OneshotTx",
        "OneshotRx",
        "DeadlineScope",
        "CancelScope",
    ] {
        unwinders.entry(sn.to_string()).or_insert_with(|| (String::new(), None));
    }
    let resources = prog.structs.iter().filter(|s| s.resource).map(|s| s.name.clone()).collect();
    let struct_fields = prog
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.fields.iter().map(|(n, _)| n.clone()).collect()))
        .collect();
    let statics = prog
        .statics
        .iter()
        .filter(|s| !s.mutable)
        .map(|s| (s.name.clone(), lit_value(&s.value)))
        .collect();
    let flat = mir.map(|m| std::rc::Rc::new(mir_exec::flatten(m)));
    let code = match &flat {
        Some(f) => mir_exec::stubs(f),
        None => compile(prog),
    };
    let mut s = Sched {
        fn_index: fn_index_of(&code),
        call_kind: code.iter().map(|c| vec![CALL_UNKNOWN; c.ops.len()]).collect(),
        code: std::rc::Rc::new(code),
        mir: flat,
        max_depth: stack_levels(),
        ops: 0,
        deadline,
        timed_out: false,
        current: 0,
        halted: false,
        tasks: vec![new_task("main", Some(Vec::new()))],
        chans: Vec::new(),
        step: 0,
        trace: Vec::new(),
        error: None,
        statics,
        unwinders,
        resources,
        serial: 0,
        sim: sim.map(|cfg| SimState { cfg, rng: Rng(cfg.seed), tick: 0, skew: Vec::new() }),
        tc_off: 0,
        ready: VecDeque::new(),
        wait_ctr: 1 << 62,
        front_ctr: 1 << 62,
        woken_for: None,
        disk: Disk::default(),
        struct_fields,
        arenas: Vec::new(),
        host: HostSim { args, ..HostSim::default() },
        close_hooks: close_hooks(prog),
        exit_status: None,
        units: Vec::new(),
        failures: Vec::new(),
        sm_fns: crate::cgen::state_machine_fns(prog),
        detached_handles: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
        ctx_rt: CtxRuntime::default(),
        syncx: SyncxState::default(),
        select_rng: Rng(0x9E37_79B9_7F4A_7C15),
        unseeded_ns: 0,
    };
    s.draw_skew();
    s.log("riverflow 0 runs".to_string());
    while !s.halted {
        let me = s.current;
        match s.run_task(me) {
            Step::Suspended => {}
            Step::Finished => s.finish(me),
            Step::Failed(msg) => s.fail(me, msg),
        }
    }
    // A seeded run whose disk was used ends with the power cut, if the seed's crash point was not
    // reached during the run (the program ended first).
    if s.sim.is_some() && s.disk.crash_at.is_some() && !s.disk.crashed {
        s.crash();
    }
    RunOutput { trace: s.trace, units: s.units, error: s.error, failures: s.failures, exit_status: s.exit_status, ops: s.ops, timed_out: s.timed_out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse, IntTy};

    #[test]
    fn arithmetic_and_print() {
        let prog = parse("pub fn main() { print(1 + 2 * 3, \"x\") }").unwrap();
        let out = run(&prog);
        assert_eq!(out.error, None);
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: 7 x")), "{:?}", out.trace);
    }

    #[test]
    fn struct_display_and_equality_use_declaration_order() {
        // DECISIONS.md 22.1: the literal's field order does not change display or `==`.
        let src = "struct P { x: Int, y: Str }
            pub fn main() {
                let a = P { x: 1, y: \"a\" };
                let b = P { y: \"a\", x: 1 };
                let c = P { y: \"b\", x: 1 };
                print(a, b, c);
                print(a == b, a != b, b == c, c != a);
            }";
        let out = run(&parse(src).unwrap());
        assert_eq!(out.error, None);
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: P { x: 1, y: a } P { x: 1, y: a } P { x: 1, y: b }")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: true false false true")), "{:?}", out.trace);
    }

    #[test]
    fn division_by_zero_is_a_runtime_error() {
        let prog = parse("pub fn main() { print(1 / 0) }").unwrap();
        let out = run(&prog);
        assert!(out.error.unwrap().contains("division by zero"));
    }

    #[test]
    fn full_channel_blocks_sender_until_receiver_runs() {
        let src = r#"
            fn fill(ch: Channel[Int]) with Suspend { send(ch, 1); send(ch, 2); print("sent") }
            pub fn main() with Spawn, Suspend {
                let ch = channel(1, Block);
                spawn fill(ch);
                print(recv(ch));
                print(recv(ch));
            }
        "#;
        let prog = parse(src).unwrap();
        let out = run(&prog);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.contains("riverflow 1 blocks on send to channel 0")));
        assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: 2")));
    }

    /// Number of OS threads in this process, or None where /proc is not available.
    fn os_thread_count() -> Option<usize> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status
            .lines()
            .find_map(|l| l.strip_prefix("Threads:"))
            .and_then(|v| v.trim().parse().ok())
    }

    #[test]
    fn thousand_riverflows_each_recv_once_without_os_threads() {
        // Loops do not exist in the subset, so the riverflows are spawned by recursion.
        let src = r#"
            fn take(ch: Channel[Int], done: Channel[Int]) with Suspend {
                let v = recv(ch);
                send(done, v)
            }
            fn spawn_all(n: Int, ch: Channel[Int], done: Channel[Int]) with Spawn, Suspend {
                if n > 0 {
                    spawn take(ch, done);
                    spawn_all(n - 1, ch, done)
                }
            }
            fn feed(n: Int, ch: Channel[Int]) with Suspend {
                if n > 0 {
                    send(ch, n);
                    feed(n - 1, ch)
                }
            }
            fn collect(n: Int, done: Channel[Int]) with Suspend {
                if n > 0 {
                    let v = recv(done);
                    collect(n - 1, done)
                }
            }
            pub fn main() with Spawn, Suspend {
                let ch = channel(1, Block);
                let done = channel(1000, Block);
                spawn_all(1000, ch, done);
                feed(1000, ch);
                collect(1000, done);
                print("all received");
            }
        "#;
        let prog = parse(src).unwrap();
        if os_thread_count().is_none() {
            eprintln!("skipped thread-count check: no /proc/self/status");
            return;
        }
        // A per-riverflow OS thread would add 1000 threads on every attempt. Other tests run
        // concurrently and may start or stop their own threads, so take the smallest change
        // over three attempts.
        let mut min_delta = i64::MAX;
        for _ in 0..3 {
            let before = os_thread_count().unwrap() as i64;
            let out = run(&prog);
            let after = os_thread_count().unwrap() as i64;
            assert_eq!(out.error, None, "{:?}", out.trace.last());
            for i in 1..=1000 {
                let want = format!("riverflow {} finishes", i);
                assert!(out.trace.iter().any(|l| l.ends_with(&want)), "missing {}", want);
            }
            assert!(!out.trace.iter().any(|l| l.contains("abandoned at exit")));
            assert!(out.trace.iter().any(|l| l.ends_with("riverflow 0 prints: all received")));
            min_delta = min_delta.min(after - before);
        }
        assert!(min_delta <= 0, "thread count grew by {} across a 1000-riverflow run", min_delta);
    }

    /// The message of a runtime error without the riverflow prefix.
    fn plain(e: &str) -> &str {
        e.split_once("`): ").or_else(|| e.split_once("`: ")).map_or(e, |x| x.1)
    }

    /// Front end and interpreter, as the binary runs a program (the checker sets the integer types).
    fn run_checked(src: &str) -> RunOutput {
        crate::run_source(src).expect("the front end accepts the program")
    }

    /// `fn f(...) { a OP b }` for one width and one operator, called with the given arguments in `main`.
    fn width_prog(ty: &str, body: &str, args: &str) -> String {
        format!("fn f(a: {ty}, b: {ty}): {ty} {{ {body} }}\npub fn main() {{ print(f({args})) }}", ty = ty, body = body, args = args)
    }

    #[test]
    fn int8_edges_are_values_and_past_them_panics() {
        let ok = run_checked(&width_prog("Int8", "a + b", "127, 0"));
        assert_eq!(ok.error, None);
        assert!(ok.trace.iter().any(|l| l.ends_with("prints: 127")), "{:?}", ok.trace);
        let over = run_checked(&width_prog("Int8", "a + b", "127, 1"));
        assert_eq!(over.error.as_deref().map(plain), Some("integer overflow"));
        let under = run_checked(&width_prog("Int8", "a - b", "-128, 1"));
        assert_eq!(under.error.as_deref().map(plain), Some("integer overflow"));
    }

    #[test]
    fn uint8_zero_minus_one_panics_and_255_is_a_value() {
        let ok = run_checked(&width_prog("UInt8", "a + b", "255, 0"));
        assert_eq!(ok.error, None);
        let under = run_checked(&width_prog("UInt8", "a - b", "0, 1"));
        assert_eq!(under.error.as_deref().map(plain), Some("integer overflow"));
        let over = run_checked(&width_prog("UInt8", "a * b", "16, 16"));
        assert_eq!(over.error.as_deref().map(plain), Some("integer overflow"));
    }

    #[test]
    fn uint64_values_above_the_int_range_are_exact_and_max_plus_one_panics() {
        let src = "fn add(a: UInt64, b: UInt64): UInt64 { a + b }
            pub fn main() {
                let half: UInt64 = 9223372036854775807;
                let big = add(half, half);
                print(big);
                print(add(big, 1));
                print(add(big, 2))
            }";
        let out = run_checked(src);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 18446744073709551614")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 18446744073709551615")), "{:?}", out.trace);
        assert_eq!(out.error.as_deref().map(plain), Some("integer overflow"));
        let at_max = run_checked(&width_prog("UInt64", "a + b", "9223372036854775807, 9223372036854775807"));
        assert_eq!(at_max.error, None);
        let past = run_checked(&width_prog("UInt64", "a * b", "4294967296, 4294967296"));
        assert_eq!(past.error.as_deref().map(plain), Some("integer overflow"));
    }

    #[test]
    fn int64_min_divided_by_minus_one_is_the_division_panic() {
        let src = "fn div(a: Int64, b: Int64): Int64 { a / b }
            pub fn main() { let m: Int64 = -9223372036854775807 - 1; print(div(m, 2)); print(div(m, -1)) }";
        let out = run_checked(src);
        assert_eq!(out.error.as_deref().map(plain), Some("division by zero or overflow"));
        assert!(out.trace.iter().any(|l| l.ends_with("prints: -4611686018427387904")), "{:?}", out.trace);
    }

    #[test]
    fn int8_minimum_divided_by_minus_one_leaves_the_range() {
        let out = run_checked(&width_prog("Int8", "a / b", "-128, -1"));
        assert_eq!(out.error.as_deref().map(plain), Some("division by zero or overflow"));
        let zero = run_checked(&width_prog("Int8", "a / b", "1, 0"));
        assert_eq!(zero.error.as_deref().map(plain), Some("division by zero or overflow"));
    }

    #[test]
    fn negation_leaves_the_range_only_at_the_bottom_for_signed_and_above_zero_for_unsigned() {
        let neg = |ty: &str, arg: &str| {
            run_checked(&format!("fn n(a: {ty}): {ty} {{ -a }}\npub fn main() {{ print(n({arg})) }}", ty = ty, arg = arg))
        };
        assert_eq!(neg("Int8", "-127").error, None);
        assert_eq!(neg("Int8", "-128").error.as_deref().map(plain), Some("integer overflow"));
        assert_eq!(neg("Int32", "-2147483648").error.as_deref().map(plain), Some("integer overflow"));
        assert_eq!(neg("UInt8", "0").error, None);
        assert_eq!(neg("UInt8", "1").error.as_deref().map(plain), Some("integer overflow"));
        assert_eq!(neg("UInt64", "0").error, None);
    }

    #[test]
    fn each_width_has_its_own_edges() {
        for (ty, a, b, op, want) in [
            ("Int16", "32767", "1", "a + b", Some("integer overflow")),
            ("Int16", "-32768", "1", "a - b", Some("integer overflow")),
            ("Int16", "-32768", "0", "a - b", None),
            ("Int32", "2147483647", "1", "a + b", Some("integer overflow")),
            ("Int32", "65536", "32767", "a * b", None),
            ("UInt16", "65535", "1", "a + b", Some("integer overflow")),
            ("UInt16", "0", "1", "a - b", Some("integer overflow")),
            ("UInt32", "4294967295", "1", "a + b", Some("integer overflow")),
            ("UInt32", "65536", "65536", "a * b", Some("integer overflow")),
            ("UInt32", "65536", "65535", "a * b", None),
        ] {
            let out = run_checked(&width_prog(ty, op, &format!("{}, {}", a, b)));
            assert_eq!(out.error.as_deref().map(plain), want, "{} {} {} {}", ty, a, op, b);
        }
    }

    #[test]
    fn int_arithmetic_is_still_64_bit() {
        let out = run_checked("fn f(a: Int, b: Int): Int { a * b }\npub fn main() { print(f(4611686018427387904, 2)) }");
        assert_eq!(out.error.as_deref().map(plain), Some("integer overflow"));
    }

    #[test]
    fn binary_checks_each_result_against_its_type() {
        assert!(binary(BinOp::Add, IntTy::UInt8, Value::Int(255), Value::Int(1)).is_err());
        assert_eq!(binary(BinOp::Add, IntTy::UInt8, Value::Int(254), Value::Int(1)), Ok(Value::Int(255)));
        assert!(binary(BinOp::Div, IntTy::Int8, Value::Int(-128), Value::Int(-1)).is_err());
        assert_eq!(binary(BinOp::Lt, IntTy::UInt8, Value::Int(1), Value::Int(2)), Ok(Value::Bool(true)));
    }

    /// Lane 428: `int_fast` answers only what `binary` answers with the same value, for every operator it handles and every
    /// type; where it answers nothing, `binary` runs (the errors).
    #[test]
    fn int_fast_agrees_with_binary_where_it_answers() {
        let tys = [IntTy::Int, IntTy::Int8, IntTy::Int16, IntTy::Int32, IntTy::Int64, IntTy::UInt8, IntTy::UInt16, IntTy::UInt32, IntTy::UInt64];
        let ops = [BinOp::Add, BinOp::Sub, BinOp::Mul, BinOp::Div, BinOp::Rem, BinOp::Lt, BinOp::Le, BinOp::Gt, BinOp::Ge, BinOp::Eq, BinOp::NotEq, BinOp::BitAnd, BinOp::Shl];
        let vals: [i128; 17] = [0, 1, -1, 2, -2, 7, -7, 127, -128, 255, 256, 65535, i32::MIN as i128, i64::MIN as i128, i64::MAX as i128, u64::MAX as i128, i64::MIN as i128 + 1];
        let mut answered = 0;
        for &ty in &tys {
            for &op in &ops {
                for &a in &vals {
                    for &b in &vals {
                        if let Some(v) = int_fast(op, ty, a, b) {
                            answered += 1;
                            assert_eq!(binary(op, ty, Value::Int(a), Value::Int(b)), Ok(v), "{:?} {:?} {} {}", op, ty, a, b);
                        }
                    }
                }
            }
        }
        assert!(answered > 1000);
        // the cases it leaves to `binary`: a zero divisor, the minimum divided by -1, an out-of-range sum
        assert!(int_fast(BinOp::Div, IntTy::Int, 1, 0).is_none());
        assert!(int_fast(BinOp::Rem, IntTy::Int, 1, 0).is_none());
        assert!(int_fast(BinOp::Div, IntTy::Int, i64::MIN as i128, -1).is_none());
        assert!(int_fast(BinOp::Rem, IntTy::Int, i64::MIN as i128, -1).is_none());
        assert!(int_fast(BinOp::Add, IntTy::UInt8, 255, 1).is_none());
        assert!(same_name("abc", "abc") && !same_name("abc", "abd") && !same_name("abc", "ab"));
        assert!(same_name("a_name_longer_than_sixteen", "a_name_longer_than_sixteen") && !same_name("a_name_longer_than_sixteen", "a_name_longer_than_sixteeN"));
    }

    /// The text of `decode[Rec]` of one `n=` value, into a struct whose `n` has type `ty`.
    fn decode_one(ty: &str, n: &str) -> String {
        let src = format!(
            "struct Rec {{ name: Str, n: {} }}\nfn parse(s: Str): Result[DecodeError, Rec] {{\n    let raw = raw_input(s);\n    decode[Rec](raw)\n}}\npub fn main() {{\n    print(parse(\"name=a;n={}\"))\n}}\n",
            ty, n
        );
        let out = crate::run_source(&src).expect("the front end accepts the program");
        assert_eq!(out.error, None, "{:?}", out.trace);
        out.trace.iter().find(|l| l.contains("prints:")).expect("a print line").clone()
    }

    #[test]
    fn decode_fixed_width_int_is_range_checked() {
        // DECISIONS.md 24.2: out of range or not a number is Err(Malformed); in range is Ok.
        assert!(decode_one("Int8", "500").ends_with("prints: Err(DecodeError::Malformed)"));
        assert!(decode_one("Int8", "128").ends_with("prints: Err(DecodeError::Malformed)"));
        assert!(decode_one("Int8", "-129").ends_with("prints: Err(DecodeError::Malformed)"));
        assert!(decode_one("Int8", "100").ends_with("prints: Ok(Rec { name: a, n: 100 })"));
        assert!(decode_one("Int8", "-128").ends_with("prints: Ok(Rec { name: a, n: -128 })"));
        assert!(decode_one("UInt8", "-1").ends_with("prints: Err(DecodeError::Malformed)"));
        assert!(decode_one("UInt8", "255").ends_with("prints: Ok(Rec { name: a, n: 255 })"));
        assert!(decode_one("UInt8", "256").ends_with("prints: Err(DecodeError::Malformed)"));
        assert!(decode_one("UInt64", "18446744073709551615").ends_with("prints: Ok(Rec { name: a, n: 18446744073709551615 })"));
        assert!(decode_one("UInt64", "18446744073709551616").ends_with("prints: Err(DecodeError::Malformed)"));
        assert!(decode_one("Int8", "x").ends_with("prints: Err(DecodeError::Malformed)"));
    }

    #[test]
    fn reading_a_cell_that_was_never_set_is_a_run_time_error() {
        // DECISIONS.md 24.1: the read fails with the message; the trace stops before it.
        let src = "struct Slot { v: Cell[Int], tag: Int }
            pub fn main() {
                arena a {
                    let s = Slot.new_in(a, tag: 1);
                    print(s.v.get());
                }
            }";
        let out = crate::run_source(src).expect("the front end accepts the program");
        assert_eq!(out.error.as_deref(), Some("runtime error in `main`: Cell read before it is set"));
        assert!(!out.trace.iter().any(|l| l.contains("prints")), "{:?}", out.trace);
    }

    #[test]
    fn a_cell_set_to_unit_is_not_unset() {
        // The unset marker is not `()`: a cell set to `()` reads back without error.
        let src = "struct Slot { v: Cell[Unit], tag: Int }
            pub fn main() {
                arena a {
                    let s = Slot.new_in(a, tag: 1);
                    s.v.set(print(7));
                    print(s.v.get());
                }
            }";
        let out = crate::run_source(src).expect("the front end accepts the program");
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: ()")), "{:?}", out.trace);
    }
}

#[cfg(test)]
mod bytes_tests {
    use super::*;

    fn run(src: &str) -> RunOutput {
        crate::run_source(src).expect("the front end accepts the program")
    }

    fn buf(data: &[u8]) -> Value {
        heap_bytes(data.to_vec())
    }

    #[test]
    fn crc32c_matches_the_standard_check_value() {
        // R-BYT-2: CRC-32C of "123456789" is 0xE3069283; the empty input gives 0.
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn big_endian_accessors_round_trip_each_width() {
        let out = run(
            "fn pack(b: unique Bytes): unique Bytes {\n    bytes_put_i16(b, 0, -2);\n    bytes_put_i64(b, 2, -9000000000);\n    b\n}\npub fn main() {\n    let b = pack(bytes_new(10));\n    print(bytes_get_i16(b, 0), bytes_get_i64(b, 2), bytes_get(b, 0));\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: -2 -9000000000 255")), "{:?}", out.trace);
    }

    #[test]
    fn an_index_past_the_end_is_a_run_time_error() {
        let out = run("pub fn main() {\n    let b = bytes_new(2);\n    print(bytes_get(b, 2));\n}\n");
        let err = out.error.expect("a run-time error");
        assert!(err.contains("bytes index out of range"), "{}", err);
    }

    #[test]
    fn a_negative_or_huge_size_is_a_run_time_error() {
        let neg = run("pub fn main() {\n    let b = bytes_new(0 - 1);\n    print(bytes_len(b));\n}\n");
        assert!(neg.error.is_some());
        // The limit is 2^28 bytes (DECISIONS.md 27.3); 2^28 + 1 is refused before any allocation.
        let huge = run("pub fn main() {\n    let b = bytes_new(268435457);\n    print(bytes_len(b));\n}\n");
        assert!(huge.error.expect("refused").contains("bytes size out of range"));
    }

    #[test]
    fn a_var_may_hold_a_buffer_and_change_it_in_place() {
        // R-VAR-1 and R-BYT-1 (DECISIONS.md 27.1): a var holds Bytes and the mutating builtins take it.
        let out = run("pub fn main() {\n    var b = bytes_new(2);\n    bytes_set(b, 1, 9);\n    print(bytes_get(b, 1));\n}\n");
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 9")), "{:?}", out.trace);
    }

    #[test]
    fn a_let_bound_buffer_cannot_be_changed_in_place() {
        // R-BYT-1, E0113: only a unique parameter is mutated.
        let errs = crate::run_source("pub fn main() {\n    let b = bytes_new(1);\n    bytes_set(b, 0, 1);\n}\n")
            .err()
            .expect("rejected");
        assert!(errs.iter().any(|e| e.contains("E0113")), "{:?}", errs);
    }

    #[test]
    fn a_shared_buffer_is_copied_before_it_changes() {
        // The value in another binding (a copy held by a borrow, say) keeps its bytes.
        let mut slot = buf(&[1, 2, 3]);
        let other = slot.clone();
        bytes_mutate(&mut slot, "bytes_set", vec![Value::Int(0), Value::Int(9)]).expect("in range");
        assert_eq!(slot, buf(&[9, 2, 3]));
        assert_eq!(other, buf(&[1, 2, 3]));
    }

    #[test]
    fn copy_takes_the_source_before_writing_and_checks_both_ranges() {
        let mut dst = buf(&[0, 0, 0, 0]);
        let src = buf(&[7, 8, 9]);
        bytes_mutate(&mut dst, "bytes_copy", vec![Value::Int(1), src.clone(), Value::Int(1), Value::Int(2)])
            .expect("in range");
        assert_eq!(dst, buf(&[0, 8, 9, 0]));
        let past = bytes_mutate(&mut dst, "bytes_copy", vec![Value::Int(3), src, Value::Int(0), Value::Int(2)]);
        assert!(past.is_err());
    }

    #[test]
    fn put_checks_the_whole_accessor_width() {
        let mut b = buf(&[0, 0, 0]);
        assert!(bytes_mutate(&mut b, "bytes_put_i32", vec![Value::Int(0), Value::Int(1)]).is_err());
        assert!(bytes_mutate(&mut b, "bytes_put_i16", vec![Value::Int(1), Value::Int(-1)]).is_ok());
        assert_eq!(b, buf(&[0, 255, 255]));
    }

    #[test]
    fn bytes_rules_reject_with_their_codes() {
        // Each snippet names the rule it breaks: E1409 (R-BYT-3), E0406 (R-BYT-5), E0102 (R-BYT-6),
        // E0111 (R-VAR-1, a channel is not plain), E1403 (R-BYT-2), E0113 (R-BYT-1, a borrow is not mutated).
        let cases = [
            ("fn f(d: unique Bytes): unique Bytes {\n    bytes_copy(d, 0, d, 0, 1);\n    d\n}\npub fn main() {}\n", "E1409"),
            ("pub fn main() {\n    log(bytes_new(1));\n}\n", "E0406"),
            ("pub fn main() with Suspend {\n    let ch = channel(1, Block);\n    let b = bytes_new(1);\n    discard send(ch, b);\n    print(bytes_len(b));\n}\n", "E0102"),
            ("pub fn main() {\n    var c = channel(1, Block);\n}\n", "E0111"),
            ("pub fn main() {\n    print(bytes_get(bytes_new(1)));\n}\n", "E1403"),
            ("fn f(b: borrow Bytes) {\n    bytes_set(b, 0, 1);\n}\npub fn main() {}\n", "E0113"),
        ];
        for (src, code) in cases {
            let errs = crate::run_source(src).err().unwrap_or_else(|| panic!("accepted: {}", src));
            assert!(errs.iter().any(|e| e.contains(code)), "{} not in {:?}", code, errs);
        }
    }

    #[test]
    fn bytes_display_as_their_length() {
        assert_eq!(buf(&[1, 2, 3]).to_string(), "Bytes(3)");
    }
}

#[cfg(test)]
mod host_tests {
    //! Round 27 (DECISIONS.md 25.4): the interpreter's simulated host I/O. Files are in memory and last for the run;
    //! sockets return `Err(IoError)` with the message the C backend replaces.
    use super::*;

    fn run_with_args(src: &str, args: &[&str]) -> RunOutput {
        let (prog, _notes) = crate::front_end(src).expect("the front end accepts the program");
        run_args(&prog, args.iter().map(|a| a.to_string()).collect())
    }

    fn run(src: &str) -> RunOutput {
        run_with_args(src, &[])
    }

    #[test]
    fn simulated_files_append_read_truncate_and_sync() {
        let out = run(
            "fn body(h: borrow File): Result[IoError, Int] with Disk {\n\
             let n = file_append(h, bytes_from_str(\"hello\"), 0, 5)?;\n\
             print(n, file_size(h)?);\n\
             var r = bytes_new(3);\n\
             print(file_read_at(h, 1, r, 0, 3)?, bytes_get(r, 0));\n\
             print(file_truncate(h, 2)?, file_size(h)?);\n\
             print(file_sync(h)?);\n\
             Ok(1)\n\
             }\n\
             fn work(): Result[IoError, Int] with Disk {\n\
             let h = file_open(\"a.bin\")?;\n\
             let r = body(h);\n\
             discard h.close();\n\
             r\n\
             }\n\
             pub fn main() with Disk {\n    print(work());\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 5 5")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 3 101")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: () 2")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(1)")), "{:?}", out.trace);
    }

    #[test]
    fn file_open_read_refuses_writes_and_keeps_the_file() {
        // R-IO-1: a file_open_read handle is read-only; append and truncate return Err(IoError), and nothing changes.
        let out = run(
            "fn seed(): Result[IoError, Int] with Disk {\n\
             let w = file_create(\"ro.bin\")?;\n\
             let r = file_append(w, bytes_from_str(\"abc\"), 0, 3);\n\
             discard w.close();\n\
             r\n\
             }\n\
             fn body(h: borrow File): Result[IoError, Int] with Disk {\n\
             print(file_append(h, bytes_from_str(\"xyz\"), 0, 3));\n\
             print(file_truncate(h, 0));\n\
             print(file_size(h)?);\n\
             Ok(1)\n\
             }\n\
             fn check(): Result[IoError, Int] with Disk {\n\
             discard seed()?;\n\
             let h = file_open_read(\"ro.bin\")?;\n\
             let r = body(h);\n\
             discard h.close();\n\
             r\n\
             }\n\
             pub fn main() with Disk {\n    print(check());\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert_eq!(out.trace.iter().filter(|l| l.ends_with("prints: Err(IoError::Denied)")).count(), 2, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 3")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(1)")), "{:?}", out.trace);
    }

    #[test]
    fn a_simulated_file_lasts_for_the_run() {
        // Opened again after close in the same run, the file still holds what was appended (R-IO-1).
        let out = run(
            "fn put_into(h: borrow File): Result[IoError, Int] with Disk {\n\
             file_append(h, bytes_from_str(\"xyz\"), 0, 3)\n\
             }\n\
             fn put(): Result[IoError, Int] with Disk {\n\
             let h = file_open(\"log\")?;\n\
             let r = put_into(h);\n\
             discard h.close();\n\
             r\n\
             }\n\
             fn size_of(h: borrow File): Result[IoError, Int] with Disk {\n\
             file_size(h)\n\
             }\n\
             fn size(): Result[IoError, Int] with Disk {\n\
             let h = file_open(\"log\")?;\n\
             let r = size_of(h);\n\
             discard h.close();\n\
             r\n\
             }\n\
             pub fn main() with Disk {\n    print(put());\n    print(size());\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(3)")), "{:?}", out.trace);
    }

    #[test]
    fn a_socket_call_returns_io_error_and_says_why() {
        let out = run(
            "fn open(): Result[IoError, Int] with Net {\n\
             let l = tcp_listen(9)?;\n\
             discard l.close();\n\
             Ok(1)\n\
             }\n\
             pub fn main() with Net {\n    print(open());\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("tcp_listen: host I/O needs the C backend")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Err(IoError::Failed)")), "{:?}", out.trace);
    }

    #[test]
    fn arg_returns_the_program_arguments_or_empty_text() {
        let out = run_with_args("pub fn main() {\n    print(arg(0), arg(1), arg(9));\n}\n", &["one", "two"]);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: one two ")), "{:?}", out.trace);
    }

    #[test]
    fn exit_ends_the_run_with_its_status() {
        let out = run("pub fn main() {\n    print(1);\n    exit(4);\n    print(2);\n}\n");
        assert_eq!(out.exit_status, Some(4));
        assert_eq!(out.error, None);
        assert!(out.trace.iter().any(|l| l.ends_with("exits with status 4")), "{:?}", out.trace);
        assert!(!out.trace.iter().any(|l| l.ends_with("prints: 2")), "{:?}", out.trace);
    }

    #[test]
    fn a_buffer_range_outside_the_buffer_is_a_run_time_error() {
        // The range is checked before the file is read (R-BYT-4): a run-time error, as in the C backend.
        let out = run(
            "fn read(h: borrow File): Result[IoError, Int] with Disk {\n\
             var b = bytes_new(2);\n\
             file_read_at(h, 0, b, 1, 2)\n\
             }\n\
             fn work(): Result[IoError, Int] with Disk {\n\
             let h = file_open(\"b\")?;\n\
             let r = read(h);\n\
             discard h.close();\n\
             r\n\
             }\n\
             pub fn main() with Disk {\n    print(work());\n}\n",
        );
        assert!(out.error.expect("a run-time error").contains("bytes index out of range"));
    }

    #[test]
    fn dir_builtins_make_list_and_report_the_causes() {
        // Lane 074: mkdir -p (an existing directory is Ok), the sorted listing with 2-byte lengths, and the causes.
        let out = run(
            "fn make(): Result[IoError, Int] with Disk {\n\
             discard dir_create(\"top/mid/leaf\")?;\n\
             discard dir_create(\"top/mid/leaf\")?;\n\
             let w = file_create(\"top/z.txt\")?;\n\
             discard w.close();\n\
             let list = dir_list(\"top\")?;\n\
             print(bytes_len(list), bytes_get(list, 0), bytes_get(list, 2));\n\
             print(dir_create(\"top/z.txt\"));\n\
             print(dir_create(\"top/z.txt/x\"));\n\
             print(dir_list(\"top/z.txt\"));\n\
             print(dir_list(\"absent\"));\n\
             Ok(1)\n\
             }\n\
             pub fn main() with Disk {\n    print(make());\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        // "mid" (2 + 3 bytes) then "z.txt" (2 + 5 bytes): 12 bytes, the first length is 0 and the first name byte is 'm'.
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 12 0 109")), "{:?}", out.trace);
        assert_eq!(out.trace.iter().filter(|l| l.ends_with("prints: Err(IoError::Failed)")).count(), 1, "{:?}", out.trace);
        assert_eq!(out.trace.iter().filter(|l| l.ends_with("prints: Err(IoError::NotFound)")).count(), 3, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(1)")), "{:?}", out.trace);
    }

    #[test]
    fn file_unlink_keeps_an_open_reader_and_a_missing_name_is_ok() {
        // Lane 074 (POSIX unlink): the open handle keeps its bytes, the name is gone, a missing name is Ok, a directory is Failed.
        let out = run(
            "fn seed(): Result[IoError, Int] with Disk {\n\
             let w = file_create(\"u.bin\")?;\n\
             let n = file_append(w, bytes_from_str(\"abc\"), 0, 3);\n\
             discard w.close();\n\
             n\n\
             }\n\
             fn body(h: borrow File): Result[IoError, Int] with Disk {\n\
             discard file_unlink(\"u.bin\")?;\n\
             discard file_unlink(\"u.bin\")?;\n\
             discard file_unlink(\"no/such/file\")?;\n\
             print(file_size(h)?);\n\
             print(file_open_read(\"u.bin\"));\n\
             print(file_mtime(\"u.bin\"));\n\
             discard dir_create(\"d\")?;\n\
             print(file_unlink(\"d\"));\n\
             Ok(1)\n\
             }\n\
             fn check(): Result[IoError, Int] with Disk {\n\
             discard seed()?;\n\
             let h = file_open_read(\"u.bin\")?;\n\
             let r = body(h);\n\
             discard h.close();\n\
             r\n\
             }\n\
             pub fn main() with Disk {\n    print(check());\n}\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 3")), "{:?}", out.trace);
        assert_eq!(out.trace.iter().filter(|l| l.ends_with("prints: Err(IoError::NotFound)")).count(), 2, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Err(IoError::Failed)")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(1)")), "{:?}", out.trace);
    }

    #[test]
    fn path_from_bytes_maps_empty_nul_and_bad_utf8_to_convert_errors() {
        // Lane 074: a path name is a Str; empty is Short, a NUL byte or invalid UTF-8 is Format, never Range.
        let out = run(
            "pub fn main() {\n\
             print(path_from_bytes(bytes_from_str(\"ok/name\")));\n\
             print(path_from_bytes(bytes_new(0)));\n\
             var z = bytes_new(2);\n\
             bytes_set(z, 0, 97);\n\
             print(path_from_bytes(z));\n\
             var bad = bytes_new(1);\n\
             bytes_set(bad, 0, 255);\n\
             print(path_from_bytes(bad));\n\
             }\n",
        );
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(ok/name)")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Err(ConvertError::Short)")), "{:?}", out.trace);
        assert_eq!(out.trace.iter().filter(|l| l.ends_with("prints: Err(ConvertError::Format)")).count(), 2, "{:?}", out.trace);
    }
}

#[cfg(test)]
mod arena_budget_tests {
    use super::*;

    const NODE: &str = "struct Node { x: Int, label: Str }\n";

    fn run(src: &str) -> RunOutput {
        crate::run_source(src).expect("the front end accepts the program")
    }

    fn errors(src: &str) -> Vec<String> {
        crate::run_source(src).expect_err("the front end rejects the program")
    }

    #[test]
    fn a_struct_is_charged_its_size_rounded_to_eight() {
        // 16 header + 8 (Int) + 16 + 3 (Str "abc") = 43, rounded to 48: a cap of 48 holds it, 47 does not.
        let body = "{ let n = Node.new_in(a, x: 1, label: \"abc\"); print(n.x); }";
        let fits = run(&format!("{}pub fn main() {{ arena a budget 48 {} }}\n", NODE, body));
        assert_eq!(fits.error, None, "{:?}", fits.trace);
        let over = run(&format!("{}pub fn main() {{ arena a budget 47 {} }}\n", NODE, body));
        assert_eq!(
            over.error.as_deref(),
            Some("runtime error in `main`: arena budget exceeded (budget 47 bytes, used 0, attempted 48 bytes)\nhelp: raise the budget to at least 48 bytes, or allocate less")
        );
        assert!(!over.trace.iter().any(|l| l.contains("prints")), "{:?}", over.trace);
    }

    #[test]
    fn bytes_new_in_is_charged_16_plus_length_rounded() {
        // 16 + 16 = 32 fits a cap of 32; 16 + 17 = 33 is rounded to 40 and crosses a cap of 39.
        let ok = run("pub fn main() { arena a budget 32 { print(bytes_len(bytes_new_in(a, 16))); } }\n");
        assert_eq!(ok.error, None, "{:?}", ok.trace);
        let over = run("pub fn main() { arena a budget 39 { print(bytes_len(bytes_new_in(a, 17))); } }\n");
        assert_eq!(
            over.error.as_deref(),
            Some("runtime error in `main`: arena budget exceeded (budget 39 bytes, used 0, attempted 40 bytes)\nhelp: raise the budget to at least 40 bytes, or allocate less")
        );
    }

    #[test]
    fn charges_add_up_across_allocations_and_the_failing_one_is_the_first_over() {
        // Each bytes_new_in(a, 16) is 32: the cap of 100 holds three (96), so the fourth fails with 96 used.
        let src = "pub fn main() {
            arena a budget 100 {
                var i = 0;
                while i < 5 {
                    let b = bytes_new_in(a, 16);
                    print(bytes_len(b));
                    i = i + 1;
                }
            }
        }";
        let out = run(src);
        assert_eq!(out.trace.iter().filter(|l| l.contains("prints: 16")).count(), 3, "{:?}", out.trace);
        assert_eq!(
            out.error.as_deref(),
            Some("runtime error in `main`: arena budget exceeded (budget 100 bytes, used 96, attempted 32 bytes)\nhelp: raise the budget to at least 128 bytes, or allocate less")
        );
    }

    #[test]
    fn each_arena_has_its_own_budget_and_an_unbudgeted_arena_is_not_capped() {
        let src = "pub fn main() {
            arena outer budget 40 {
                arena inner {
                    print(bytes_len(bytes_new_in(inner, 1000)));
                }
                print(bytes_len(bytes_new_in(outer, 16)));
            }
        }";
        let out = run(src);
        assert_eq!(out.error, None, "{:?}", out.trace);
    }

    #[test]
    fn a_budget_that_is_not_a_constant_or_is_negative_is_rejected() {
        let e = errors("pub fn f(n: Int) {\n    arena a budget n {\n        print(1);\n    }\n}\npub fn main() {}\n");
        assert!(e.iter().any(|m| m.starts_with("error[E0206]:")), "{:?}", e);
        let e = errors("pub fn main() {\n    arena a budget (0 - 1) {\n        print(1);\n    }\n}\n");
        assert!(e.iter().any(|m| m.starts_with("error[E0206]:")), "{:?}", e);
    }

    #[test]
    fn an_unbudgeted_arena_has_a_lint_note_and_a_budgeted_one_does_not() {
        let note_for = |src: &str| {
            let prog = crate::parser::parse(src).expect("parses");
            let (errs, notes) = crate::types::check_with_notes(&prog, &std::collections::BTreeMap::new());
            assert!(errs.is_empty(), "{:?}", errs);
            notes
        };
        let unbudgeted = note_for("pub fn main() {\n    arena a {\n        print(1);\n    }\n}\n");
        assert!(unbudgeted.iter().any(|n| n.contains("arena `a` has no budget")), "{:?}", unbudgeted);
        let budgeted = note_for("pub fn main() {\n    arena a budget 8 {\n        print(1);\n    }\n}\n");
        assert!(budgeted.is_empty(), "{:?}", budgeted);
    }

    #[test]
    fn bytes_from_an_arena_may_not_escape_it_or_be_stored_in_an_outer_var() {
        let e = errors("pub fn main() {\n    var b = bytes_new(1);\n    arena a budget 8 {\n        b = bytes_new_in(a, 4);\n    }\n    print(bytes_len(b));\n}\n");
        assert!(e.iter().any(|m| m.starts_with("error[E0202]:")), "{:?}", e);
        let e = errors("pub fn main() {\n    let b = bytes_new_in(a, 4);\n}\n");
        assert!(e.iter().any(|m| m.starts_with("error[E0201]:")), "{:?}", e);
    }
}

#[cfg(test)]
mod op_tests {
    //! The operators of DECISIONS.md 67.1 (R-OPS-1 to R-OPS-4) and the text conversions (R-CNV-1 to R-CNV-2) in the
    //! interpreter's arithmetic. The differential programs in tests/programs (ops_*, for_*, conv_*) cover the same
    //! edges against the C backend.
    use super::*;

    fn int(v: i128) -> Value {
        Value::Int(v)
    }

    fn msg(r: Result<Value, String>) -> String {
        r.expect_err("expected a run-time error")
    }

    #[test]
    fn a_shift_by_the_width_or_more_or_negative_is_a_run_time_error() {
        assert_eq!(msg(binary(BinOp::Shl, IntTy::UInt8, int(1), int(8))), "shift out of range");
        assert_eq!(msg(binary(BinOp::Shr, IntTy::Int8, int(1), int(8))), "shift out of range");
        assert_eq!(msg(binary(BinOp::Shl, IntTy::Int, int(1), int(-1))), "shift out of range");
        assert_eq!(binary(BinOp::Shl, IntTy::UInt8, int(1), int(7)), Ok(int(128)));
        assert_eq!(binary(BinOp::Shl, IntTy::Int64, int(1), int(63)), Ok(int(i64::MIN as i128)));
    }

    #[test]
    fn a_left_shift_drops_the_bits_that_leave_the_width() {
        assert_eq!(binary(BinOp::Shl, IntTy::UInt8, int(255), int(1)), Ok(int(254)));
        assert_eq!(binary(BinOp::Shl, IntTy::Int8, int(64), int(1)), Ok(int(-128)));
        assert_eq!(binary(BinOp::Shl, IntTy::UInt64, int(u64::MAX as i128), int(63)), Ok(int(1i128 << 63)));
    }

    #[test]
    fn a_right_shift_is_arithmetic_for_signed_and_logical_for_unsigned() {
        assert_eq!(binary(BinOp::Shr, IntTy::Int8, int(-128), int(7)), Ok(int(-1)));
        assert_eq!(binary(BinOp::Shr, IntTy::UInt8, int(255), int(7)), Ok(int(1)));
        assert_eq!(binary(BinOp::Shr, IntTy::Int, int(-1), int(63)), Ok(int(-1)));
    }

    #[test]
    fn rem_fails_exactly_when_div_does_and_truncates() {
        assert_eq!(msg(binary(BinOp::Rem, IntTy::Int, int(5), int(0))), "division by zero or overflow");
        assert_eq!(msg(binary(BinOp::Rem, IntTy::Int8, int(-128), int(-1))), "division by zero or overflow");
        assert_eq!(binary(BinOp::Rem, IntTy::Int, int(-7), int(3)), Ok(int(-1)));
        assert_eq!(binary(BinOp::Rem, IntTy::Int, int(7), int(-3)), Ok(int(1)));
        assert_eq!(binary(BinOp::Rem, IntTy::Int8, int(-128), int(127)), Ok(int(-1)));
    }

    #[test]
    fn comparisons_and_bit_operators_on_values_in_range() {
        assert_eq!(binary(BinOp::Le, IntTy::Int, int(2), int(2)), Ok(Value::Bool(true)));
        assert_eq!(binary(BinOp::Ge, IntTy::Int, int(2), int(3)), Ok(Value::Bool(false)));
        assert_eq!(binary(BinOp::BitAnd, IntTy::Int8, int(-16), int(15)), Ok(int(0)));
        assert_eq!(binary(BinOp::BitOr, IntTy::Int8, int(-16), int(1)), Ok(int(-15)));
        assert_eq!(binary(BinOp::BitXor, IntTy::UInt8, int(240), int(255)), Ok(int(15)));
    }

    #[test]
    fn bit_not_is_the_complement_within_the_width() {
        assert_eq!(bit_not(0, IntTy::Int), -1);
        assert_eq!(bit_not(5, IntTy::Int), -6);
        assert_eq!(bit_not(240, IntTy::UInt8), 15);
        assert_eq!(bit_not(0, IntTy::UInt64), u64::MAX as i128);
        assert_eq!(bit_not(-16, IntTy::Int8), 15);
    }

    #[test]
    fn parse_int_classifies_its_errors_like_the_rule_says() {
        assert_eq!(parse_int_value("41"), Value::Ok(Box::new(int(41))));
        assert_eq!(parse_int_value("+7"), Value::Ok(Box::new(int(7))));
        assert_eq!(parse_int_value("-9223372036854775808"), Value::Ok(Box::new(int(i64::MIN as i128))));
        assert_eq!(parse_int_value("9223372036854775807"), Value::Ok(Box::new(int(i64::MAX as i128))));
        assert_eq!(parse_int_value(""), Value::Err(Box::new(Value::variant("ConvertError", "Short", vec![]))));
        assert_eq!(parse_int_value("-"), Value::Err(Box::new(Value::variant("ConvertError", "Format", vec![]))));
        assert_eq!(parse_int_value(" 1"), Value::Err(Box::new(Value::variant("ConvertError", "Format", vec![]))));
        assert_eq!(parse_int_value("9223372036854775808"), Value::Err(Box::new(Value::variant("ConvertError", "Range", vec![]))));
        assert_eq!(parse_int_value("-9223372036854775809"), Value::Err(Box::new(Value::variant("ConvertError", "Range", vec![]))));
    }

    #[test]
    fn parse_float_classifies_its_tokens_like_the_rule_says() {
        for ok in ["0", "-0", "0.1", "1e23", "5e-324", "1E+2", "-1.5e-7", "0.0e0", "123456789012345678901234567890"] {
            assert!(json_number(ok.as_bytes()), "{}", ok);
        }
        let format = Value::Err(Box::new(Value::variant("ConvertError", "Format", vec![])));
        for bad in ["", "-", "+1", "01", "1.", ".5", "1e", "1e+", "-.5", "0x10", "inf", "NaN", " 1", "1 ", "--1", "1.5.5", "1_000"] {
            assert!(!json_number(bad.as_bytes()), "{:?}", bad);
            assert_eq!(parse_float_value(bad), format, "{:?}", bad);
        }
        assert_eq!(parse_float_value("1e400"), Value::Ok(Box::new(Value::Float(f64::INFINITY))));
        assert_eq!(parse_float_value("-1e400"), Value::Ok(Box::new(Value::Float(f64::NEG_INFINITY))));
        assert_eq!(parse_float_value("0.1"), Value::Ok(Box::new(Value::Float(0.1))));
        match parse_float_value("-0") {
            Value::Ok(v) => assert!(matches!(*v, Value::Float(x) if x.to_bits() == (-0.0f64).to_bits())),
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn put_text_int_writes_digits_and_returns_the_offset_after_them() {
        let mut slot = heap_bytes(vec![0u8; 8]);
        let r = bytes_put_text_int(&mut slot, vec![int(2), int(-45)]).unwrap();
        assert_eq!(r, int(5));
        match &slot {
            Value::Bytes(b) => assert_eq!(&b.data[2..5], b"-45"),
            other => panic!("not Bytes: {}", other),
        }
    }

    #[test]
    fn put_text_int_past_the_end_is_a_run_time_error_with_the_bytes_message() {
        let mut slot = heap_bytes(vec![0u8; 3]);
        assert_eq!(bytes_put_text_int(&mut slot, vec![int(2), int(345)]), Err("bytes index out of range".to_string()));
        assert_eq!(bytes_put_text_int(&mut slot, vec![int(-1), int(1)]), Err("bytes index out of range".to_string()));
    }

    #[test]
    fn quote_text_escapes_nul_and_control_characters() {
        assert_eq!(quote_text("a\0b\x01c\x1fd\x7fe"), "\"a\\0b\\x01c\\x1fd\\x7fe\"");
        assert_eq!(quote_text("a\nb\rc\td\\\"e"), "\"a\\nb\\rc\\td\\\\\\\"e\"");
        assert_eq!(quote_text("x\u{85}y"), "\"x\\u{85}y\"");
    }
}

#[cfg(test)]
mod depth_tests {
    use super::levels_for;

    #[test]
    fn depth_levels_follow_caiman_stack_mb() {
        assert_eq!(levels_for(None), 1_046_496);
        assert_eq!(levels_for(Some("8")), 63_456);
        assert_eq!(levels_for(Some("16")), 128_992);
        assert_eq!(levels_for(Some("1")), 6_112);
        assert_eq!(levels_for(Some("0")), 1_046_496);
        assert_eq!(levels_for(Some("-5")), 1_046_496);
        assert_eq!(levels_for(Some("abc")), 1_046_496);
        assert_eq!(levels_for(Some("")), 1_046_496);
        assert_eq!(levels_for(Some(" 8x")), 63_456);
        assert_eq!(levels_for(Some("+8")), 63_456);
        let _ = levels_for(Some("99999999999999999999"));
    }
}

#[cfg(test)]
mod b1628_slot_env_tests {
    use super::*;

    fn uw_lines(out: &RunOutput) -> Vec<String> {
        assert_eq!(out.error, None, "unexpected error: {:?}\ntrace: {:?}", out.error, out.trace);
        out.trace
            .iter()
            .filter_map(|l| l.split(" prints: ").nth(1))
            .filter(|s| s.starts_with("uw "))
            .map(|s| s.to_string())
            .collect()
    }

    fn run_both(src: &str) -> (Vec<String>, Vec<String>) {
        let (prog, _) = crate::front_end(src).expect("front_end accepts test program");
        let ast_out = run(&prog);
        let rep = crate::checker::check(&prog);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let (mir, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        let mir_out = run_mir(&prog, &mir, None, vec![]);
        (uw_lines(&ast_out), uw_lines(&mir_out))
    }

    #[test]
    fn inner_blocks_and_reused_slots_unwind_in_reverse_order() {
        let src = r#"
            resource type Link closes AppError { fd: Int, on_unwind(self) { print("uw", self.fd); discard self.close(); } }
            impl Error for AppError { code: "E_IO", retryable: false, personal: false }
            enum AppError { Refused }
            fn slow(): Int with Suspend {
                let r1 = Link { fd: 1 };
                {
                    let dead_a = Link { fd: 10 };
                    let dead_b = Link { fd: 11 };
                    discard dead_a.close();
                    discard dead_b.close();
                }
                let r2 = match Some(Link { fd: 2 }) {
                    Some(x) => x,
                    None => Link { fd: 12 },
                };
                if true {
                    let dead_c = Link { fd: 13 };
                    discard dead_c.close();
                }
                let r3 = Link { fd: 3 };
                var i = 0;
                while i < 50 {
                    yield();
                    i = i + 1;
                }
                discard r3.close();
                discard r2.close();
                discard r1.close();
                0
            }
            fn fast(): Int { 1 }
            pub fn main() with Spawn, Suspend {
                discard race(slow, fast);
            }
        "#;
        let (ast_uw, mir_uw) = run_both(src);
        assert_eq!(ast_uw, vec!["uw 3", "uw 2", "uw 1"]);
        assert_eq!(mir_uw, ast_uw);
    }

    #[test]
    fn loop_turns_with_continue_and_try_unwind_in_reverse_order() {
        let src = r#"
            resource type Link closes AppError { fd: Int, on_unwind(self) { print("uw", self.fd); discard self.close(); } }
            impl Error for AppError { code: "E_IO", retryable: false, personal: false }
            enum AppError { Refused }
            fn fail_if(b: Bool): Result[AppError, Int] {
                if b { Err(AppError::Refused) } else { Ok(1) }
            }
            fn slow(): Int with Suspend {
                let outer = Link { fd: 100 };
                var i = 0;
                while i < 50 {
                    if i == 0 {
                        let t0 = Link { fd: 1 };
                        discard t0.close();
                        i = i + 1;
                        continue;
                    }
                    if i == 1 {
                        let res = try {
                            let t1 = Link { fd: 2 };
                            discard t1.close();
                            let k = fail_if(true)?;
                            Ok(k)
                        };
                        let t1b = match res {
                            Ok(_) => Link { fd: 3 },
                            Err(_) => Link { fd: 4 },
                        };
                        discard t1b.close();
                        i = i + 1;
                        continue;
                    }
                    let cur = Link { fd: 200 };
                    yield();
                    discard cur.close();
                    i = i + 1;
                }
                discard outer.close();
                0
            }
            fn fast(): Int { 1 }
            pub fn main() with Spawn, Suspend {
                discard race(slow, fast);
            }
        "#;
        let (ast_uw, mir_uw) = run_both(src);
        assert_eq!(ast_uw, vec!["uw 200", "uw 100"]);
        assert_eq!(mir_uw, ast_uw);
    }

    #[test]
    fn dead_env_slots_cleared_on_pop_continue_break_and_try_exit() {
        // Unchecked AST test verifying that even if a scope exits with a resource still in its slot
        // (block exit PopEnv, while Continue, while Break, or try ? exit), slot clearing removes
        // dead inner-block and loop-turn resources so begin_unwind_quiet keeps R-OWN-9 LIFO order.
        let src = r#"
            resource type Link closes AppError { fd: Int, on_unwind(self) { print("uw", self.fd); discard self.close(); } }
            impl Error for AppError { code: "E_IO", retryable: false, personal: false }
            enum AppError { Refused }
            fn fail(): Result[AppError, Int] { Err(AppError::Refused) }
            fn slow(): Int with Suspend {
                let r1 = Link { fd: 1 };
                {
                    let dead_block = Link { fd: 91 };
                }
                discard try {
                    let dead_try = Link { fd: 92 };
                    let _ = fail()?;
                    0
                };
                var i = 0;
                while i < 3 {
                    let dead_turn = Link { fd: 93 + i };
                    i = i + 1;
                    if i == 1 {
                        continue;
                    }
                    if i == 2 {
                        break;
                    }
                }
                let r2 = Link { fd: 2 };
                var j = 0;
                while j < 50 {
                    yield();
                    j = j + 1;
                }
                discard r2.close();
                discard r1.close();
                0
            }
            fn fast(): Int { 1 }
            pub fn main() with Spawn, Suspend {
                discard race(slow, fast);
            }
        "#;
        let prog = crate::parser::parse(src).expect("parse succeeds");
        let ast_out = run(&prog);
        assert_eq!(uw_lines(&ast_out), vec!["uw 2", "uw 1"]);
    }
}
