//! Type and ownership checker. Runs after the effect checker (see `front_end` in main.rs).
//!
//! Types: `Int` (64-bit signed), the fixed widths `Int8`..`Int64` and `UInt8`..`UInt64`, `Bool`,
//! `String` (also `Str`), `Unit`, `Result[E, T]`, `Channel[T]`, `Cell[T]` (not Send; a stand-in for
//! the calculus's `Cell` in R-SND-1), `unique T`, `borrow T`, and opaque named types. The prototype
//! has no type declarations, so an unknown name is an opaque type. Integer literals have an
//! integer-kinded type variable that takes the width the context requires (R-TYP-1).
//!
//! Rules implemented (docs/spec/CORE_CALCULUS.md ids and stable codes):
//! - R-OWN-2 (E0102): a `unique` value moved by `let`, a by-value call argument, `spawn`, `send`,
//!   `Ok`/`Err`, or `return` cannot be used again. Passing to a `borrow` parameter does not move.
//! - R-OWN-3 (E0103): a `borrow` value is not sent on a channel, not returned, not captured by spawn.
//!   Spawning a function with a `borrow` parameter is always E0103 (at the argument).
//! - R-OWN-4 (E0104): a function returning `borrow` must name a borrow parameter (`borrow[p] T`),
//!   and the returned value must come from that parameter.
//! - R-OWN-5 (E0105): `borrow` as a type argument (also `Ok`/`Err` payloads).
//! - R-OWN-6 (E0106): a non-default mode used where another mode is expected (a borrow or unique
//!   value where an owned one is expected, or a unique value sent where a counted one is expected).
//!   An unmarked parameter is `own` and never triggers E0106 on its own.
//! - R-SND-1 (E0401): a `Cell` (non-Send) value sent on a channel or captured by spawn.
//! - R-SND-2 (E0402): a counted value sent into a `Channel[unique T]`. Sends of counted values into
//!   counted element types are legal.
//! - R-RES-1 (E0501): the error type of `Result` must implement `Error` by an explicit
//!   `impl Error for X { code, retryable, personal }` item (the three fields are required).
//! - R-RES-2 (E0502): `?` only in a function returning `Result`.
//! - R-RES-3 (E0503): `?` with differing error types (no `Convert` impls exist in the prototype).
//! - R-RES-4 (E0504): a `Result` expression statement, or a `let` binding of `Result` never used.
//! - R-RES-5 (E0505): constant `+`, `-`, `*` (and `-` on a literal) whose value is out of range for
//!   the width the expression gets. Constants come from literals only (103.61): a name bound by `let`
//!   is not folded, so an overflow through a name stops the program at run time.
//! - R-RVR-1 (E1101): a function that can suspend and reaches itself through direct or mutual calls
//!   (spawns are not call edges, since spawn is an indirection).
//! - R-OWN-1 (E0101): `x.f = v` only on a `unique` struct value; counted values and borrows are immutable.
//! - R-OWN-7 (E0107): a `resource type X closes E` value is unique and must be closed (`x.close()`)
//!   exactly once, which returns `Result[E, Unit]`. Dropping it open, using it after close or move,
//!   closing it on one `if` branch only, `own(x)` of it, and every `return`, `?` or `try` exit with
//!   it open are E0107. Closing a resource that holds a resource field is E0107 too (finding 33).
//!   E0501 when `E` has no `Error` impl (round 15).
//! - R-OWN-9 (E0805): a resource type without an `on_unwind(self)` clause, or whose `on_unwind`
//!   suspends without a `deadline`.
//! - R-OWN-10 (E0109): a counted type (`struct`, enum) has only counted fields, and a `Cell` of unique data is not
//!   counted (lane 122); a unique type that holds a resource must be declared `resource type`.
//! - R-OWN-8 (E0108): a cycle through a `Cell`, checked once per group of mutually referring types.
//!   A cycle with no `Cell` on it (`List` with an `Option[List]` tail) is accepted.
//! - R-SND-3 (E0403): a struct, enum or Result with a non-Send (`Cell`) field is not Send.
//! - R-RES-2 `try { }` blocks: `?` inside targets the block; the block must be a Result.
//! - R-RES-3 (E0503, E1401): `?` from A to B needs `impl Convert[A, B] for A` with a
//!   `fn convert(self): B` method; the method body is checked against B, and `?` calls it at run time.
//! - R-TYP-1 (E1401): type mismatch. R-TYP-2 (E1402): unresolved name (in checker.rs).
//! - R-TYP-3 (E1403): wrong number of arguments to a function or builtin.
//! - Round 17: R-OWN-11 (E0110, a unique field read where a unique is wanted; `let T{a, ..} = x`
//!   consumes `x`); R-OWN-7 close order and `..` over resource fields (E0107); R-OWN-10 (E0109);
//!   R-CHN-1..4 (E1201, E1204, E1403 for channel arity; E1202, E1205 by method name; E1203 for a
//!   receiver clone); R-SCP-1 (E1301, handles joined once), R-SCP-2 (E1302); R-CAN-1 (E0801 `Cancelled`
//!   case); R-CAN-2 (E0802 `nocancel`); R-SND-5 (E0405), R-SND-6 (E0406), R-SND-7 (E0407), R-SND-8
//!   (E0408). The R-VIS-2 signature rule is reported as E1505 by the package checks (pkg.rs).
//!
//! Errors with no code in docs/spec/CORE_CALCULUS.md (a built-in type given the wrong number of type
//! arguments, unknown effect names) stay `error: ...`. Every diagnostic ends with `at line N`.

use crate::parser::{Arm, AttrVal, BinOp, Block, ConvSite, Expr, ExprKind, FnDef, InstSite, IntSite, IntTy, Lit, Param, Pat, Program, Stmt, TraitSite, Type};
use crate::testlower::{walk_block, Visit};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

type Srcs = BTreeSet<String>;

/// Position context for B-849 E0106 diagnostics (B-1714).
#[derive(Clone, Copy)]
enum CoercePos {
    Param,
    ExplicitParam,
    VarParam,
    ExplicitVarParam,
    Binding,
    Field,
    Value,
}

/// Marks a borrow of an owned local value (not of a parameter).
const LOCAL: &str = "<local>";

/// A fixed-width integer type (R-RES-5). `Int` itself is a separate `Ty::Int`, 64-bit signed.
/// The host resource types (R-IO-5), built in like `Bytes`: resources, unique, closed by `close()`.
const HOST_RESOURCES: &[&str] = &["File", "Conn", "Listener"];

/// The builtin type names a program may write in a signature (B-740, D2): the host resources, the builtin error types, the
/// `arena` handle type, `Handle[T]` of `spawn` and the `Classified[T]` wrapper (R-SND-6) and `Raw[Bytes]` (R-DER-7). An `impl Error for X` type is
/// known to the checker as an error type (`error_impls`).
fn is_host_type_name(name: &str) -> bool {
    HOST_RESOURCES.contains(&name) || matches!(name, "IoError" | "ConvertError" | "DecodeError" | "Full" | "arena" | "Handle" | "Classified" | "Raw")
}

/// The variants of the built-in `IoError` (R-IO-4, lane 192), in tag order: `Failed` is the zeroed one and means any other
/// cause; `TimedOut` is a socket wait that ended by its `net_deadline` (lane 369). The runtime (`rt_io_cause`), the interpreter and the C backend use the same order.
pub const IO_CAUSES: [&str; 5] = ["Failed", "NotFound", "Denied", "Closed", "TimedOut"];

/// The type of a Bytes buffer (R-BYT-1): a unique value with no declaration.
fn bytes_ty() -> Ty {
    Ty::Unique(Box::new(Ty::Named("Bytes".to_string(), Vec::new())))
}

/// Lane 165 (V2): the `if` and `match` arms around a point, outermost first: (branch number, arm index).
type Arms = Rc<Vec<(u32, u32)>>;

/// The reads of each `let` borrow (by binding id): the tick and the arms around each (E0118 liveness, pass 1 to pass 2).
type Uses = HashMap<usize, Vec<(usize, Arms)>>;

/// Whether two points lie in different arms of one `if` or `match`: one run of that branch never reaches both. A loop
/// around the branch runs it again, which the loop's widening covers (a read in the loop is a read at its end).
fn sibling_arms(a: &[(u32, u32)], b: &[(u32, u32)]) -> bool {
    a.iter().zip(b).find(|(x, y)| x != y).is_some_and(|(x, y)| x.0 == y.0)
}

/// The type of a `Vec[T]` (Vec stage A): a unique growable buffer of plain elements (R-OWN-2).
fn vec_ty(elem: Ty) -> Ty {
    Ty::Unique(Box::new(Ty::Vec(Box::new(elem))))
}

/// The type of a typed numeric slice `Slice[T]` (Stage F1.5): a non-resizable view of contiguous elements.
fn slice_ty(elem: Ty) -> Ty {
    Ty::Unique(Box::new(Ty::Slice(Box::new(elem))))
}

fn map_ty(k: Ty, v: Ty) -> Ty {
    Ty::Unique(Box::new(Ty::Named("Map".to_string(), vec![k, v])))
}

fn pair_ty(a: Ty, b: Ty) -> Ty {
    Ty::Named("Pair".to_string(), vec![a, b])
}

fn iter_ty(elem: Ty) -> Ty {
    Ty::Named("Iter".to_string(), vec![elem])
}

fn iter2_ty(a: Ty, b: Ty) -> Ty {
    Ty::Named("Iter2".to_string(), vec![a, b])
}

fn is_std_iter_stub(f: &FnDef) -> bool {
    const NAMES: &[&str] = &[
        "map", "filter", "filter_map", "flat_map", "flatten", "scan",
        "take", "take_while", "skip", "skip_while", "step_by", "enumerate",
        "zip", "chain", "chunks", "windows", "inspect",
        "fold", "reduce", "for_each", "try_fold", "try_fold_ctx", "try_reduce",
        "try_for_each", "count", "sum", "product", "min", "max",
        "min_by_key", "max_by_key", "find", "find_map", "any", "all",
        "position", "partition", "group_by", "count_by", "index_by", "to_map",
        "sort_by", "sort_by_key", "to_vec", "collect_in",
    ];
    NAMES.contains(&f.name.as_str())
        && f.body.stmts.is_empty()
        && matches!(
            &f.body.tail,
            Some(e) if matches!(&e.kind, ExprKind::Call { name, .. } if name == "exit")
        )
}

/// The kind of one argument of a Bytes builtin (`bytes_call`).
#[derive(Clone, Copy)]
enum BArg {
    Int,
    /// A `Float` (`floor`, `to_int`).
    Float,
    Str,
    /// A buffer that is read (a borrow or a unique value, not moved).
    Read,
    /// A buffer that is read and must be owned, not a borrow or a slice (`bytes_cap`, R-BYT-10).
    Owned,
    /// The buffer a builtin changes in place (a unique parameter, R-BYT-1).
    Mut,
    /// A fixed-width integer of this type.
    Num(Width),
    /// A host resource of this name (`File`, `Conn` or `Listener`), borrowed (R-IO-5).
    Host(&'static str),
    /// Any fixed-width integer (`widen`, R-BYT-8).
    Width,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Width {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
}

impl Width {
    fn from_name(name: &str) -> Option<Width> {
        Some(match name {
            "Int8" => Width::I8,
            "Int16" => Width::I16,
            "Int32" => Width::I32,
            "Int64" => Width::I64,
            "UInt8" => Width::U8,
            "UInt16" => Width::U16,
            "UInt32" => Width::U32,
            "UInt64" => Width::U64,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Width::I8 => "Int8",
            Width::I16 => "Int16",
            Width::I32 => "Int32",
            Width::I64 => "Int64",
            Width::U8 => "UInt8",
            Width::U16 => "UInt16",
            Width::U32 => "UInt32",
            Width::U64 => "UInt64",
        }
    }

    /// Inclusive value range of the width.
    fn range(self) -> (i128, i128) {
        match self {
            Width::I8 => (i8::MIN as i128, i8::MAX as i128),
            Width::I16 => (i16::MIN as i128, i16::MAX as i128),
            Width::I32 => (i32::MIN as i128, i32::MAX as i128),
            Width::I64 => (i64::MIN as i128, i64::MAX as i128),
            Width::U8 => (0, u8::MAX as i128),
            Width::U16 => (0, u16::MAX as i128),
            Width::U32 => (0, u32::MAX as i128),
            Width::U64 => (0, u64::MAX as i128),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Ty {
    /// `Int`: 64-bit signed.
    Int,
    /// `Float`: 64-bit IEEE 754. Arithmetic never stops the program; there is no `Eq`-derived hashing (docs/design/DATA_MODEL.md).
    Float,
    /// A fixed-width integer other than `Int`.
    Width(Width),
    Bool,
    Str,
    Unit,
    /// Type of a diverging expression (`return`); unifies with anything.
    Never,
    Var(usize),
    Named(String, Vec<Ty>),
    /// `Result[E, T]`: error type first.
    Result(Box<Ty>, Box<Ty>),
    /// `Option[T]`: a builtin beside `Result`, with the variants `Some(T)` and `None` (lane 116).
    Option(Box<Ty>),
    /// The element type of a `Vec[T]` (Vec stage A). A `Vec[T]` is always `Unique(Vec(T))`, as `Bytes` is `Unique(Bytes)`.
    Vec(Box<Ty>),
    /// The element type of a typed numeric `Slice[T]` (Stage F1.5: `Float` or `Int` only).
    Slice(Box<Ty>),
    Channel(Box<Ty>),
    Cell(Box<Ty>),
    Unique(Box<Ty>),
    Borrow(Box<Ty>),
    /// `Sender[T]`: a counted sender end (R-CHN-3, cloneable).
    Sender(Box<Ty>),
    /// `Receiver[T]`: a receiver end. Declared as `unique Receiver[T]` (R-CHN-3), so it is never cloned.
    Receiver(Box<Ty>),
    /// The join handle of a spawned riverflow, with the spawned function's result type (R-SCP-1).
    Handle(Box<Ty>),
    /// A type parameter `T` of a generic function, inside its body (lane 035 S1, R-TRT-5): only the methods of its
    /// bounds apply to a value of this type.
    Param(String),
    /// `dyn Trait` of a sealed trait (lane 035 S3, R-TRT-9): a value of one implementor, counted or `unique` as the
    /// wrapper says. `mono.rs` lowers it to the enum `Trait$dyn` with one variant per implementor.
    Dyn(String),
    /// `T@a` (R-REG-1, lane 112): a value in the region of an `arena` block, by the block's index in `Ck::arenas`. It wraps
    /// a leaf (a `Bytes` buffer, a struct or enum, a `dyn` or a channel end), never `unique`, `borrow`, `Cell`, `Result`,
    /// `Option` or `Vec`, which carry it in their arguments, so the region travels with the type through every form.
    At(Box<Ty>, usize),
    /// `fn(P1, ..): R [with E1, ..]`: function type (P6b-1).
    Fn {
        params: Vec<Ty>,
        param_vars: Vec<bool>,
        ret: Box<Ty>,
        effects: Vec<String>,
    },
}

#[derive(Debug, Clone)]
struct CaptureEntry {
    id: usize,
    name: String,
    ty: Ty,
    is_var: bool,
    moved: bool,
    mutated: bool,
    once_fn: bool,
    consumed_in_body: bool,
}

#[derive(Debug, Clone)]
struct LambdaCaptureScope {
    outer_fn_id_max: usize,
    escaping: bool,
    captures: BTreeMap<usize, CaptureEntry>,
    #[allow(dead_code)]
    line: usize,
}

#[derive(Debug, Clone)]
struct PendingLambda {
    inst: InstSite,
    line: usize,
    escaping: bool,
    body_has_try: bool,
    param_tys: Vec<Ty>,
    param_vars: Vec<bool>,
    ret_ty: Ty,
    effects: Vec<String>,
    captures: Vec<CaptureEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptureRecord {
    pub line: usize,
    pub escaping: bool,
    pub captures: Vec<(String, String)>,
    pub is_send: bool,
}

/// A call of a generic function whose type arguments are not known until the end of the calling function (lane 035
/// S1): the call's instantiation site, the type variable of each type parameter, and the parameters with their bounds.
struct PendingInst {
    callee: String,
    site: InstSite,
    vars: Vec<Ty>,
    tparams: Vec<(String, Vec<String>)>,
    line: usize,
    /// The call wrote its type arguments (lane 459): the resolved ones keep the mark, so a second pass reads them as written.
    explicit: bool,
}

struct PendingConvert {
    arg_ty: Ty,
    ret_ty: Ty,
    arena: Option<usize>,
    read_src: Option<String>,
    from_field: bool,
    line: usize,
    site: InstSite,
}

/// `t` with each type parameter in `map` replaced by its type (lane 035 S1).
fn subst_ty(t: &Ty, map: &HashMap<String, Ty>) -> Ty {
    let b = |x: &Ty| Box::new(subst_ty(x, map));
    match t {
        Ty::Param(p) => map.get(p).cloned().unwrap_or_else(|| t.clone()),
        Ty::Named(n, args) => Ty::Named(n.clone(), args.iter().map(|a| subst_ty(a, map)).collect()),
        Ty::Result(e, x) => Ty::Result(b(e), b(x)),
        Ty::Option(x) => Ty::Option(b(x)),
        Ty::Vec(x) => Ty::Vec(b(x)),
        Ty::Slice(x) => Ty::Slice(b(x)),
        Ty::Channel(x) => Ty::Channel(b(x)),
        Ty::Cell(x) => Ty::Cell(b(x)),
        Ty::Unique(x) => Ty::Unique(b(x)),
        Ty::Borrow(x) => Ty::Borrow(b(x)),
        Ty::Sender(x) => Ty::Sender(b(x)),
        Ty::Receiver(x) => Ty::Receiver(b(x)),
        Ty::Handle(x) => Ty::Handle(b(x)),
        Ty::At(x, r) => Ty::At(b(x), *r),
        Ty::Fn { params, param_vars, ret, effects } => Ty::Fn {
            params: params.iter().map(|p| subst_ty(p, map)).collect(),
            param_vars: param_vars.clone(),
            ret: b(ret),
            effects: effects.clone(),
        },
        other => other.clone(),
    }
}

fn vars_or_params_mention(t: &Ty, tp: &str) -> bool {
    match t {
        Ty::Param(p) => p == tp,
        Ty::Named(_, args) => args.iter().any(|a| vars_or_params_mention(a, tp)),
        Ty::Result(e, x) => vars_or_params_mention(e, tp) || vars_or_params_mention(x, tp),
        Ty::Option(x)
        | Ty::Vec(x)
        | Ty::Slice(x)
        | Ty::Channel(x)
        | Ty::Cell(x)
        | Ty::Unique(x)
        | Ty::Borrow(x)
        | Ty::Sender(x)
        | Ty::Receiver(x)
        | Ty::Handle(x)
        | Ty::At(x, _) => vars_or_params_mention(x, tp),
        Ty::Fn { params, ret, .. } => params.iter().any(|p| vars_or_params_mention(p, tp)) || vars_or_params_mention(ret, tp),
        _ => false,
    }
}

/// Why a trait is not object-safe (R-TRT-6, lane 035 S3): a generic method, or `Self` outside the receiver. A method
/// without a receiver is a constructor, absent from the `dyn` view, so it is not checked.
fn object_safety_problem(ms: &[FnDef]) -> Option<String> {
    fn mentions_self(t: &Type) -> bool {
        t.name == "Self" || t.args.iter().any(mentions_self)
    }
    for m in ms {
        if !m.tparams.is_empty() {
            return Some(format!("`{}` is generic", m.name));
        }
        if m.params.first().map_or(true, |p| p.name != "self") {
            continue;
        }
        // A `var self` method changes its receiver in place; a `dyn` holds a copy of it, so the change would be lost (R-VAR-3).
        if m.params.first().map_or(false, |p| p.ty.name == "var") {
            return Some(format!("`{}` takes `var self`, which changes the receiver in place and cannot go through a copy", m.name));
        }
        if m.params.iter().skip(1).any(|p| mentions_self(&p.ty)) || m.ret.as_ref().map_or(false, mentions_self) {
            return Some(format!("`{}` mentions `Self` outside its receiver", m.name));
        }
    }
    None
}

/// The name a type has in an impl or an instance (`impl Ord for Int`, `max[Int]`); `None` for the types that have none.
fn impl_key(t: &Ty) -> Option<String> {
    match t {
        Ty::Int => Some("Int".to_string()),
        Ty::Float => Some("Float".to_string()),
        Ty::Bool => Some("Bool".to_string()),
        Ty::Str => Some("Str".to_string()),
        Ty::Width(w) => Some(w.name().to_string()),
        Ty::Named(n, args) if args.is_empty() => Some(n.clone()),
        _ => None,
    }
}

/// The region annotations written in a type, at any depth (`Rec@a`, `Option[Rec@a]`, or an empty `Rec@` outside a struct field).
fn written_regions(t: &Type, out: &mut Vec<String>) {
    if let Some(r) = &t.region {
        out.push(r.clone());
    }
    for a in &t.args {
        written_regions(a, out);
    }
}

/// The builtin types a program may write an `impl` for (lane 035 S1 slice 2): `impl Ord for Int`.
pub(crate) fn builtin_impl_type(n: &str) -> bool {
    matches!(n, "Int" | "Float" | "Bool" | "Str" | "Bytes") || Width::from_name(n).is_some()
}

/// The source parameter of a declared `borrow[p] T` result (R-OWN-4); `None` for an owned or unnamed result.
fn decl_ret_src(ret: &Option<Type>) -> Option<String> {
    match ret {
        Some(t) if t.name == "borrow" => t.source.clone(),
        _ => None,
    }
}

/// A checked expression: its type, and for a borrow the parameters it comes from.
#[derive(Debug, Clone)]
struct V {
    ty: Ty,
    srcs: Srcs,
    /// A value built here by a struct or enum literal: a new value, so it may be bound `unique`
    /// without a mode conversion (R-OWN-6 does not apply to a fresh value).
    fresh: bool,
    /// The value is a read of a `unique` field, which is a borrow (R-OWN-11, E0110 where a unique is wanted).
    from_field: bool,
    /// The value is a `Cell.get` of an owned payload: a borrow that no name may keep as an owner (R-REG-5, B-694).
    from_cell: bool,
    /// The owned bindings (by id) this value borrows from: a read of an owned name is its own root, a
    /// borrow keeps the roots of what it was made from (R-VAR-4, E0118).
    roots: BTreeSet<usize>,
    /// Lane 911 (B-2185): the value is, or an `if`/`match`/block yields, a non-moving read of a field that owns a unique payload: a
    /// borrow of the field's owner under an owned type, so it may not leave the scope of a root in `roots` (E0104).
    lent_field: bool,
    /// Lane 916 (B-2193): the roots those `lent_field` reads borrow from. `roots` also holds the root of a node take-out, which
    /// moves its root and lends nothing, so the E0104 checks of a lent field read this set and not `roots`.
    lent_roots: BTreeSet<usize>,
    /// B-1711: `Unit` came from a `spawn` in tail position of a block (which drops its join handle per R-EFF-7).
    tail_spawn: bool,
    /// Closure value properties propagated across bindings, structs, variants, branches, and calls (Part C).
    fn_once: bool,
    fn_not_send: Option<String>,
    fn_non_idemp: Option<(usize, String)>,
    fn_is_idemp: bool,
}

/// A struct or enum declaration (R-OWN-7, R-OWN-8, R-SND-3). For an enum, `fields` holds the
/// payload types of all variants, which is all the cycle and Send checks need.
#[derive(Debug, Clone)]
struct AdtDef {
    /// `resource type`: a linear OS resource (R-OWN-7).
    resource: bool,
    /// `unique type` or `resource type`: values are unique (R-OWN-10).
    unique: bool,
    is_enum: bool,
    line: usize,
    fields: Vec<(String, Ty)>,
    /// The close error type of a resource type (R-OWN-7).
    closes: Option<Ty>,
    /// Fields written `T@`: they hold a value of the arena the holder lives in (R-REG-5).
    holder: HashSet<String>,
}

#[derive(Debug, Clone)]
struct Sig {
    params: Vec<(String, Ty)>,
    /// Parameters that are read (D3): unmarked unique-kind in a `// modes: new` file. Diagnostics name them (D4).
    reads: Vec<bool>,
    /// Parameters that read a `unique dyn T` (`// modes: new`): counted `dyn T` arguments are rejected (B-1479).
    read_unique_dyn: Vec<bool>,
    /// Parameters written `var T` (R-VAR-3): a call-scoped mutable borrow of the caller's buffer.
    var_params: Vec<bool>,
    ret: Ty,
    ret_src: Option<String>,
    /// The type parameters with their bounds (lane 035 S1); empty when the function is not generic.
    tparams: Vec<(String, Vec<String>)>,
    /// Which parameters require `idempotent fn(...)` callbacks (Part C / `par_map_io_retry`).
    idempotent_fn_params: Vec<bool>,
    /// Deferred generic `convert` obligations `(from_ty, to_tparam, line)` verified at call/spawn instantiation sites.
    needs_converts: Vec<(Ty, String, usize)>,
}

#[derive(Debug, Clone)]
struct Var {
    name: String,
    id: usize,
    ty: Ty,
    /// When this binding is the name of an `arena` block, the block's region (its index in `Ck::arenas`).
    arena_id: Option<usize>,
    srcs: Srcs,
    is_let: bool,
    /// Bound by `var` (R-VAR-1): may be assigned by `x = e;` (R-VAR-2).
    is_var: bool,
    /// A `var` parameter (R-VAR-3): borrowed for the call, never moved, stored or assigned.
    is_varparam: bool,
    /// A read parameter (D3): a changed-in-place or returned/sent/spawned use is named with `write own` or `write var` (D4).
    read: bool,
    /// A parameter of the function being checked (lane 325 fix round 325b, B-773): its borrow outlives every call in the body.
    is_param: bool,
    /// The owned bindings (by id) a `let`-bound borrow borrows from (R-VAR-4).
    roots: BTreeSet<usize>,
    /// A binder (`match` arm or `is` payload) of an owned scrutinee: a field read of it that is the value of its arm, branch or block
    /// is a borrow that dies with the binder (lane 894, B-2069, B-2073).
    from_owned: bool,
    /// Escaping closure tracking carried on bindings (Part C).
    fn_once: bool,
    fn_not_send: Option<String>,
    fn_non_idemp: Option<(usize, String)>,
    fn_is_idemp: bool,
    line: usize,
    used: bool,
}

/// One enclosing `while` for the move state (R-LOP-3): the binding-id watermark at its start, the move state at
/// each `break`, the moves (binding id, line) inside the loop of bindings from before it, and the ones that are E0114.
struct LoopMoves {
    start_id: usize,
    breaks: Vec<HashMap<usize, usize>>,
    open_breaks: Vec<HashMap<usize, usize>>,
    sites: BTreeSet<(usize, usize)>,
    open_sites: BTreeSet<(usize, usize)>,
    flagged: BTreeSet<(usize, usize)>,
    open_flagged: BTreeSet<(usize, usize)>,
}

struct Ck {
    /// The foreign handles, `@repr(c)` structs and other program types, as the C-ABI stability check reads them (lane 315).
    foreign_types: ForeignTypes,
    errs: Vec<String>,
    /// Lint notes: not errors, printed with the front end's notes (R-REG-6).
    notes: Vec<String>,
    subst: Vec<Option<Ty>>,
    sigs: HashMap<String, Sig>,
    vars: Vec<Var>,
    /// Moved unique bindings (by binding id) and the line of the move.
    moved: HashMap<usize, usize>,
    /// B-2103: append-only log of transitions on `moved` `(id, added)` for O(delta) `moved_since` queries.
    move_log: Vec<(usize, bool)>,
    /// B-1955: bindings moved while their type could still become a moved type (`Ty::Var`, open `Result`/`Option`), by id -> line.
    open_moved: HashMap<usize, usize>,
    /// Subsequent uses of an `open_moved` binding while its type was still open, rechecked in `finish_fn` and after all bodies.
    open_move_uses: Vec<(usize, String, Ty, usize, usize)>,
    late_open_move_uses: Vec<(usize, String, Ty, usize, usize)>,
    /// Open bindings moved inside a `while` loop from before the loop (E0114 if they resolve to a moved type):
    /// (binding id, name, type, while header line, move line).
    open_loop_moves: Vec<(usize, String, Ty, usize, usize)>,
    late_open_loop_moves: Vec<(usize, String, Ty, usize, usize)>,
    next_id: usize,
    /// Every `arena` block checked so far (R-REG-1, lane 112): its name and the block it is nested in. A region is an index here,
    /// so two blocks of one name are two regions.
    arenas: Vec<(String, Option<usize>)>,
    /// Beside each type variable in `subst`: the innermost arena block open where it was made. A variable never takes a type that
    /// mentions a region its scope cannot see (the level check of R-REG-2): an outer value cannot hold an inner arena's value.
    var_scope: Vec<Option<usize>>,
    /// Set by `unify` when it fails because of a region (a mismatch or the level check), so the error is E0202, not E1401.
    reg_clash: Option<usize>,
    cur_fn: String,
    /// Lane 919 (B-2202): the function being checked is a method of an `impl Trait for Type` item (`FnDef::impl_method`).
    cur_is_method: bool,
    cur_ret: Ty,
    cur_ret_src: Option<String>,
    cur_is_result: bool,
    /// Type variables made from integer literals; they may only become an integer type.
    int_vars: HashSet<usize>,
    /// Integer-kinded variables that may not become `Float` (see `commit_whole`).
    no_float: HashSet<usize>,
    /// Constant value of each immutable `let` in the current function, by binding id (R-RES-5).
    /// Integer expressions with a constant value: value, type, line. Range-checked at the end of
    /// the function, once the widths are known.
    pending: Vec<(i128, Ty, usize)>,
    /// Operands of `%`, `&`, `|`, `^`, `<<`, `>>` and `~`: whole numbers only, so a `Float` here is an error.
    int_only: Vec<(Ty, usize, &'static str)>,
    /// `var` declarations whose type still had an open variable at the E0111 test: name, binding id, type, line.
    /// Tested again in `finish_fn`, once the type is fixed (lane 448, B-923).
    open_vars: Vec<(String, usize, Ty, usize)>,
    /// Integer sites (literals, operations, negations) with their type variable: each site is set to the
    /// resolved `IntTy` at the end of the function (DECISIONS.md 22.2).
    widths: Vec<(IntSite, Ty)>,
    /// Type names with an explicit `impl Error` (R-RES-1). `String` is written `String`.
    error_impls: HashSet<String>,
    /// Every type name with an `impl Error` anywhere in the program, known before any signature is converted (B-740: such a
    /// name needs no struct or enum, and `error_impls` is filled only after the enum payloads are converted).
    error_impl_names: HashSet<String>,
    /// Structs and enums by name.
    adts: HashMap<String, AdtDef>,
    /// Enum variants: name, payload types.
    variants: HashMap<String, Vec<(String, Vec<Ty>)>>,
    /// `impl Convert[From, To]` pairs (R-RES-3), by normalized type name, with the name of the
    /// `convert` function each one calls.
    converts: HashMap<(String, String), String>,
    /// User traits (R-TRT-1): trait name to its method names.
    trait_decls: HashMap<String, Vec<String>>,
    /// `impl Trait for Type` pairs of user traits (R-TRT-1, R-TRT-3), as (trait, type).
    trait_impls: HashSet<(String, String)>,
    /// The type parameters in scope while a signature or a generic body is converted (lane 035 S1).
    tparams_in_scope: Vec<String>,
    /// The bounds of the type parameters of the function being checked, by name.
    tbounds: Vec<(String, Vec<String>)>,
    /// Each user trait's method signatures, for the bound-method signatures of a generic body.
    trait_fns: HashMap<String, Vec<FnDef>>,
    /// The sealed traits (lane 035 S3, R-TRT-9): the only traits a `dyn` may name in this slice.
    sealed: HashSet<String>,
    /// Lane 447 (B-868, B-774): the facts the package rules read after the type check.
    pkg_facts: PkgFacts,
    /// The registries of `// modes: new` files (G1): their generated `R$call` lends a read `dyn` on to the entry.
    read_registries: HashSet<String>,
    /// The `dyn` diagnostics already given, by text and line (lane 035 S3): one report per use.
    reported: HashSet<String>,
    /// Calls of generic functions in the body being checked, whose type arguments are fixed at its end.
    pending_insts: Vec<PendingInst>,
    /// Generic `spawn` calls in the body being checked (verified without requiring `InstSite` on `ExprKind::Spawn`).
    pending_spawn_insts: Vec<(String, Vec<Ty>, Vec<(String, Vec<String>)>, usize)>,
    /// Direct `convert(x)` calls whose target type is inferred from the surrounding context (B-1478).
    pending_converts: Vec<PendingConvert>,
    /// Deferred generic `convert` obligations accumulated while checking the current function.
    cur_fn_needs_converts: Vec<(Ty, String, usize)>,
    /// Non-`Send` `fn` arguments passed at generic call/spawn sites `(var_id, line)` checked after type resolution.
    pending_send_fn_args: Vec<(Option<String>, usize, &'static str)>,
    /// Lane 342 (D3): the type and line of each sink (`print`, `log`, `__unit`, `__bench`) and comparison seen in the function, checked
    /// again when the function ends, because a type that is still open at the sink may become a wrapper later (fail closed).
    wrapper_sites: Vec<(Ty, usize, String)>,
    /// The sites of `wrapper_sites` whose type was still open when their function ended (an inferred return type of a function
    /// checked later); checked once more when every body is done (lane 342, Opus validation B1).
    late_wrapper_sites: Vec<(Ty, usize, String)>,
    /// Lane 514 (B-1752): the type, line and action of each sink or comparison whose value type was still open when it was checked
    /// (a `Vec` may fill the type later); looked at again when the function ends, then once more when every body is done.
    vec_sites: Vec<(Ty, usize, String)>,
    late_vec_sites: Vec<(Ty, usize, String)>,
    /// B-1358: equality comparisons whose operand type was still open at `==`/`!=` (e.g. `var o = None; o == None; o = Some(x)`).
    eq_param_sites: Vec<(Ty, usize)>,
    /// Lane 550 (B-1853): the element type and line of each `join` whose handle type was still open (a later `send` may fix the
    /// element of a channel of handles); the Send check of lane 506 runs when the function ends, then once more when every body is done.
    join_sites: Vec<(Ty, usize)>,
    nested_sites: Vec<(Ty, usize)>,
    late_nested_sites: Vec<(Ty, usize)>,
    late_join_sites: Vec<(Ty, usize)>,
    bcast_sites: Vec<(Ty, usize)>,
    late_bcast_sites: Vec<(Ty, usize)>,
    /// The instantiation site of the call that `expr_kind` is about to check; `call` takes it.
    cur_inst: Option<InstSite>,
    /// Arena blocks open here, outermost first (R-REG-1, R-REG-4).
    regions: Vec<usize>,
    /// Enclosing `try` blocks, innermost last: the block's Result type and the first variable
    /// index it owns (R-RES-2). `?` exits the innermost one.
    try_stack: Vec<(Ty, usize)>,
    /// Beside each `try_stack` entry, the innermost arena block open at the `try`: a `?` that exits into it carries no other region.
    try_scope: Vec<Option<usize>>,
    /// Resource bindings already reported as leaked, so one leak is one error (R-OWN-7).
    leak_reported: HashSet<usize>,
    /// The (root, line) pairs `root_check` reported: a move on the same line as an assignment of the same root adds no second E0118.
    root_reported: HashSet<(usize, usize)>,
    /// Statics by name and type (R-SND-7).
    statics: HashMap<String, Ty>,
    /// Names of `idempotent fn` declarations (R-SND-5).
    idempotent: HashSet<String>,
    /// Destructured resource bindings: binding id to (destructuring group, declaration index of the
    /// field), so a close out of declared order is E0107 (R-OWN-7).
    field_group: HashMap<usize, (usize, usize)>,
    next_group: usize,
    /// Enclosing `while` loops, innermost last: the variable count and the binding id counter at the loop's
    /// start. `break` checks the resources declared since the first (R-LOP-2, R-OWN-7); a binding older
    /// than the second that is moved in the body is moved again by the next iteration (R-LOP-3).
    loops: Vec<(usize, usize)>,
    /// The move state of each enclosing `while`, innermost last, parallel to `loops` (R-LOP-3).
    loop_moves: Vec<LoopMoves>,
    /// E0114 sites already reported (binding id, move line): a move in a nested loop is reported once.
    e0114_reported: HashSet<(usize, usize)>,
    /// The move state at each `?` of each enclosing `try` block, innermost last (R-RES-2, R-LOP-3).
    try_moves: Vec<Vec<HashMap<usize, usize>>>,
    try_open_moves: Vec<Vec<HashMap<usize, usize>>>,
    /// Enclosing `with` blocks, innermost last (R-OWN-12): the binding id of the resource, its index in `vars`, the `vars`
    /// index a `?` written at the `with` leaves to (its `try` block's start, else 0), and the count of `try` blocks open at
    /// the `with` (a close error ends the innermost of them). Every exit of a block closes its open binding, so an exit never
    /// reports it as a leak.
    withs: Vec<(usize, usize, usize, usize)>,
    /// Variables (by id) moved into a by-value parameter of a user function: a later use of a Bytes one
    /// gets the `declare the parameter as borrow` help (R-OWN-2).
    moved_to_arg: HashSet<usize>,
    /// Lane 576 (D1): the temporary facts of this pass (`PkgFacts::temps`) and, while it runs, the aliasing and copy reads as
    /// lists (they become sets only when the program holds a temporary).
    temp_facts: TempFacts,
    temp_aliasing: Vec<usize>,
    temp_copies: Vec<usize>,
    /// lane 129 (U1): the next `dyn` coercion is the argument of a `borrow` parameter, so a unique operand is lent, not moved.
    lend_arg: bool,
    /// Lane 293 (B-684): the consuming position whose operand is the field read evaluated next (`at_field`), taken by `field`:
    /// E0110 names it, and a bare `discard` operand is never a take-out a node allows (C empties no field there).
    take_at: Option<&'static str>,
    /// Binding ids read by `var_use`, in order: a call's arguments are the spans of this log (E0118).
    reads: Vec<usize>,
    /// Roots changed (a `var` argument, a mutating builtin's buffer) or assigned (`b = ..`, a field, an element), in order, with
    /// the verb: a root that an earlier argument of a call lends is E0118 when a later argument changes it (R-VAR-4, lane 294).
    changes: Vec<(usize, &'static str)>,
    /// Lane 504 (B-1294): for an entry of `changes` that a call of a function that sets a cell made, the callee's name (by index).
    set_by: HashMap<usize, String>,
    /// B-1913: `changes` indices whose cell-set E0118 was already reported at the inner `set_method` or callee, so `lent_check` skips a duplicate.
    cell_set_reported: HashSet<usize>,
    /// Lane 504 (B-1294, D2): the roots that an argument lent as a borrow of the contents (`view_lends`), not only as the holder by
    /// its bare name: a set of the cell by a later argument invalidates the first and not the second.
    view_lent: Vec<usize>,
    /// Whether the scrutinee of the last `is` pattern checked was an owned value (not a `borrow`): its binders are `from_owned` (lane 894).
    scrut_owned: bool,
    /// Whether the scrutinee of the last `is` pattern checked mentions a type refused with E0109 (B-1746).
    scrut_e0109: bool,
    /// Type names refused with E0109 in `check_counted_field` (B-1746).
    e0109_types: HashSet<String>,
    /// Binding ids already refused with a primary ownership/declaration error (E0109, E0111, E0107, E0114),
    /// so trailing E0118 diagnostics on those bindings are suppressed (B-1746).
    poisoned_e0118_vars: HashSet<usize>,
    /// E0118 diagnostics emitted so far: `(root_id, line, formatted_text)`, for suppressing trailing cascades
    /// when E0107 or E0114 fires at/before that line on the same binding (B-1746).
    fn_e0118_errs: Vec<(usize, usize, String)>,
    /// Lane 593 (B-2090): set by `block` (a statement `if`, a tail `if`) and `match_expr` (an arm body `if`) right before they check
    /// that `if`; `if_expr` takes it first.
    narrow_pos: bool,
    /// Lane 504 (B-1294, D1): the user functions that may set a `Cell` field (`cell_setters`).
    cell_setters: HashSet<String>,
    /// Lane 515: the `borrow` parameters each user function sets a cell through (`cell_set_params`), by function name.
    cell_set_params: HashMap<String, Vec<bool>>,
    /// Lane 515 (D2): `(root, callee)` for each call so far in this function that sets a cell through the holder `root` it was given.
    param_sets: Vec<(usize, String)>,
    /// Position in the evaluation order of the current function: one tick per variable read (E0118 liveness).
    tick: usize,
    /// Owned values in flight as operands of the call-like expressions being evaluated: (nesting depth, line, whether it
    /// is a Bytes, a Vec or an owning `Result`, the kinds lane 027 reported). One alive when a later operand suspends is a
    /// frame temporary the cancel unwind cannot free (E0119; the set is `held_owned`, DECISIONS 117.292).
    temps: Vec<(usize, usize, bool)>,
    /// User functions that suspend (declared or inferred `Suspend`).
    suspending: HashSet<String>,
    /// The binding id counter when the current function started: ticks are per function, so only its bindings are widened.
    fn_first_id: usize,
    /// `subst` index where the current function started, so `finish_fn` compresses only this function's type vars.
    fn_first_subst: usize,
    /// Depth of the call-like expressions being evaluated: a variable read inside one counts as used at its end,
    /// so an argument evaluated earlier is still live while a later argument changes its root.
    hold: usize,
    /// Depth of the positions that keep an operand's temporaries to the end of the statement without being a call (lane 441,
    /// D2): the operands of a binary operator or an index, and the condition of an `if` or `while`. Unlike `hold` it does not
    /// touch the last-use bookkeeping of `let` borrows; `note_temp` reads both.
    lift: usize,
    /// `let` borrows read while `hold` is above zero, with the arms around the read, committed at the end of the
    /// outermost call-like expression.
    held: Vec<(usize, Arms)>,
    /// The ticks of the reads of each `let` borrow (by id), each with the arms around it, widened over loops that contain
    /// a later iteration (E0118 liveness).
    last_use: Uses,
    /// `last_use` of the first pass: with it a `let` borrow blocks E0118 only before a later read that is not in a
    /// sibling arm (lane 165). `None` is the lexical rule.
    live_in: Option<Uses>,
    /// Lane 165 (V2): the `if` and `match` arms around the current point, outermost first, as (branch number, arm index).
    arms: Arms,
    /// The branches numbered so far in the current function.
    branches: u32,
    /// Effective effect sets (declared or inferred) of all user functions, for `Ty::Fn` and `capture_report`.
    fn_effects: HashMap<String, Vec<String>>,
    /// Non-escaping `(fn_name, param_idx)` pairs for lambda escape inference.
    non_escaping_params: HashSet<(String, usize)>,
    /// `(fn_name, param_idx)` pairs whose `fn` argument crosses into `spawn` or `send`.
    spawned_fn_params: HashSet<(String, usize)>,
    /// True while evaluating a non-escaping HOF argument expression.
    in_non_escaping_arg: bool,
    /// Expected `Ty::Fn` when typing a lambda argument (`(params, param_vars, ret, effects)`).
    expected_fn: Option<(Vec<Ty>, Vec<bool>, Ty, Vec<String>)>,
    /// Stack of active lambda capture scopes (innermost last).
    capture_stack: Vec<LambdaCaptureScope>,
    /// Captured `var` binding ids from the last evaluated lambda expression (for call-site `E0118`).
    last_lambda_var_caps: Vec<(usize, String)>,
    /// Pending lambdas to finalize after `int_vars` default to `Int` in `finish_fn`.
    pending_lambdas: Vec<PendingLambda>,
    /// Capture audit records collected across the program.
    capture_records: Vec<CaptureRecord>,
    /// `templower` `let tmp#N = __lam#...;` forwarder `var` capture IDs for HOF `E0118` checking.
    tmp_lam_caps: HashMap<String, Vec<(usize, String)>>,
    /// Effect variables currently in scope (from the enclosing function signature's `[..., E]`).
    eff_vars_in_scope: HashSet<String>,
    /// True while converting `std/iter.cm` declaration stub signatures.
    in_iter_stub: bool,
    /// True while checking a `flat_map` callback body whose return `Iter[B]` is consumed by `flat_map`.
    in_flat_map_cb: bool,
    /// Deferred trait bound checks (`Numeric`, `Ord`, `Hash+Eq+Encode`) for iterator consumers.
    iter_bound_sites: Vec<(Ty, &'static str, usize, &'static str)>,
    /// Deferred `Vec` element checks for iterator consumers (`to_vec`, `partition`, `group_by`, `sort_*`).
    iter_vec_elem_sites: Vec<(Ty, usize)>,
    /// Deferred `Error` checks for `try_fold` / `try_reduce` / `try_for_each` / `try_fold_ctx`.
    iter_err_sites: Vec<(Ty, usize)>,
    /// Deferred `Convert[CtxErr, ErrT]` checks for `try_fold_ctx`.
    iter_ctx_err_sites: Vec<(Ty, usize)>,
    /// Active `for x in src` / `for (i, x) in src` synthetic source metadata keyed by `__for_src#N`.
    for_srcs: HashMap<String, ForSrcInfo>,
}

#[derive(Clone)]
struct ForSrcInfo {
    elem_ty: Ty,
    idx2_ty: Option<Ty>,
    used_idx: bool,
    roots: Vec<(usize, String)>,
    srcs: BTreeSet<String>,
}

/// The `IntTy` of a fixed-width type (`Int` is `Ty::Int`, not a `Width`).
fn int_ty(w: Width) -> IntTy {
    match w {
        Width::I8 => IntTy::Int8,
        Width::I16 => IntTy::Int16,
        Width::I32 => IntTy::Int32,
        Width::I64 => IntTy::Int64,
        Width::U8 => IntTy::UInt8,
        Width::U16 => IntTy::UInt16,
        Width::U32 => IntTy::UInt32,
        Width::U64 => IntTy::UInt64,
    }
}

/// Overflow policies of `channel(capacity, policy)` (R-CHN-4).
const OVERFLOW_POLICIES: &[&str] = &["Block", "DropNewest", "DropOldest", "Fail"];

/// Required fields of `impl Error for X` (R-RES-1) and the literal kind each must have.
const ERROR_FIELDS: &[(&str, &str)] = &[("code", "string"), ("retryable", "bool"), ("personal", "bool")];

/// Type- and ownership-check a program. `inferred` is the effect checker's inferred set for each
/// private function without a `with` clause. Returns diagnostics sorted by line. (Lane 576: `--time-front` calls `check_infer_facts`
/// now, so only the tests call this.)
#[allow(dead_code)]
pub fn check(prog: &Program, inferred: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    check_with_notes(prog, inferred).0
}

/// The checker's errors, and its notes (lint notes such as an unbudgeted arena, R-REG-6).
#[allow(dead_code)]
pub fn check_with_notes(prog: &Program, inferred: &BTreeMap<String, Vec<String>>) -> (Vec<String>, Vec<String>) {
    let (errs, notes, _) = check_infer(prog, inferred);
    (errs, notes)
}

/// As `check_with_notes`, and the return types inferred for `fn f(x) = expr;` (name and type), for the caller to write
/// back into the tree before the backends read `FnDef.ret`.
pub fn check_infer(prog: &Program, inferred: &BTreeMap<String, Vec<String>>) -> (Vec<String>, Vec<String>, Vec<(String, Type)>) {
    let (errs, notes, rets, _) = check_infer_facts(prog, inferred);
    (errs, notes, rets)
}

/// Lane 539 (D1): the line of the source row that a pattern arm generated by patlower.rs stands for: the line of the row's body when it is
/// after the `match` line, and for the arm of a literal sub-pattern, whose body is a `match` that patlower.rs made on one of its own
/// variables (`p#N`, a name no source has), the first of its rows' lines. `line` itself otherwise: an arm that the user wrote on the
/// `match` line keeps that line, whatever its body is.
fn row_line(e: &Expr, line: usize) -> usize {
    if e.line > line {
        // A row with binders is wrapped in a block that carries the row's line; a row without keeps its parser body, whose line is the
        // row's unless the body starts on the line after `=>` (patlower.rs keeps no other line: the limit of this recovery).
        return e.line;
    }
    match &e.kind {
        ExprKind::Match { scrut, arms } if matches!(&scrut.kind, ExprKind::Var(n) if n.starts_with("p#")) => {
            // The rows of a literal sub-pattern: the first row's line (a placeholder arm for a missing row names no line).
            arms.iter().filter(|a| !matches!(a.body.kind, ExprKind::Bool(false))).map(|a| row_line(&a.body, line)).min().unwrap_or(line)
        }
        _ => line,
    }
}

/// What the checker finds that the package rules need and that only types show (lane 447, B-868, B-774): the lines of
/// the calls that resolved through a user trait, and the `match`es on a `dyn` of a sealed trait. Lines are the program's;
/// trait names are the internal names of the resolved program.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CtxDropFact {
    pub fn_name: String,
    pub line: usize,
    pub trigger: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PkgFacts {
    /// (line, trait) of each method call `x.m()` and `P::m()` that the checker resolved through the trait.
    pub trait_calls: Vec<(usize, String)>,
    /// (line, sealed trait, whether the `match` ends with a catch-all arm) of each `match` on a `dyn`.
    pub dyn_matches: Vec<(usize, String, bool)>,
    /// Lane 539 (R-VIS-6, DECISIONS 117.539 D1): (line, struct or enum by internal name, form, member) of each literal, arena literal, `decode`
    /// target, variant built, field read, field written, destructuring and variant named in a pattern. `form` is the words the E0706
    /// line uses; `member` is the field or variant in backticks, or `through field `f`` for a type a `decode` builds, or empty.
    pub type_uses: Vec<(usize, String, &'static str, String)>,
    /// W1613 (`ctx_dropped`, R-CTX-DROP-1) findings evaluated by `pkg::typed_checks` (and default warning stream).
    pub ctx_drops: Vec<CtxDropFact>,
    /// Lane 576 (ruling 118.38, DECISIONS 117.576 D1): the temporaries of the pass, for `templower`.
    pub temps: TempFacts,
}

/// Lane 576 (ruling 118.38, DECISIONS 117.576 D1): what `templower` needs from the checker to write the normal form, as sets of
/// expression keys (`tailcall::key`, the node address, so they hold only until a node moves). No rule of the checker reads them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TempFacts {
    /// Bases of a field or index read that are owned value expressions: not a place, not a borrow, no roots (R-TMP-1).
    pub temp_bases: HashSet<usize>,
    /// Field reads whose value aliases their base: a `unique` field (`V.from_field`), a read that does not move a `Result` or
    /// `Option` field with a unique payload (a view of it), and a `Cell` field (rooted at its holder).
    pub aliasing_reads: HashSet<usize>,
    /// Places read by copy (no unique part) whose root is a `var` binding or a `var` parameter.
    pub copy_reads: HashSet<usize>,
    /// The function (by name) and the line of each key of `temp_bases`.
    pub at: HashMap<usize, (String, usize)>,
    /// Lane 587 fix round 1 (ruling 118.57): for a key of `temp_bases` whose own evaluation moves names in scope, those names, sorted.
    /// `templower`'s consumer binds an earlier operand that reads one of them before the hidden `let`.
    pub base_moves: HashMap<usize, Vec<String>>,
    /// Lane 592 D3 (ruling 118.59): for the key of an operand that is not a place and not a scalar literal, the names in scope that its
    /// own evaluation moved (the same `pre` comparison as `base_moves`), sorted. No rule reads it; `templower`'s consumer counts it for
    /// an operand it binds, so an earlier operand that reads one of the names is bound first (`g4(m.k, take_k(m), mkn(i).buf)`).
    pub op_moves: HashMap<usize, Vec<String>>,
}

/// Lane 576 (D1): the node address of `e` and of every expression nested in it, in one fixed order. A copy of `e` has the same
/// shape, so the lists of a copy and its original pair up by position.
fn pre_keys(e: &Expr, out: &mut Vec<usize>) {
    out.push(crate::tailcall::key(e));
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
            args.iter().for_each(|a| pre_keys(a, out));
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            pre_keys(lhs, out);
            pre_keys(rhs, out);
        }
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Not(x) => pre_keys(x, out),
        ExprKind::If { cond, then, els } => {
            pre_keys(cond, out);
            pre_keys_block(then, out);
            if let Some(b) = els {
                pre_keys_block(b, out);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => pre_keys_block(b, out),
        ExprKind::With { value, body, .. } => {
            pre_keys(value, out);
            pre_keys_block(body, out);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().for_each(|(_, x)| pre_keys(x, out)),
        ExprKind::Field { base, .. } => pre_keys(base, out),
        ExprKind::Arena { budget, block, .. } => {
            if let Some(b) = budget {
                pre_keys(b, out);
            }
            pre_keys_block(block, out);
        }
        ExprKind::Decode { arg, .. } => pre_keys(arg, out),
        ExprKind::Method { recv, args, .. } => {
            pre_keys(recv, out);
            args.iter().for_each(|a| pre_keys(a, out));
        }
        ExprKind::Match { scrut, arms } => {
            pre_keys(scrut, out);
            arms.iter().for_each(|a| pre_keys(&a.body, out));
        }
        ExprKind::Select { arms, .. } => {
            for a in arms {
                match &a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. }
                    | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                    | crate::parser::SelectArmKind::After(chan) => pre_keys(chan, out),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        pre_keys(chan, out);
                        pre_keys(val, out);
                    }
                    crate::parser::SelectArmKind::Default => {}
                }
                pre_keys(&a.body, out);
            }
        }
        ExprKind::Is { scrut, .. } => pre_keys(scrut, out),
        ExprKind::VecLit(xs) => xs.iter().for_each(|x| pre_keys(x, out)),
        ExprKind::Index { base, index } => {
            pre_keys(base, out);
            pre_keys(index, out);
        }
    }
}

fn pre_keys_block(b: &Block, out: &mut Vec<usize>) {
    for s in &b.stmts {
        match s {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::SetVar { value, .. } => pre_keys(value, out),
            Stmt::IndexAssign { index, value, .. } => {
                pre_keys(index, out);
                pre_keys(value, out);
            }
            Stmt::Expr(x) | Stmt::Discard(x) | Stmt::Return(x, _) => pre_keys(x, out),
            Stmt::While { cond, body, .. } => {
                pre_keys(cond, out);
                pre_keys_block(body, out);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        pre_keys(t, out);
    }
}

/// `check_infer`, and the package facts of the pass whose errors it returns.
pub fn check_infer_facts(prog: &Program, inferred: &BTreeMap<String, Vec<String>>) -> (Vec<String>, Vec<String>, Vec<(String, Type)>, PkgFacts) {
    // Pass 1 treats a `let` borrow as live to the end of its scope. Only E0118 depends on that, and a borrow that is
    // dead at the site can only remove the error, so a program with no E0118 is final after one pass. Otherwise pass 2
    // re-checks with the last use of each binding recorded by pass 1: a borrow blocks only until its last use.
    let (errs, notes, last_use, rets, facts) = check_pass(prog, inferred, None);
    // CAIMAN_LEXICAL_E0118=1 keeps the lexical rule (the "before" side of the lane 027 differential).
    if errs.iter().any(|e| e.starts_with("error[E0118]: ")) && std::env::var_os("CAIMAN_LEXICAL_E0118").is_none() {
        let (errs2, notes2, _, rets2, facts2) = check_pass(prog, inferred, Some(last_use));
        return (errs2, notes2, rets2, facts2);
    }
    (errs, notes, rets, facts)
}

/// Lane 132 (B-462): (function, tick) of every `bump_tick` of a pass, with the `if` and `match` arms around it (lane 165).
#[cfg(test)]
pub type TickTrace = Vec<(String, usize, Vec<(u32, u32)>)>;

#[cfg(test)]
thread_local! {
    /// Lane 132 (B-462): the trace of every `bump_tick` of the pass that ran last.
    static TICK_TRACE: std::cell::RefCell<TickTrace> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Lane 132 (B-462): the tick sequence of pass 1 and of pass 2, for one program. Pass 2 reads
/// `last_use` by tick and arm path, so the two sequences must be equal.
#[cfg(test)]
pub fn tick_traces(prog: &Program, inferred: &BTreeMap<String, Vec<String>>) -> (TickTrace, TickTrace) {
    TICK_TRACE.with(|t| t.borrow_mut().clear());
    let (_, _, last_use, _, _) = check_pass(prog, inferred, None);
    let first = TICK_TRACE.with(|t| t.borrow().clone());
    TICK_TRACE.with(|t| t.borrow_mut().clear());
    let _ = check_pass(prog, inferred, Some(last_use));
    (first, TICK_TRACE.with(|t| t.borrow().clone()))
}

thread_local! {
    /// Pointer keys (`Rc::as_ptr(&site) as usize`) of `ExprKind::Binary` nodes checked as `Str + Str` (`rt_str_cat`, B-1005).
    static STR_CAT_SITES: std::cell::RefCell<HashSet<usize>> = std::cell::RefCell::new(HashSet::new());
}

/// Whether `site` (from `ExprKind::Binary`) was checked as a `Str + Str` concatenation (`rt_str_cat`) during the last type check (`B-1005`).
pub fn is_str_cat_site(site: &crate::parser::IntSite) -> bool {
    let key = Rc::as_ptr(site) as usize;
    STR_CAT_SITES.with(|s| s.borrow().contains(&key))
}

fn check_pass(prog: &Program, inferred: &BTreeMap<String, Vec<String>>, live_in: Option<Uses>) -> (Vec<String>, Vec<String>, Uses, Vec<(String, Type)>, PkgFacts) {
    STR_CAT_SITES.with(|s| s.borrow_mut().clear());
    let (mut ck, rets) = check_pass_ck(prog, inferred, live_in);
    // Lane 576 (D1): the aliasing and copy reads become sets only when the program holds a temporary.
    if !ck.temp_facts.temp_bases.is_empty() {
        ck.temp_facts.aliasing_reads = std::mem::take(&mut ck.temp_aliasing).into_iter().collect();
        ck.temp_facts.copy_reads = std::mem::take(&mut ck.temp_copies).into_iter().collect();
    }
    ck.pkg_facts.temps = std::mem::take(&mut ck.temp_facts);
    let w1613_defaults: Vec<String> = ck
        .pkg_facts
        .ctx_drops
        .iter()
        .map(|d| crate::pkg::format_w1613(false, &d.fn_name, &d.trigger, d.line, None))
        .collect();
    crate::pkg::set_w1613_warnings(w1613_defaults);
    let mut errs = ck.errs;
    errs.sort_by_key(|e| line_of(e));
    let mut notes = ck.notes;
    notes.sort_by_key(|e| line_of(e));
    (errs, notes, ck.last_use, rets, ck.pkg_facts)
}

/// The declaration pass of the checker: the traits, structs, enums, statics, registries and impls are known before
/// any signature is converted (the prefix of `check_pass_ck`, split out for `normalise_modes`, D3).
fn build_decl_ck(prog: &Program, inferred: &BTreeMap<String, Vec<String>>, live_in: Option<Uses>) -> Ck {
    let mut ck = Ck::new();
    ck.live_in = live_in;
    ck.foreign_types = ForeignTypes::of(prog);
    ck.error_impl_names = prog.impls.iter().map(|i| norm_name(&i.type_name)).collect();
    ck.read_registries = prog.registries.iter().filter(|r| r.read_default).map(|r| r.name.clone()).collect();
    // The traits are known before any type is converted, so a `dyn` in a field or a signature finds its trait.
    for t in &prog.traits {
        ck.trait_fns.insert(t.name.clone(), t.methods.clone());
        // Lane 035d (B-652): a trait that declares a method twice.
        let mut seen_m: HashSet<&str> = HashSet::new();
        for m in &t.methods {
            if !seen_m.insert(m.name.as_str()) {
                ck.err(m.line, Some("E1402"), format!("trait `{}` declares `{}` twice (R-TYP-2)", t.name, m.name));
            }
        }
        if t.sealed {
            ck.sealed.insert(t.name.clone());
        }
    }
    ck.cell_setters = cell_setters(prog);
    ck.cell_set_params = cell_set_params(prog);
    for f in &prog.fns {
        let eff = if f.is_pub || f.effects.is_some() { f.effects.clone().unwrap_or_default() } else { inferred.get(&f.name).cloned().unwrap_or_default() };
        if eff.iter().any(|e| e == "Suspend") {
            ck.suspending.insert(f.name.clone());
        }
    }
    for f in &prog.fns {
        if crate::checker::is_builtin_name(&f.name) {
            ck.notes.push(format!("note: {} shadows a built-in", f.name));
        }
    }
    // Declarations first: flags before any field or signature is converted (first declaration wins on repeats).
    for s in &prog.structs {
        ck.adts.entry(s.name.clone()).or_insert(AdtDef {
            resource: s.resource,
            unique: s.unique,
            is_enum: false,
            line: s.line,
            fields: Vec::new(),
            closes: None,
            holder: HashSet::new(),
        });
    }
    for e in &prog.enums {
        ck.adts.entry(e.name.clone()).or_insert(AdtDef {
            resource: false,
            unique: e.unique,
            is_enum: true,
            line: e.line,
            fields: Vec::new(),
            closes: None,
            holder: HashSet::new(),
        });
        // R-CAN-1: no error enum has a `Cancelled` case; cancellation is a signal, not an error.
        if e.variants.iter().any(|(v, _)| v == "Cancelled") {
            ck.err(
                e.line,
                Some("E0801"),
                format!("enum `{}` has a `Cancelled` case; cancellation is a signal, not an error value (R-CAN-1)", e.name),
            );
        }
    }
    // The runtime error types of `send` (Full, R-CHN-4), `decode` (DecodeError, R-DER-7),
    // host I/O (IoError, R-IO-4), text conversion (ConvertError, R-CNV-1), and user `impl Error`
    // must all be in `error_impls` before statics, struct fields, or enum payloads convert `Result[E, T]`.
    ck.error_impls.insert("Full".to_string());
    ck.error_impls.insert("DecodeError".to_string());
    ck.error_impls.insert("IoError".to_string());
    ck.error_impls.insert("ConvertError".to_string());
    for imp in &prog.impls {
        let name = norm_name(&imp.type_name);
        for (key, kind) in ERROR_FIELDS {
            let found = imp.fields.iter().find(|(k, _)| k == key);
            let ok = match (found.map(|(_, v)| v), *kind) {
                (Some(Lit::Str(_)), "string") | (Some(Lit::Bool(_)), "bool") => true,
                _ => false,
            };
            if !ok {
                ck.err(
                    imp.line,
                    Some("E0501"),
                    format!("`impl Error for {}` needs a `{}: {}` field (R-RES-1)", imp.type_name, key, kind),
                );
            }
        }
        for (key, _) in &imp.fields {
            if !ERROR_FIELDS.iter().any(|(k, _)| k == key) {
                ck.err(
                    imp.line,
                    Some("E0501"),
                    format!("`impl Error for {}` has unknown field `{}` (R-RES-1)", imp.type_name, key),
                );
            }
        }
        // The impl exists even when incomplete, so one bad impl gives one error, not a cascade.
        ck.error_impls.insert(name);
    }
    // Statics (R-SND-7): immutable, literal-valued, Send.
    for st in &prog.statics {
        if st.mutable {
            ck.err(
                st.line,
                Some("E0407"),
                format!("`static mut {}` is mutable global state; a global is immutable (R-SND-7)", st.name),
            );
        }
        let t = ck.conv(&st.ty, true, st.line);
        let lit = match st.value {
            Lit::Int(_) => ck.fresh_int(),
            Lit::Float(_) => Ty::Float,
            Lit::Str(_) => Ty::Str,
            Lit::Bool(_) => Ty::Bool,
        };
        // A whole-number literal takes a Float type from its context elsewhere, but a static holds the literal as written:
        // an Int literal of a Float static would be an Int at run time, so it is the mismatch (E1401).
        if matches!(st.value, Lit::Int(_)) && ck.resolve(&t) == Ty::Float {
            ck.err_help(st.line, "E1401", format!("type mismatch: expected Float, found a whole number for `{}`", st.name), "write the value with a decimal point, such as `5.0`");
        } else {
            ck.unify_or_err(&lit, &t, st.line);
        }
        ck.statics.insert(st.name.clone(), t);
    }
    ck.idempotent = prog.fns.iter().filter(|f| f.idempotent).map(|f| f.name.clone()).collect();
    // Built-in error enums whose variants are matchable like any enum's (R-MAT-1, R-MAT-2, R-IO-4, R-CNV-1).
    ck.adts.insert(
        "ConvertError".to_string(),
        AdtDef {
            resource: false,
            unique: false,
            is_enum: true,
            line: 0,
            fields: Vec::new(),
            closes: None,
            holder: HashSet::new(),
        },
    );
    // IoError is matchable like ConvertError (R-IO-4): a program reads the cause of a failed host call.
    ck.adts.insert(
        "IoError".to_string(),
        AdtDef { resource: false, unique: false, is_enum: true, line: 0, fields: Vec::new(), closes: None, holder: HashSet::new() },
    );
    ck.variants.insert("IoError".to_string(), IO_CAUSES.iter().map(|v| (v.to_string(), Vec::new())).collect());
    ck.variants.insert(
        "ConvertError".to_string(),
        vec![("Range".to_string(), Vec::new()), ("Format".to_string(), Vec::new()), ("Short".to_string(), Vec::new())],
    );
    // Lane 342 (D3): `Classified` is the wrapper type; a program's own type of that name would hide the payload rules.
    for (name, line) in prog.enums.iter().map(|e| (&e.name, e.line)).chain(prog.structs.iter().map(|s| (&s.name, s.line))) {
        if name == "Classified" {
            ck.err_help(line, "E1401", "`Classified` is the built-in wrapper type of `classify`; a program may not declare a type of that name (R-SND-6)".to_string(), "rename the type");
        }
    }
    // Lane 520 (D5, B-1844, R-DER-7): `is_raw` and the C backend read the name `Raw` as untyped input, so a program's own type of that
    // name (a struct, a `unique type`, a `resource type` or an enum; never a variant) would be read as input where it is used.
    for (name, line) in prog.enums.iter().map(|e| (&e.name, e.line)).chain(prog.structs.iter().map(|s| (&s.name, s.line))) {
        if name == "Raw" {
            ck.err_help(line, "E0116", "`Raw` is the built-in type of untyped input; a program may not declare it (R-DER-7)".to_string(), "rename the type");
        }
    }
    // Lane 566 (B-1981, R-IO-3): the enum form is refused as the struct, `unique type` and `resource type` forms are (never a variant).
    for (name, line) in prog.enums.iter().map(|e| (&e.name, e.line)).chain(prog.structs.iter().map(|s| (&s.name, s.line))) {
        if HOST_RESOURCES.contains(&name.as_str()) {
            ck.err(line, Some("E0116"), format!("`{}` is a built-in host resource type; a program may not declare it (R-IO-5)", name));
        }
    }
    for (name, line) in prog.enums.iter().map(|e| (&e.name, e.line)).chain(prog.structs.iter().map(|s| (&s.name, s.line))) {
        if name == "IoError" || name == "ConvertError" {
            ck.err(line, Some("E0116"), format!("`{}` is a built-in error type; a program may not declare it (R-IO-4, R-CNV-1)", name));
        }
    }
    for name in HOST_RESOURCES {
        ck.adts.entry(name.to_string()).or_insert(AdtDef {
            resource: true,
            unique: true,
            is_enum: false,
            line: 0,
            fields: Vec::new(),
            closes: Some(Ty::Named("IoError".to_string(), Vec::new())),
            holder: HashSet::new(),
        });
    }
    // R-CAN-2: a function cannot opt out of cancellation checks.
    for f in prog.fns.iter().filter(|f| f.nocancel) {
        ck.err(
            f.line,
            Some("E0802"),
            format!("`{}` is `nocancel`, but cancellation checks cannot be suppressed (R-CAN-2)", f.name),
        );
    }
    for s in &prog.structs {
        let mut fields = Vec::new();
        let mut holder = HashSet::new();
        for (fname, fty) in &s.fields {
            let t = ck.conv(fty, false, s.line);
            ck.check_counted_field(&s.name, fname, &t, s.line);
            ck.check_handle_field(&format!("field `{}` of `{}`", fname, s.name), &t, s.line);
            ck.check_raw_field(&format!("field `{}` of `{}`", fname, s.name), &t, s.line);
            // Lane 035e (F1, R6-B1): the arena handle is a parameter, not data; a field of it outlives the block (a `dyn` could carry it out).
            if matches!(&t, Ty::Named(n, _) if n == "arena") {
                ck.err(s.line, Some("E0202"), format!("field `{}` of `{}` has type `arena`; an arena handle is not stored in a struct (R-REG-2)", fname, s.name));
            }
            if fty.region.is_some() {
                holder.insert(fname.clone());
            }
            fields.push((fname.clone(), t));
        }
        let d = ck.adts.get_mut(&s.name).unwrap();
        if !d.is_enum && d.line == s.line {
            d.fields = fields;
            d.holder = holder;
        }
    }
    for e in &prog.enums {
        let mut all = Vec::new();
        let mut vs = Vec::new();
        let mut seen_v: HashSet<&str> = HashSet::new();
        for (vname, payload) in &e.variants {
            let mut tys = Vec::new();
            for pty in payload {
                let t = ck.conv(pty, false, e.line);
                ck.check_counted_field(&e.name, vname, &t, e.line);
                ck.check_handle_field(&format!("payload of `{}` in `{}`", vname, e.name), &t, e.line);
                ck.check_raw_field(&format!("payload of `{}` in `{}`", vname, e.name), &t, e.line);
                all.push((vname.clone(), t.clone()));
                tys.push(t);
            }
            if seen_v.insert(vname.as_str()) {
                vs.push((vname.clone(), tys));
            }
        }
        let d = ck.adts.get_mut(&e.name).unwrap();
        if d.is_enum && d.line == e.line {
            d.fields = all;
            ck.variants.entry(e.name.clone()).or_insert(vs);
        }
    }
    for c in &prog.converts {
        if c.has_method {
            let key = (norm_name(&c.from), norm_name(&c.to));
            ck.converts.insert(key, format!("convert[{},{}]", c.from, c.to));
        } else {
            ck.err(
                c.line,
                Some("E0503"),
                format!(
                    "`impl Convert[{}, {}] for {}` has no `convert` method, and the method has no default (R-RES-3)",
                    c.from, c.to, c.from
                ),
            );
        }
    }
    ck.check_cycles();
    if !ck.adts.contains_key("Ordering") {
        ck.adts.insert(
            "Ordering".to_string(),
            AdtDef {
                resource: false,
                unique: false,
                is_enum: true,
                line: 0,
                fields: Vec::new(),
                closes: None,
                holder: HashSet::new(),
            },
        );
        ck.variants.insert(
            "Ordering".to_string(),
            vec![
                ("Less".to_string(), Vec::new()),
                ("Equal".to_string(), Vec::new()),
                ("Greater".to_string(), Vec::new()),
            ],
        );
    }
    ck.trait_impls.insert(("Eq".to_string(), "Ordering".to_string()));
    ck.trait_impls.insert(("Ord".to_string(), "Ordering".to_string()));
    ck.check_traits(prog);
    // Close error types of resource types (R-OWN-7, R-RES-1) and the required on_unwind (R-OWN-9).
    // Checked after the Error impls are known.
    for s in prog.structs.iter().filter(|s| s.resource) {
        let closes = s.closes.clone().unwrap_or_default();
        let ct = ck.conv(&Type { name: closes.clone(), args: Vec::new(), source: None, region: None }, false, s.line);
        if !ck.is_error(&ct) {
            ck.err(
                s.line,
                Some("E0501"),
                format!("close error type `{}` of resource type `{}` does not implement `Error` (R-RES-1)", closes, s.name),
            );
        }
        ck.adts.get_mut(&s.name).unwrap().closes = Some(ct);
        // A foreign handle has its `on_unwind` written by the parser; one that is missing is a schema error (E0707), not E0805.
        if s.unwind.is_none() && !s.is_handle() {
            ck.err(s.line, Some("E0805"), format!("resource type `{}` has no `on_unwind(self)` clause (R-OWN-9)", s.name));
        }
    }
    ck.check_type_attrs(prog);
    ck
}

/// One checker pass; returns the checker, whose declarations a test can query (lane 122 guard test), and the inferred returns.
fn check_pass_ck(prog: &Program, inferred: &BTreeMap<String, Vec<String>>, live_in: Option<Uses>) -> (Ck, Vec<(String, Type)>) {
    let mut ck = build_decl_ck(prog, inferred, live_in);
    for f in prog.fns.iter().filter(|f| !is_std_iter_stub(f)) {
        let eff = if f.is_pub || f.effects.is_some() {
            f.effects.clone().unwrap_or_default()
        } else {
            inferred.get(&f.name).cloned().unwrap_or_default()
        };
        ck.fn_effects.insert(f.name.clone(), eff);
    }
    (ck.non_escaping_params, ck.spawned_fn_params) = compute_fn_param_flow(prog);
    // B-1956: declaring a struct, unique/resource type, or enum twice in one scope is E1402 citing the first line.
    let mut type_decls: Vec<(&str, usize)> = prog.structs.iter().map(|s| (s.name.as_str(), s.line))
        .chain(prog.enums.iter().map(|e| (e.name.as_str(), e.line)))
        .collect();
    type_decls.sort_by_key(|&(_, line)| line);
    let mut seen_types: HashMap<&str, usize> = HashMap::new();
    for (name, line) in type_decls {
        if let Some(&first_line) = seen_types.get(name) {
            ck.err(
                line,
                Some("E1402"),
                format!("type `{}` is declared twice (first declared at line {}) (R-TYP-2)", name, first_line),
            );
        } else {
            seen_types.insert(name, line);
        }
    }
    // Lane 035d (B-652): a function, or a method of an impl, defined twice would be two C definitions of one name.
    let mut defined: HashSet<&str> = HashSet::new();
    for f in &prog.fns {
        if !defined.insert(f.name.as_str()) {
            ck.err(f.line, Some("E1402"), format!("`{}` is defined twice (R-TYP-2)", f.name));
        }
    }
    // Lane 550 (B-1852): a type that declares one field twice would be a record with two members of one name (C cannot compile it,
    // a literal prints a Unit in an Int field); a name repeated more than twice is reported once. The type stays registered as written.
    for sd in &prog.structs {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut reported: HashSet<&str> = HashSet::new();
        for (fname, _) in &sd.fields {
            if !seen.insert(fname.as_str()) && reported.insert(fname.as_str()) {
                ck.err(sd.line, Some("E1402"), format!("type `{}` declares field `{}` twice (R-TYP-2)", sd.name, fname));
            }
        }
    }
    // B-1957: an enum declaring a variant twice is E1402, reported once per duplicated variant name.
    for ed in &prog.enums {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut reported: HashSet<&str> = HashSet::new();
        for (vname, _) in &ed.variants {
            if !seen.insert(vname.as_str()) && reported.insert(vname.as_str()) {
                ck.err(
                    ed.line,
                    Some("E1402"),
                    format!("enum `{}` declares variant `{}` twice (first variant at line {}) (R-TYP-2)", ed.name, vname, ed.line),
                );
            }
        }
    }
    let mut seen_export_symbols: HashMap<String, String> = HashMap::new();
    for f in &prog.fns {
        // Lane 035e (R8-B2): two parameters of one name would give an `@a` result the first and the body the second.
        let mut seen: HashSet<&str> = HashSet::new();
        for p in &f.params {
            if !seen.insert(p.name.as_str()) {
                ck.err(f.line, Some("E1402"), format!("`{}` has two parameters named `{}` (R-TYP-2)", f.name, p.name));
            }
        }
        // Lane 035 S1: a type parameter is in scope in the signature, and each bound must be a user trait (E0601).
        let eff_vars = fn_declared_eff_vars(f);
        ck.eff_vars_in_scope = eff_vars.clone();
        ck.tparams_in_scope = f.tparams.iter().filter(|t| !eff_vars.contains(&t.name)).map(|t| t.name.clone()).collect();
        let stub = is_std_iter_stub(f);
        ck.in_iter_stub = stub;
        for tp in &f.tparams {
            if eff_vars.contains(&tp.name) {
                continue;
            }
            for b in &tp.bounds {
                if b != "Send" && !ck.trait_decls.contains_key(b) {
                    ck.err(f.line, Some("E0601"), format!("`{}` is bounded by `{}`, which is not a user trait (R-TRT-5)", tp.name, b));
                }
            }
        }
        // `var T` (R-VAR-3): T is any type a `var` binding may hold (R-VAR-1).
        let is_abi_boundary = f.export_attr().is_some() || f.foreign_attr().is_some();
        let var_params: Vec<bool> = f.params.iter().map(|p| p.ty.name == "var").collect();
        let params: Vec<(String, Ty)> = f
            .params
            .iter()
            .map(|p| {
                if p.ty.name == "var" {
                    let inner = p.ty.args.first().cloned().unwrap_or(Type { name: String::new(), args: vec![], source: None, region: None });
                    let t = if inner.name == "Slice" && !inner.args.is_empty() {
                        ck.conv_typed_slice(&inner, f.line, !is_abi_boundary && !names_arena(&p.ty))
                    } else {
                        ck.conv(&inner, true, f.line)
                    };
                    if !ck.plain(&t) && !ck.is_bytes_owned(&t) && !ck.owned_record(&t) {
                        let shown = ck.show(&t);
                        ck.err(f.line, Some("E0111"), format!("`var` parameter `{}` has type `{}`, which a `var` cannot hold (R-VAR-1)", p.name, shown));
                    } else if !ck.is_bytes_owned(&t) && !ck.owned_record(&t) && ck.holds_arena_memory(&t) {
                        // DECISIONS 106.3 (correction): a plain type that can hold arena memory (an enum or struct with a
                        // Bytes, arena handle, borrow, dyn or type variable inside) keeps the pre-CD2 rejection; a binder of
                        // a match on it is not tracked as the caller's slot, so its arena value could escape (probe i_b05).
                        let shown = ck.show(&t);
                        ck.err(f.line, Some("E0113"), format!("`var` parameter `{}` has type `{}`, which can hold arena memory: only a Bytes buffer or a type with no arena memory may be a `var` parameter (R-VAR-3)", p.name, shown));
                    }
                    (p.name.clone(), t)
                } else if p.ty.name == "borrow" && p.ty.args.len() == 1 && p.ty.args[0].name == "Slice" && !p.ty.args[0].args.is_empty() {
                    let inner = ck.conv_typed_slice(&p.ty.args[0], f.line, !is_abi_boundary && !names_arena(&p.ty));
                    (p.name.clone(), Ty::Borrow(Box::new(inner)))
                } else if let Some(slice_ast) = if p.ty.name == "Slice" && !p.ty.args.is_empty() {
                    Some(&p.ty)
                } else if matches!(p.ty.name.as_str(), "unique" | "own") && p.ty.args.len() == 1 && p.ty.args[0].name == "Slice" && !p.ty.args[0].args.is_empty() {
                    Some(&p.ty.args[0])
                } else {
                    None
                } {
                    if !is_abi_boundary && !names_arena(&p.ty) {
                        ck.err_help(
                            f.line,
                            "E0105",
                            format!("`{}` is a borrowed slice view and must be passed as `borrow Slice[Float|Int]` or `var Slice[Float|Int]`", written(&p.ty)),
                            "write `borrow Slice[Float|Int]` or `var Slice[Float|Int]` on the parameter",
                        );
                    }
                    (p.name.clone(), ck.conv_typed_slice(slice_ast, f.line, false))
                } else {
                    (p.name.clone(), ck.conv(&p.ty, true, f.line))
                }
            })
            .collect();
        let ret = match &f.ret {
            Some(t) => {
                let is_typed_slice_ret = (t.name == "Slice" && !t.args.is_empty())
                    || (matches!(t.name.as_str(), "borrow" | "unique" | "own")
                        && t.args.len() == 1
                        && t.args[0].name == "Slice"
                        && !t.args[0].args.is_empty());
                if is_typed_slice_ret {
                    if !is_abi_boundary && !names_arena(t) {
                        ck.err_help(
                            f.line,
                            "E0105",
                            format!("`{}` cannot be returned from a function", written(t)),
                            "pass a `var Slice[Float|Int]` output parameter instead, or return an owned `Vec`",
                        );
                    }
                    ck.fresh()
                } else {
                    ck.conv(t, true, f.line)
                }
            }
            // `fn f(x) = expr;`: the type of the expression, found when the body is checked.
            None if f.infer_ret => ck.fresh(),
            None => Ty::Unit,
        };
        let ret_src = decl_ret_src(&f.ret);
        if matches!(ret, Ty::Borrow(_)) {
            match &ret_src {
                None => ck.err_help(
                    f.line,
                    "E0104",
                    format!(
                        "`{}` returns a borrow but does not name the parameter it borrows from (write `borrow[p] T`) (R-OWN-4)",
                        f.name
                    ),
                    "name a borrow parameter in the signature, as `borrow[p] T`, or return an owned value",
                ),
                Some(s) if !params.iter().any(|(n, t)| n == s && matches!(t, Ty::Borrow(_))) => ck.err_help(
                    f.line,
                    "E0104",
                    format!("`{}` names `{}` as its borrow source, which is not a borrow parameter (R-OWN-4)", f.name, s),
                    &format!("make `{}` a `borrow` parameter, or return an owned value", s),
                ),
                _ => {}
            }
        }
        // R-REG-3 (lane 111): no signature names an arena.
        if !stub {
            ck.check_sig_names_no_arena(f);
            if ck.is_iter_ty(&ret) {
                ck.err_e1417(f.line);
            }
        }
        ck.in_iter_stub = false;
        // Lane 221 (R-META-1, R-CTX-5): the attributes match their schema; a `@foreign` signature is stable across the C ABI.
        ck.check_foreign(f);
        // Lane 184 (`B-2389`): `@export(symbol: "...")` schema, empty effects, and F1 export-stable types.
        ck.check_export(f, inferred, &mut seen_export_symbols);
        ck.tparams_in_scope.clear();
        ck.eff_vars_in_scope.clear();
        let read_unique_dyn: Vec<bool> = f.params.iter().map(|p| is_read_unique_dyn_ast(&p.ty)).collect();
        let idempotent_fn_params: Vec<bool> = f.params.iter().map(|p| crate::parser::fn_type_is_idempotent(&p.ty)).collect();
        let sig_tparams: Vec<(String, Vec<String>)> = f
            .tparams
            .iter()
            .filter(|t| !eff_vars.contains(&t.name))
            .map(|t| (t.name.clone(), t.bounds.clone()))
            .collect();
        ck.sigs.insert(
            f.name.clone(),
            Sig {
                params,
                reads: f.params.iter().map(|p| p.read).collect(),
                read_unique_dyn,
                var_params,
                ret,
                ret_src,
                tparams: sig_tparams,
                idempotent_fn_params,
                needs_converts: Vec::new(),
            },
        );
    }
    // Functions whose return type is inferred are checked first, so a caller sees the type and not an open variable.
    for f in prog.fns.iter().filter(|f| f.infer_ret && !is_std_iter_stub(f)) {
        ck.check_fn(f);
    }
    for f in prog.fns.iter().filter(|f| !f.infer_ret && !is_std_iter_stub(f)) {
        ck.check_fn(f);
    }
    ck.recheck_late_wrapper_sites();
    ck.recheck_late_vec_sites();
    ck.recheck_late_join_sites();
    ck.recheck_late_nested_sites();
    ck.recheck_late_open_move_uses();
    ck.recheck_late_open_loop_moves();
    let mut rets: Vec<(String, Type)> = Vec::new();
    for f in prog.fns.iter().filter(|f| f.infer_ret) {
        let t = ck.sigs[&f.name].ret.clone();
        match ck.surface_type(&t) {
            Some(st) => rets.push((f.name.clone(), st)),
            None => {
                let shown = ck.show(&t);
                ck.err(f.line, Some("E1415"), format!("cannot tell the return type of `{}` (it looks like `{}`): write it as `fn {}(...): Type = ...;`", f.name, shown, f.name));
            }
        }
    }
    // lane 035 review (batch A): an impl method that infers its return type is compared with the trait's once the type is
    // known (E0608). `check_traits` cannot do it earlier, as the body is not checked yet.
    for ti in &prog.trait_impls {
        let Some(decl) = prog.traits.iter().find(|t| t.name == ti.trait_name) else { continue };
        for name in &ti.methods {
            let Some(sig) = decl.methods.iter().find(|m| &m.name == name) else { continue };
            let full = format!("{}::{}[{}]", ti.trait_name, name, ti.type_name);
            let Some(f) = prog.fns.iter().find(|f| f.name == full && f.infer_ret) else { continue };
            // A return type that could not be named is E1415 above, and is not compared again.
            let Some((_, surf)) = rets.iter().find(|(n, _)| n == &full) else { continue };
            let same = match &sig.ret {
                None => surf.name == "Unit" && surf.args.is_empty(),
                Some(t) => {
                    let want = subst_self(t, &ti.type_name);
                    norm_name(&want.name) == norm_name(&surf.name) && want.args.len() == surf.args.len() && want.args.iter().zip(&surf.args).all(|(a, b)| same_type(a, b))
                }
            };
            if !same {
                ck.err(f.line, Some("E0608"), format!("`{}` in `impl {} for {}` returns a type that differs from the trait's (R-TRT-8)", name, ti.trait_name, ti.type_name));
            }
        }
    }
    // Effective effects, as the effect checker sees them.
    let effects: HashMap<&str, Vec<String>> = prog
        .fns
        .iter()
        .map(|f| {
            let eff = if f.is_pub || f.effects.is_some() {
                f.effects.clone().unwrap_or_default()
            } else {
                inferred.get(&f.name).cloned().unwrap_or_default()
            };
            (f.name.as_str(), eff)
        })
        .collect();
    // R-SND-8: an idempotent body declares no Clock or Rand, and calls only idempotent user functions,
    // spawned callees, `?`/`with` Convert::convert impls, and trait/static calls (B-2300).
    let names = CallNames::for_idempotence(prog);
    let has_inferred_bad = prog.fns.iter().any(|f| {
        f.idempotent
            && !f.is_pub
            && f.effects.is_none()
            && effects
                .get(f.name.as_str())
                .is_some_and(|es| es.iter().any(|e| e == "Clock" || e == "Rand"))
    });
    let inferred_via = if has_inferred_bad {
        crate::checker::inferred_effect_sites(prog)
    } else {
        BTreeMap::new()
    };
    for f in prog.fns.iter().filter(|f| f.idempotent) {
        let eff = effects.get(f.name.as_str()).cloned().unwrap_or_default();
        for bad in ["Clock", "Rand"] {
            if eff.iter().any(|e| e == bad) {
                let (line, msg) = crate::checker::idempotent_effect_error(f, bad, &inferred_via);
                ck.err(line, Some("E0408"), msg);
            }
        }
        let fn_param_names: HashSet<&str> = f
            .params
            .iter()
            .filter(|p| peel_fn_type_ast(&p.ty).is_some())
            .map(|p| p.name.as_str())
            .collect();
        if !fn_param_names.is_empty() {
            let mut param_calls = Vec::new();
            collect_fn_param_calls(&f.body, &fn_param_names, &mut param_calls);
            for (pname, cline) in param_calls {
                ck.err(
                    cline,
                    Some("E0408"),
                    format!(
                        "idempotent fn `{}` calls function-typed parameter `{}`, which cannot be verified idempotent (R-SND-8)",
                        f.name, pname
                    ),
                );
            }
        }
        let mut calls = Vec::new();
        calls_in_block(&f.body, &names, &mut calls);
        let mut reported_trait: HashSet<(usize, String, String)> = HashSet::new();
        for (callee, line) in calls {
            // A builtin carries its marker (DECISIONS.md 19.19): net_call is not Idempotent, so E0408 (19.24).
            if let Some(marker) = builtin_marker(&callee).filter(|_| !names.fns.contains(callee.as_str())) {
                if !marker {
                    ck.err(
                        line,
                        Some("E0408"),
                        format!("idempotent fn `{}` calls the builtin `{}`, which is not Idempotent (R-SND-8)", f.name, callee),
                    );
                }
            } else if let Some((tr, m)) = impl_method_parts(&callee) {
                let declared = prog.traits.iter().find(|t| t.name == tr).and_then(|t| t.methods.iter().find(|x| x.name == m));
                if declared.map_or(false, |d| !d.idempotent) {
                    if reported_trait.insert((line, tr.to_string(), m.to_string())) {
                        ck.err(
                            line,
                            Some("E0408"),
                            format!("idempotent fn `{}` calls the trait method `{}::{}`, which the trait does not declare idempotent (R-SND-8)", f.name, tr, m),
                        );
                    }
                } else if names.fns.contains(callee.as_str()) && !ck.idempotent.contains(&callee) {
                    ck.err(
                        line,
                        Some("E0408"),
                        format!("idempotent fn `{}` calls `{}`, which is not idempotent (R-SND-8)", f.name, callee),
                    );
                }
            } else if !ck.idempotent.contains(&callee) {
                ck.err(
                    line,
                    Some("E0408"),
                    format!("idempotent fn `{}` calls `{}`, which is not idempotent (R-SND-8)", f.name, callee),
                );
            }
        }
    }
    // An `on_unwind` that suspends needs a deadline (R-OWN-9).
    for s in prog.structs.iter().filter(|s| s.resource) {
        if let Some(u) = &s.unwind {
            let suspends = effects.get(u.fn_name.as_str()).map_or(false, |e| e.iter().any(|x| x == "Suspend"));
            if suspends && u.deadline.is_none() {
                ck.err(u.line, Some("E0805"), format!("`on_unwind` of `{}` suspends and has no deadline (R-OWN-9)", s.name));
            }
        }
    }
    ck.check_recursion(prog, &effects);
    ck.check_ctx_drops(prog, &effects);
    (ck, rets)
}

/// Inspects a program's closures and returns a summary of every captured binding's inferred mode and Send status.
#[cfg_attr(not(test), allow(dead_code))]
pub fn capture_report(prog: &Program) -> Vec<String> {
    let inferred = crate::checker::check(prog).inferred;
    let (ck, _) = check_pass_ck(prog, &inferred, None);
    let mut records = ck.capture_records;
    records.sort_by_key(|r| r.line);
    records
        .into_iter()
        .map(|rec| {
            let caps: Vec<String> = rec.captures.iter().map(|(n, m)| format!("{}:{}", n, m)).collect();
            let esc = if rec.escaping { "escaping" } else { "non-escaping" };
            let send = if rec.is_send { "send" } else { "not-send" };
            format!("capture: <input>:{} {} [{}] {}", rec.line, esc, caps.join(", "), send)
        })
        .collect()
}

fn has_fn_ty(t: &Ty) -> bool {
    match t {
        Ty::Fn { .. } => true,
        Ty::Named(_, args) => args.iter().any(has_fn_ty),
        Ty::Result(e, x) => has_fn_ty(e) || has_fn_ty(x),
        Ty::Option(x)
        | Ty::Vec(x)
        | Ty::Slice(x)
        | Ty::Channel(x)
        | Ty::Cell(x)
        | Ty::Unique(x)
        | Ty::Borrow(x)
        | Ty::Sender(x)
        | Ty::Receiver(x)
        | Ty::Handle(x)
        | Ty::At(x, _) => has_fn_ty(x),
        _ => false,
    }
}

fn peel_fn_type_ast(t: &Type) -> Option<(&[Type], &Type, Vec<String>)> {
    if t.name == "fn" && !t.args.is_empty() {
        let (params, ret) = t.args.split_at(t.args.len() - 1);
        return Some((params, &ret[0], crate::parser::fn_type_effects(t)));
    }
    None
}

fn collect_fn_param_calls(b: &Block, fn_params: &HashSet<&str>, out: &mut Vec<(String, usize)>) {
    fn walk_expr(e: &Expr, fn_params: &HashSet<&str>, out: &mut Vec<(String, usize)>) {
        match &e.kind {
            ExprKind::Call { name, args, .. } => {
                if fn_params.contains(name.as_str()) {
                    out.push((name.clone(), e.line));
                }
                for a in args {
                    walk_expr(a, fn_params, out);
                }
            }
            ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
                for a in args {
                    walk_expr(a, fn_params, out);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                walk_expr(lhs, fn_params, out);
                walk_expr(rhs, fn_params, out);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Index { base: x, .. } => {
                walk_expr(x, fn_params, out);
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, fe) in fields {
                    walk_expr(fe, fn_params, out);
                }
            }
            ExprKind::If { cond, then, els } => {
                walk_expr(cond, fn_params, out);
                collect_fn_param_calls(then, fn_params, out);
                if let Some(el) = els {
                    collect_fn_param_calls(el, fn_params, out);
                }
            }
            ExprKind::Match { scrut, arms } => {
                walk_expr(scrut, fn_params, out);
                for arm in arms {
                    walk_expr(&arm.body, fn_params, out);
                }
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms {
                    match &arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. }
                        | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                        | crate::parser::SelectArmKind::After(chan) => {
                            walk_expr(chan, fn_params, out);
                        }
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            walk_expr(chan, fn_params, out);
                            walk_expr(val, fn_params, out);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                    walk_expr(&arm.body, fn_params, out);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                collect_fn_param_calls(b, fn_params, out);
            }
            ExprKind::With { value, body, .. } => {
                walk_expr(value, fn_params, out);
                collect_fn_param_calls(body, fn_params, out);
            }
            _ => {}
        }
    }
    for s in &b.stmts {
        match s {
            Stmt::Let { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => walk_expr(value, fn_params, out),
            Stmt::IndexAssign { index, value, .. } => {
                walk_expr(index, fn_params, out);
                walk_expr(value, fn_params, out);
            }
            Stmt::While { cond, body, .. } => {
                walk_expr(cond, fn_params, out);
                collect_fn_param_calls(body, fn_params, out);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        walk_expr(t, fn_params, out);
    }
}

fn type_mentions_non_fn_name(t: &Type, name: &str) -> bool {
    if t.name == "fn" {
        return t.args.iter().any(|a| type_mentions_non_fn_name(a, name));
    }
    if t.name == name && t.args.is_empty() {
        return true;
    }
    t.args.iter().any(|a| type_mentions_non_fn_name(a, name))
}

fn collect_fn_type_effects_ast(t: &Type, out: &mut HashSet<String>) {
    for eff in crate::parser::fn_type_effects(t) {
        out.insert(eff);
    }
    for a in &t.args {
        collect_fn_type_effects_ast(a, out);
    }
}

fn fn_declared_eff_vars(f: &FnDef) -> HashSet<String> {
    let mut mentioned = HashSet::new();
    for e in f.effects.as_deref().unwrap_or(&[]) {
        mentioned.insert(e.clone());
    }
    for p in &f.params {
        collect_fn_type_effects_ast(&p.ty, &mut mentioned);
    }
    if let Some(r) = &f.ret {
        collect_fn_type_effects_ast(r, &mut mentioned);
    }
    let mut out = HashSet::new();
    for tp in &f.tparams {
        if !mentioned.contains(&tp.name) {
            continue;
        }
        let used_as_value_ty = f.params.iter().any(|p| type_mentions_non_fn_name(&p.ty, &tp.name))
            || f.ret.as_ref().is_some_and(|r| type_mentions_non_fn_name(r, &tp.name));
        if !used_as_value_ty {
            out.insert(tp.name.clone());
        }
    }
    out
}

/// Computes `(non_escaping_params, spawned_fn_params)` across a program via fixed-point dataflow.
fn compute_fn_param_flow(prog: &Program) -> (HashSet<(String, usize)>, HashSet<(String, usize)>) {
    let mut non_esc: HashSet<(String, usize)> = HashSet::new();
    for f in &prog.fns {
        for (i, p) in f.params.iter().enumerate() {
            if peel_fn_type_ast(&p.ty).is_some() {
                non_esc.insert((f.name.clone(), i));
            }
        }
    }

    struct EscCheck<'a> {
        pname: &'a str,
        non_esc: &'a HashSet<(String, usize)>,
        escaped: bool,
    }
    impl EscCheck<'_> {
        fn expr(&mut self, e: &Expr, in_non_esc_ctx: bool) {
            if self.escaped {
                return;
            }
            match &e.kind {
                ExprKind::Var(n) if n == self.pname => {
                    if !in_non_esc_ctx {
                        self.escaped = true;
                    }
                }
                ExprKind::Call { name, args, .. } if name.starts_with("__lam#") => {
                    if let Some(Expr { kind: ExprKind::Block(b), .. }) = args.first() {
                        self.block(b, in_non_esc_ctx);
                    }
                }
                ExprKind::Call { name, args, .. } => {
                    for (idx, a) in args.iter().enumerate() {
                        let ok = name == self.pname || self.non_esc.contains(&(name.clone(), idx));
                        self.expr(a, ok);
                    }
                }
                ExprKind::Method { recv, name, args, .. } => {
                    self.expr(recv, false);
                    let iter_cb = Ck::is_iter_or_map_method_name(name, args.len());
                    for a in args {
                        self.expr(a, iter_cb);
                    }
                }
                ExprKind::Spawn { args, .. }
                | ExprKind::Variant { args, .. }
                | ExprKind::StaticCall { args, .. }
                | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a, false);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs, false);
                    self.expr(rhs, false);
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Field { base: x, .. }
                | ExprKind::Decode { arg: x, .. } => self.expr(x, false),
                ExprKind::Index { base, index } => {
                    self.expr(base, false);
                    self.expr(index, false);
                }
                ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe, false);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond, false);
                    self.block(then, false);
                    if let Some(el) = els {
                        self.block(el, false);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut, false);
                    for a in arms {
                        self.expr(&a.body, false);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        match &a.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan, false),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.expr(chan, false);
                                self.expr(val, false);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.expr(&a.body, false);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                    self.block(b, false);
                }
                ExprKind::With { value, body, .. } => {
                    self.expr(value, false);
                    self.block(body, false);
                }
                _ => {}
            }
        }
        fn block(&mut self, b: &Block, allow_tail_call_ctx: bool) {
            for s in &b.stmts {
                match s {
                    Stmt::Let { value, .. }
                    | Stmt::LetPair { value, .. }
                    | Stmt::Var { value, .. }
                    | Stmt::LetFields { value, .. }
                    | Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value, false),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index, false);
                        self.expr(value, false);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond, false);
                        self.block(body, false);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = &b.tail {
                self.expr(t, allow_tail_call_ctx);
            }
        }
    }

    loop {
        let mut removed = Vec::new();
        for &(ref fname, idx) in &non_esc {
            if let Some(f) = prog.fns.iter().find(|f| f.name == *fname) {
                if let Some(p) = f.params.get(idx) {
                    let mut ck = EscCheck { pname: &p.name, non_esc: &non_esc, escaped: false };
                    ck.block(&f.body, false);
                    if ck.escaped {
                        removed.push((fname.clone(), idx));
                    }
                }
            }
        }
        if removed.is_empty() {
            break;
        }
        for k in removed {
            non_esc.remove(&k);
        }
    }

    // Track `(fn_name, param_idx)` that forward a `fn` parameter into `spawn` or `send`.
    let mut spawned: HashSet<(String, usize)> = HashSet::new();
    struct SpawnCheck<'a> {
        pname: &'a str,
        spawned: &'a HashSet<(String, usize)>,
        crosses: bool,
    }
    impl SpawnCheck<'_> {
        fn mentions(&self, e: &Expr) -> bool {
            match &e.kind {
                ExprKind::Var(n) => n == self.pname,
                ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, fe)| self.mentions(fe)),
                ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => args.iter().any(|a| self.mentions(a)),
                ExprKind::Call { name, args, .. } if name.starts_with("__lam#") => {
                    args.first().is_some_and(|a| self.mentions(a))
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                    b.stmts.iter().any(|s| match s {
                        Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::Expr(value) | Stmt::Return(value, _) => self.mentions(value),
                        _ => false,
                    }) || b.tail.as_deref().is_some_and(|t| self.mentions(t))
                }
                _ => false,
            }
        }
        fn block(&mut self, b: &Block) {
            for s in &b.stmts {
                match s {
                    Stmt::Let { value, .. }
                    | Stmt::LetPair { value, .. }
                    | Stmt::Var { value, .. }
                    | Stmt::LetFields { value, .. }
                    | Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index);
                        self.expr(value);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond);
                        self.block(body);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = &b.tail {
                self.expr(t);
            }
        }
        fn expr(&mut self, e: &Expr) {
            if self.crosses {
                return;
            }
            match &e.kind {
                ExprKind::Spawn { args, .. } => {
                    if args.iter().any(|a| self.mentions(a)) {
                        self.crosses = true;
                        return;
                    }
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Call { name, args, .. } if name == "send" || name == "__cls_audit_send" => {
                    if args.get(1).is_some_and(|a| self.mentions(a)) {
                        self.crosses = true;
                        return;
                    }
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Call { name, args, .. } => {
                    for (idx, a) in args.iter().enumerate() {
                        if self.spawned.contains(&(name.clone(), idx)) && self.mentions(a) {
                            self.crosses = true;
                            return;
                        }
                        self.expr(a);
                    }
                }
                ExprKind::Method { recv, args, .. } => {
                    self.expr(recv);
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs);
                    self.expr(rhs);
                }
                ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } => self.expr(x),
                ExprKind::Index { base, index } => {
                    self.expr(base);
                    self.expr(index);
                }
                ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond);
                    self.block(then);
                    if let Some(el) = els {
                        self.block(el);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut);
                    for a in arms {
                        self.expr(&a.body);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        match &a.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                if self.mentions(val) {
                                    self.crosses = true;
                                    return;
                                }
                                self.expr(chan);
                                self.expr(val);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.expr(&a.body);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.block(b),
                ExprKind::With { value, body, .. } => {
                    self.expr(value);
                    self.block(body);
                }
                _ => {}
            }
        }
    }
    loop {
        let mut added = Vec::new();
        for f in &prog.fns {
            for (i, p) in f.params.iter().enumerate() {
                if peel_fn_type_ast(&p.ty).is_some() && !spawned.contains(&(f.name.clone(), i)) {
                    let mut sc = SpawnCheck { pname: &p.name, spawned: &spawned, crosses: false };
                    sc.block(&f.body);
                    if sc.crosses {
                        added.push((f.name.clone(), i));
                    }
                }
            }
        }
        if added.is_empty() {
            break;
        }
        for k in added {
            spawned.insert(k);
        }
    }
    (non_esc, spawned)
}

fn expr_has_top_level_try(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Try(..) | ExprKind::With { .. } => true,
        ExprKind::TryBlock(_) => false,
        ExprKind::Call { name, .. } if name.starts_with("__lam#") => false,
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
            args.iter().any(expr_has_top_level_try)
        }
        ExprKind::Method { recv, args, .. } => expr_has_top_level_try(recv) || args.iter().any(expr_has_top_level_try),
        ExprKind::Binary { lhs, rhs, .. } => expr_has_top_level_try(lhs) || expr_has_top_level_try(rhs),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } => expr_has_top_level_try(x),
        ExprKind::Index { base, index } => expr_has_top_level_try(base) || expr_has_top_level_try(index),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, fe)| expr_has_top_level_try(fe)),
        ExprKind::If { cond, then, els } => {
            expr_has_top_level_try(cond)
                || block_has_top_level_try(then)
                || els.as_ref().is_some_and(block_has_top_level_try)
        }
        ExprKind::Match { scrut, arms } => expr_has_top_level_try(scrut) || arms.iter().any(|a| expr_has_top_level_try(&a.body)),
        ExprKind::Select { arms, .. } => arms.iter().any(|a| expr_has_top_level_try(&a.body)),
        ExprKind::Block(b) | ExprKind::Arena { block: b, .. } => block_has_top_level_try(b),
        _ => false,
    }
}

fn block_has_top_level_try(b: &Block) -> bool {
    b.stmts.iter().any(|s| match s {
        Stmt::Let { value, .. }
        | Stmt::LetPair { value, .. }
        | Stmt::Var { value, .. }
        | Stmt::LetFields { value, .. }
        | Stmt::Assign { value, .. }
        | Stmt::SetVar { value, .. }
        | Stmt::Expr(value)
        | Stmt::Discard(value)
        | Stmt::Return(value, _) => expr_has_top_level_try(value),
        Stmt::IndexAssign { index, value, .. } => expr_has_top_level_try(index) || expr_has_top_level_try(value),
        Stmt::While { cond, body, .. } => expr_has_top_level_try(cond) || block_has_top_level_try(body),
        Stmt::Break(_) | Stmt::Continue(_) => false,
    }) || b.tail.as_deref().is_some_and(expr_has_top_level_try)
}

/// A surface type written `T@a` (a value of an arena), at the top or in an argument.
fn has_region(t: &Type) -> bool {
    t.region.as_ref().map_or(false, |r| !r.is_empty()) || t.args.iter().any(has_region)
}

/// The trait and method of an impl method's name `Trait::m[Type]`.
fn impl_method_parts(name: &str) -> Option<(&str, &str)> {
    let (a, b) = (name.find("::")?, name.find('[')?);
    (a + 2 <= b).then(|| (&name[..a], &name[a + 2..b]))
}

/// Lane 111: the help line of E0201 (handle used as a value), E0202 (a value of an arena leaves it) and E0203 (an arena in a signature): the two rewrites.
const ARENA_REWRITES: &str = "write the allocation inside the arena block, or allocate in the caller's block and pass the buffer as `var` (fill pattern)";

/// Lane 293 (B-684, DECISIONS 117.293 A1): the consuming positions E0110 names at a take-out (`Ck::at_field`).
const MATCH_AT: &str = "`match` on";
const IS_AT: &str = "`is` on";
const DISCARD_AT: &str = "`discard` of";

/// Lane 111: a surface type that is an `arena` handle, or carries a region (`T@a`), anywhere in its arguments.
fn names_arena(t: &Type) -> bool {
    t.name == "arena" || t.region.is_some() || t.args.iter().any(names_arena)
}

/// How a parameter of a `@foreign` function crosses the C ABI (lane 221, DECISIONS 116.183 D2; docs/design/FFI_DESIGN.md
/// section 4; lane 315 adds handles and `@repr(c)`; stage F3 adds `unique Bytes`). The C backend lowers each form; every other type is E1505.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CAbi {
    /// `Int`, `Int8`..`Int64`, `UInt8`..`UInt64`, `Float`, `Bool`: the C scalar, by value.
    Scalar,
    /// `borrow Str`: `const char*` and `size_t`.
    BorrowStr,
    /// `borrow Bytes`: `const uint8_t*` and `size_t`.
    BorrowBytes,
    /// `var Bytes`: `uint8_t*` and `size_t` (C may write inside the buffer, never resize it).
    VarBytes,
    /// `borrow Slice[Float]` (stage F1.5 `@export` only): `const double*` and `size_t`, zero-copy.
    BorrowSliceFloat,
    /// `var Slice[Float]` (stage F1.5 `@export` only): `double*` and `size_t`, zero-copy in-place.
    VarSliceFloat,
    /// `borrow Slice[Int]` (stage F1.5 `@export` only): `const int64_t*` and `size_t`, zero-copy.
    BorrowSliceInt,
    /// `var Slice[Int]` (stage F1.5 `@export` only): `int64_t*` and `size_t`, zero-copy in-place.
    VarSliceInt,
    /// `unique Bytes` (stage F3, `blocking: true` only): ownership moves into the pool job and returns in the result.
    UniqueBytes,
    /// `borrow H` of a foreign handle `H` (lane 315 D2): the hidden C pointer, as `void *`; C keeps nothing after the call.
    BorrowHandle(String),
    /// A `@repr(c)` struct `S`, bare (lane 315 D4): passed by value.
    Repr(String),
}

/// How the result of a `@foreign` function crosses the C ABI (lane 315; stage F3 adds `Blocking`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CResult {
    /// `Int`, `IntN`, `UIntN`, `Float`, `Bool`: the C scalar.
    Scalar,
    /// `Unit`: C `void`.
    Unit,
    /// `H`, a foreign handle (D2): C returns the pointer and never NULL (NULL stops the program).
    Handle(String),
    /// `Option[H]`: C `NULL` is `None`.
    OptHandle(String),
    /// A `@repr(c)` struct, by value (D4).
    Repr(String),
    /// `Str` (D5): a NUL-terminated C-owned `const char *`, copied out; NULL stops the program.
    Str,
    /// `Option[Str]` (D5): NULL is `None`.
    OptStr,
    /// Stage F3 (`blocking: true`): `Result[IoError, T]` where `T` is scalar/`Unit` or `unique type R { status: S, buf: Bytes }`.
    Blocking {
        status_ty: Option<String>,
        struct_name: Option<String>,
        has_buf: bool,
    },
}

/// Whether `f` is a `@foreign(..., blocking: true)` declaration (stage F3).
pub(crate) fn is_foreign_blocking(f: &FnDef) -> bool {
    matches!(f.foreign_arg("blocking"), Some(AttrVal::Lit(Lit::Bool(true))))
}

/// `deadline:` in milliseconds (1..=600000) of a `@foreign` declaration (stage F3).
pub(crate) fn foreign_deadline_ms(f: &FnDef) -> Option<i64> {
    match f.foreign_arg("deadline") {
        Some(AttrVal::Lit(Lit::Int(n))) if (1..=600_000).contains(n) => Some(*n),
        _ => None,
    }
}

/// A `@repr(c)` struct as the stability check and the C backend read it (lane 315 D4).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReprC {
    /// `ctype: "name"`: the library's own type, used instead of a generated typedef.
    pub ctype: Option<String>,
    pub fields: Vec<(String, Type)>,
}

/// What the stability check needs to know about the program's own types (lane 315): which struct is a foreign handle, which
/// is `@repr(c)`, and which has no C layout. Built from the parsed program by `ForeignTypes::of`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ForeignTypes {
    /// Foreign handles (`@foreign` on a `resource type`): name to the C closer.
    handles: BTreeMap<String, String>,
    repr_c: BTreeMap<String, ReprC>,
    /// Every other struct, resource, unique type and enum: name to its field types (an enum has none).
    others: BTreeMap<String, (Vec<Type>, &'static str)>,
    /// Named fields of `unique type` declarations (for stage F3 job result validation).
    unique_structs: BTreeMap<String, Vec<(String, Type)>>,
}

impl ForeignTypes {
    pub(crate) fn of(prog: &Program) -> ForeignTypes {
        let mut ft = ForeignTypes::default();
        for s in &prog.structs {
            if s.is_handle() {
                ft.handles.insert(s.name.clone(), s.foreign_closer().unwrap_or_default().to_string());
            } else if s.is_repr_c() {
                ft.repr_c.insert(s.name.clone(), ReprC { ctype: s.repr_ctype().map(str::to_string), fields: s.fields.clone() });
            } else {
                let kind = if s.resource { "resource" } else if s.unique { "unique type" } else { "default-layout struct" };
                if s.unique && !s.resource {
                    ft.unique_structs.insert(s.name.clone(), s.fields.clone());
                }
                ft.others.insert(s.name.clone(), (s.fields.iter().map(|(_, t)| t.clone()).collect(), kind));
            }
        }
        for e in &prog.enums {
            ft.others.insert(e.name.clone(), (e.variants.iter().flat_map(|(_, ts)| ts.iter().cloned()).collect(), "enum"));
        }
        ft
    }

    /// `name` is a foreign handle type.
    pub(crate) fn is_handle(&self, name: &str) -> bool {
        self.handles.contains_key(name)
    }

    /// The C closer of the foreign handle `name` (read by the C backend).
    pub(crate) fn closer(&self, name: &str) -> Option<&str> {
        self.handles.get(name).map(String::as_str)
    }

    /// The C closer of every foreign handle type, once each in name order (the C backend declares `void c_name(void *);`).
    pub(crate) fn closers(&self) -> Vec<String> {
        let mut v: Vec<String> = self.handles.values().cloned().collect();
        v.sort();
        v.dedup();
        v
    }

    /// The `@repr(c)` struct `name`, if it is one.
    pub(crate) fn repr(&self, name: &str) -> Option<&ReprC> {
        self.repr_c.get(name)
    }

    /// The named fields of a `unique type` (stage F3 job result validation).
    pub(crate) fn unique_struct(&self, name: &str) -> Option<&[(String, Type)]> {
        self.unique_structs.get(name).map(Vec::as_slice)
    }

    /// The first foreign handle `t` mentions: as the type itself, in a type argument, or in a field of a struct it names.
    pub(crate) fn handle_in(&self, t: &Type) -> Option<String> {
        self.handle_in_seen(t, &mut HashSet::new())
    }

    /// The first foreign handle `t` names itself, as the type or in a type argument (`Option[H]`, `Result[E, H]`), without
    /// looking into the fields of other types.
    pub(crate) fn handle_named_in(&self, t: &Type) -> Option<String> {
        if self.is_handle(&t.name) {
            return Some(t.name.clone());
        }
        t.args.iter().find_map(|a| self.handle_named_in(a))
    }

    fn handle_in_seen(&self, t: &Type, seen: &mut HashSet<String>) -> Option<String> {
        if self.is_handle(&t.name) {
            return Some(t.name.clone());
        }
        if let Some(h) = t.args.iter().find_map(|a| self.handle_in_seen(a, seen)) {
            return Some(h);
        }
        if seen.insert(t.name.clone()) {
            if let Some((fields, _)) = self.others.get(&t.name) {
                return fields.iter().find_map(|f| self.handle_in_seen(f, seen));
            }
        }
        None
    }

    /// Why a named type has no C layout, when it is a program type other than a handle or a `@repr(c)` struct.
    fn no_layout(&self, name: &str) -> Option<String> {
        let (_, kind) = self.others.get(name)?;
        Some(match *kind {
            "default-layout struct" => format!("`{}` is a default-layout struct, which has no C layout; write `@repr(c)` on it (scalar fields only) to pass it by value", name),
            "enum" => format!("`{}` is an enum, which has no C layout (a tag over its variants)", name),
            other => format!("`{}` is a {}, which has no C layout", name, other),
        })
    }
}

/// The scalar types that cross the C ABI by value (FFI_DESIGN.md section 4).
const C_SCALARS: &[&str] = &["Int", "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Float", "Bool"];

/// The words that wrap a type as a mode (`borrow T`, `var T`, `unique T`, `own T`, `dyn T`).
const MODE_WORDS: &[&str] = &["borrow", "var", "unique", "own", "dyn"];

/// The C form of a parameter type of a `@foreign` function (R-CTX-5), or the case that makes the type unstable. The message
/// names the case (FFI_DESIGN.md section 5, one row per form).
pub(crate) fn foreign_param_abi(t: &Type, ft: &ForeignTypes) -> Result<CAbi, String> {
    foreign_param_abi_for(t, ft, false)
}

/// The C form of a parameter type of an `@export` function (stage F1 + F1.5 zero-copy typed numeric slices).
/// Keeps `@foreign` behavior unchanged by extending only `@export` with `borrow/var Slice[Float|Int]`.
pub(crate) fn export_param_abi(t: &Type, ft: &ForeignTypes) -> Result<CAbi, String> {
    let (mode, inner) = match t.args.as_slice() {
        [inner] if MODE_WORDS.contains(&t.name.as_str()) => (t.name.as_str(), inner),
        _ => ("", t),
    };
    if inner.name == "Slice" && !inner.args.is_empty() {
        let bare_elem = |x: &Type, n: &str| x.args.is_empty() && x.region.is_none() && x.name == n;
        if inner.region.is_none() && inner.args.len() == 1 {
            if mode == "borrow" && bare_elem(&inner.args[0], "Float") {
                return Ok(CAbi::BorrowSliceFloat);
            }
            if mode == "var" && bare_elem(&inner.args[0], "Float") {
                return Ok(CAbi::VarSliceFloat);
            }
            if mode == "borrow" && bare_elem(&inner.args[0], "Int") {
                return Ok(CAbi::BorrowSliceInt);
            }
            if mode == "var" && bare_elem(&inner.args[0], "Int") {
                return Ok(CAbi::VarSliceInt);
            }
        }
        if !matches!(mode, "borrow" | "var") {
            return Err(format!(
                "`{}` must be passed as `borrow Slice[Float|Int]` or `var Slice[Float|Int]` across `@export`",
                written(t)
            ));
        }
        return Err(format!(
            "`{}` is not supported across `@export`: only `borrow Slice[Float]`, `var Slice[Float]`, `borrow Slice[Int]`, and `var Slice[Int]` are export-stable",
            written(t)
        ));
    }
    foreign_param_abi(t, ft)
}

/// Blocking-aware C parameter ABI check (stage F3: `blocking: true` allows scalars and at most one `unique Bytes` only).
pub(crate) fn foreign_param_abi_for(t: &Type, ft: &ForeignTypes, blocking: bool) -> Result<CAbi, String> {
    let bare = |x: &Type, n: &str| x.args.is_empty() && x.region.is_none() && x.name == n;
    let scalar = |x: &Type| x.args.is_empty() && x.region.is_none() && C_SCALARS.contains(&x.name.as_str());
    // The mode word around the type ("" for none) and the type it wraps.
    let (mode, inner) = match t.args.as_slice() {
        [inner] if MODE_WORDS.contains(&t.name.as_str()) => (t.name.as_str(), inner),
        _ => ("", t),
    };
    if blocking {
        if mode.is_empty() && scalar(t) {
            return Ok(CAbi::Scalar);
        }
        if mode == "unique" && bare(inner, "Bytes") {
            return Ok(CAbi::UniqueBytes);
        }
        return Err(format!(
            "`{}` cannot cross a blocking `@foreign` boundary: only scalars and at most one `unique Bytes` cross, because a deadline or a cancellation may end the riverflow while C still runs",
            written(t)
        ));
    }
    if mode.is_empty() && scalar(t) {
        return Ok(CAbi::Scalar);
    }
    if mode == "borrow" && bare(inner, "Str") {
        return Ok(CAbi::BorrowStr);
    }
    if mode == "borrow" && bare(inner, "Bytes") {
        return Ok(CAbi::BorrowBytes);
    }
    if mode == "var" && bare(inner, "Bytes") {
        return Ok(CAbi::VarBytes);
    }
    // Lane 315 D2: a handle crosses only as `borrow H`; every other form of it would move it to C or let C replace it.
    if inner.args.is_empty() && inner.region.is_none() && ft.is_handle(&inner.name) {
        let h = &inner.name;
        return match mode {
            "borrow" => Ok(CAbi::BorrowHandle(h.clone())),
            "var" => Err(format!("`var {h}`: C cannot replace a handle; lend it as `borrow {h}` (a handle is consumed only by its closer)")),
            _ => Err(format!("a handle `{h}` by value would move it to C; a handle is consumed only by its closer, so lend it as `borrow {h}`")),
        };
    }
    if let Some(h) = ft.handle_in(inner) {
        return Err(format!(
            "a handle `{h}` inside `{}`: a handle crosses only as `borrow {h}` (it is consumed only by its closer)",
            written(inner)
        ));
    }
    // Lane 315 D4: a `@repr(c)` struct crosses by value, written bare.
    if inner.args.is_empty() && inner.region.is_none() && ft.repr(&inner.name).is_some() {
        if mode.is_empty() {
            return Ok(CAbi::Repr(inner.name.clone()));
        }
        return Err(format!("`@repr(c)` struct `{0}` crosses by value, written bare; `{1} {0}` is not a C form", inner.name, mode));
    }
    if (mode == "var" || mode == "borrow") && scalar(inner) {
        return Err(format!("`{} {}` is a pointer to a scalar (an out-parameter); pass the value and return results", mode, inner.name));
    }
    if mode == "var" && bare(inner, "Str") {
        return Err("`var Str`: C cannot write a Caiman Str; lend a `var Bytes` buffer".to_string());
    }
    if (mode == "unique" || mode == "own") && bare(inner, "Bytes") {
        return Err("`unique Bytes` would hand the buffer to C, and ownership never moves to C in F1; lend it as `var Bytes`".to_string());
    }
    if (mode.is_empty() || mode == "own" || mode == "unique") && bare(inner, "Str") {
        return Err("an owned `Str` would move to C; lend it as `borrow Str`".to_string());
    }
    if mode.is_empty() && bare(t, "Bytes") {
        return Err("an owned `Bytes` would move to C; lend it as `borrow Bytes` or `var Bytes`".to_string());
    }
    // `dyn X`, with or without a mode word around it.
    let dyn_of = |x: &Type| (x.name == "dyn" && x.args.len() == 1).then(|| x.args[0].name.clone());
    if let Some(x) = dyn_of(t).or_else(|| dyn_of(inner)) {
        return Err(format!("`dyn {}` has no C layout (a tag over its implementors)", x));
    }
    if HOST_RESOURCES.contains(&inner.name.as_str()) {
        return Err(format!("`{}` is a host resource (run-time state) with no C form", inner.name));
    }
    if let Some(why) = ft.no_layout(&inner.name).filter(|_| inner.args.is_empty()) {
        return Err(why);
    }
    if !mode.is_empty() && scalar(inner) {
        return Err(format!("`{} {}` is not a C form: a scalar crosses by value, written bare", mode, inner.name));
    }
    if !mode.is_empty() {
        return Err(format!("`{}` has no C layout (a struct crosses as a `@repr(c)` struct of scalar fields, a handle as `borrow H`)", inner.name));
    }
    Err("only `Int`, `Int8`..`Int64`, `UInt8`..`UInt64`, `Float`, `Bool`, `borrow Str`, `borrow Bytes`, `var Bytes`, `borrow H` of a foreign handle and a `@repr(c)` struct of scalar fields cross the C ABI".to_string())
}

/// The C form of a result type of a `@foreign` function (R-CTX-5): a scalar, `Unit` (C `void`), a foreign handle `H` or
/// `Option[H]`, a `@repr(c)` struct, or (lane 315 D5) a C-owned string copied out as `Str` or `Option[Str]`.
pub(crate) fn foreign_result_abi(t: &Type, ft: &ForeignTypes) -> Result<CResult, String> {
    foreign_result_abi_for(t, ft, false, false)
}

/// Blocking-aware C result ABI check (stage F3: `Result[IoError, T]`, where `T` is scalar/`Unit` or `unique type R { status: S, buf: Bytes }`).
pub(crate) fn foreign_result_abi_for(t: &Type, ft: &ForeignTypes, blocking: bool, has_buf: bool) -> Result<CResult, String> {
    let plain = |x: &Type| x.args.is_empty() && x.region.is_none();
    if blocking {
        if !(t.name == "Result" && t.region.is_none() && t.args.len() == 2 && plain(&t.args[0]) && t.args[0].name == "IoError") {
            return Err(format!(
                "a blocking `@foreign` function must return `Result[IoError, T]` (got `{}`)",
                written(t)
            ));
        }
        let ok_ty = &t.args[1];
        if !has_buf {
            if plain(ok_ty) && C_SCALARS.contains(&ok_ty.name.as_str()) {
                return Ok(CResult::Blocking {
                    status_ty: Some(ok_ty.name.clone()),
                    struct_name: None,
                    has_buf: false,
                });
            }
            if plain(ok_ty) && ok_ty.name == "Unit" {
                return Ok(CResult::Blocking {
                    status_ty: None,
                    struct_name: None,
                    has_buf: false,
                });
            }
            return Err(format!(
                "a blocking `@foreign` function without a `unique Bytes` parameter must return `Result[IoError, T]` where `T` is a scalar or `Unit` (got `{}`)",
                written(ok_ty)
            ));
        }
        if plain(ok_ty) {
            if let Some(fields) = ft.unique_struct(&ok_ty.name) {
                if fields.len() == 2
                    && fields[0].0 == "status"
                    && plain(&fields[0].1)
                    && C_SCALARS.contains(&fields[0].1.name.as_str())
                    && fields[1].0 == "buf"
                    && plain(&fields[1].1)
                    && fields[1].1.name == "Bytes"
                {
                    return Ok(CResult::Blocking {
                        status_ty: Some(fields[0].1.name.clone()),
                        struct_name: Some(ok_ty.name.clone()),
                        has_buf: true,
                    });
                }
            }
        }
        return Err(format!(
            "a blocking `@foreign` function with a `unique Bytes` parameter must return `Result[IoError, R]` where `R` is a `unique type {{ status: <scalar>, buf: Bytes }}` in that field order (got `{}`)",
            written(ok_ty)
        ));
    }
    // A result written `unique H` is the same value as `H`.
    let t = match t.args.as_slice() {
        [inner] if t.name == "unique" => inner,
        _ => t,
    };
    let opt_of = |x: &Type| (x.name == "Option" && x.args.len() == 1 && x.region.is_none()).then(|| match x.args[0].name.as_str() {
        "unique" if x.args[0].args.len() == 1 => x.args[0].args[0].clone(),
        _ => x.args[0].clone(),
    });
    if plain(t) {
        if C_SCALARS.contains(&t.name.as_str()) {
            return Ok(CResult::Scalar);
        }
        if t.name == "Unit" {
            return Ok(CResult::Unit);
        }
        if t.name == "Str" {
            return Ok(CResult::Str);
        }
        if t.name == "Bytes" {
            return Err("a `Bytes` result cannot come back from C (C memory is not a Caiman buffer); write into a `var Bytes` argument and return a length".to_string());
        }
        if ft.is_handle(&t.name) {
            return Ok(CResult::Handle(t.name.clone()));
        }
        if ft.repr(&t.name).is_some() {
            return Ok(CResult::Repr(t.name.clone()));
        }
        if let Some(why) = ft.no_layout(&t.name) {
            return Err(why);
        }
    }
    if let Some(x) = opt_of(t) {
        if plain(&x) && x.name == "Str" {
            return Ok(CResult::OptStr);
        }
        if plain(&x) && ft.is_handle(&x.name) {
            return Ok(CResult::OptHandle(x.name.clone()));
        }
        if plain(&x) && x.name == "Bytes" {
            return Err("an `Option[Bytes]` result cannot come back from C (C memory is not a Caiman buffer)".to_string());
        }
    }
    Err("a result crosses only as `Int`, `Int8`..`UInt64`, `Float`, `Bool`, `Unit`, `Str`, `Option[Str]`, a foreign handle `H`, `Option[H]` or a `@repr(c)` struct".to_string())
}

/// A surface type as the program writes it: a mode word in front (`borrow Bytes`, `var Int`, `dyn Shape`), type arguments
/// in brackets (`Name[A, B]`), a region after (`@a`).
fn written(t: &Type) -> String {
    let mut s = if MODE_WORDS.contains(&t.name.as_str()) && t.args.len() == 1 {
        format!("{} {}", t.name, written(&t.args[0]))
    } else if t.args.is_empty() {
        t.name.clone()
    } else {
        let args: Vec<String> = t.args.iter().map(written).collect();
        format!("{}[{}]", t.name, args.join(", "))
    };
    if let Some(r) = &t.region {
        s.push('@');
        s.push_str(r);
    }
    s
}

/// A C identifier: a letter or `_` first, then letters, digits or `_` (ASCII only, non-empty).
fn is_c_identifier(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The name a type is known by in `impl Error` and `impl Convert`: `Str` is `String`.
/// Why an impl method's signature differs from the trait's (R-TRT-8), with `Self` read as the implementing type.
/// `None` when they agree. Effects are compared only when the impl writes them (an inferred set is checked later).
fn signature_mismatch(decl: &FnDef, imp: &FnDef, me: &str) -> Option<String> {
    if decl.params.len() != imp.params.len() {
        return Some(format!("takes {} parameter(s), the trait's takes {}", imp.params.len(), decl.params.len()));
    }
    // Lane 035b (B4): the impl method has exactly the trait method's type parameters, with the same bounds.
    let tps = |f: &FnDef| f.tparams.iter().map(|t| t.bounds.clone()).collect::<Vec<_>>();
    if tps(decl) != tps(imp) {
        return Some("has type parameters or bounds that differ from the trait's".to_string());
    }
    // Lane 035b (B1): a result in an arena (`@a`) is never part of a trait method's signature (checked on the trait too).
    if decl.ret.as_ref().map_or(false, |t| has_region(t)) != imp.ret.as_ref().map_or(false, |t| has_region(t)) {
        return Some("returns a value of an arena where the trait's does not, or the reverse (R-TRT-8)".to_string());
    }
    for (d, i) in decl.params.iter().zip(&imp.params) {
        if !same_type(&subst_self(&d.ty, me), &i.ty) {
            return Some("has a parameter type or receiver mode that differs from the trait's".to_string());
        }
    }
    if !imp.infer_ret {
        let want = decl.ret.as_ref().map(|t| subst_self(t, me));
        let same = match (&want, &imp.ret) {
            (None, None) => true,
            (Some(a), Some(b)) => same_type(a, b),
            _ => false,
        };
        if !same {
            return Some("returns a type that differs from the trait's".to_string());
        }
        // lane 035 review (batch A): the borrow source is compared by parameter position, so a renamed parameter still
        // matches and a result borrowed from another parameter does not (R-OWN-4, H2).
        let dsrc = decl_ret_src(&decl.ret).and_then(|s| decl.params.iter().position(|p| p.name == s));
        let isrc = decl_ret_src(&imp.ret).and_then(|s| imp.params.iter().position(|p| p.name == s));
        if dsrc != isrc {
            return Some("returns a borrow of a different parameter than the trait's".to_string());
        }
    }
    // The impl's declared effects are a subset of the trait's (DECISIONS 103.28, H2): an upper bound.
    if let Some(ie) = &imp.effects {
        let want = decl.effects.clone().unwrap_or_default();
        if ie.iter().any(|e| !want.contains(e)) {
            return Some("declares an effect the trait's signature does not allow".to_string());
        }
    }
    None
}

/// The receiver mode of a trait method called through `dyn` (R-TRT-8, D3): as written, or the mode the normaliser gives the
/// receiver of the implementing type. `own self` takes a unique one and copies a counted one; a plain receiver of a
/// `// modes: new` trait reads (G7).
/// `""` is today's plain receiver.
fn trait_recv_mode(decl: &FnDef, counted: bool) -> &'static str {
    let Some(r) = decl.params.first() else {
        return "";
    };
    match r.ty.name.as_str() {
        "borrow" => "borrow",
        "unique" => "unique",
        "var" => "var",
        "own" if counted => "",
        "own" => "unique",
        // G7 (DECISIONS 117.38): an unmarked receiver of a `// modes: new` trait reads for every `dyn`, counted or unique.
        _ if r.ty.args.is_empty() && decl.read_default => "borrow",
        _ => "",
    }
}

/// Unique-kind (D3): `unique_field`, and an `Option` whose payload is unique-kind (a generic `T` is counted).
fn unique_kind(ck: &Ck, t: &Ty) -> bool {
    if ck.unique_field(t) {
        return true;
    }
    matches!(ck.resolve(t), Ty::Option(x) if ck.unique_field(&x))
}

#[derive(Clone, Copy)]
struct SyncxBuiltinSpec {
    arity: usize,
    unique: bool,
    resource: bool,
    is_enum: bool,
    closes_syncx: bool,
}

fn syncx_builtin_spec(name: &str) -> Option<SyncxBuiltinSpec> {
    let s = |arity, unique, resource, is_enum, closes_syncx| {
        Some(SyncxBuiltinSpec { arity, unique, resource, is_enum, closes_syncx })
    };
    match name {
        "Mutex" | "Watch" | "WatchTx" | "WatchRx" | "WatchPair" | "RwSnapshot" | "OnceCell"
        | "BroadcastTx" | "Pool" | "ErrGroup" => s(1, false, false, false, false),
        "Singleflight" => s(2, false, false, false, false),
        "OneshotPair" | "BroadcastRx" | "BroadcastPair" => s(1, true, false, false, false),
        "MutexGuard" | "OnceTicket" | "PoolInitTicket" | "Lease" | "EgWorker" | "OneshotTx" | "OneshotRx" => {
            s(1, true, true, false, true)
        }
        "SfLeader" => s(2, true, true, false, true),
        "OnceAcquire" | "PoolAcquire" => s(1, false, false, true, false),
        "SfOutcome" => s(2, false, false, true, false),
        _ => None,
    }
}

/// A type that still holds an unsolved type variable or an undeclared name: its kind cannot be told (D3, a hard stop, never counted).
fn unsolved_ty(ck: &Ck, t: &Ty) -> bool {
    match ck.resolve(t) {
        Ty::Var(_) => true,
        // A name no declaration gives (conv reports nothing for it) has no kind. The builtins are `Bytes`, `arena`, and the
        // built-in error types the checker knows (`IoError`, `Full`, `DecodeError`, `ConvertError`), which are error_impls.
        Ty::Named(n, args) => {
            let known = ck.adts.contains_key(&n) || ck.error_impls.contains(&n) || n == "Bytes" || n == "arena" || syncx_builtin_spec(&n).is_some();
            !known || args.iter().any(|a| unsolved_ty(ck, a))
        }
        Ty::Unique(x) | Ty::Borrow(x) | Ty::Cell(x) | Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) => unsolved_ty(ck, &x),
        Ty::Result(e, x) => unsolved_ty(ck, &e) || unsolved_ty(ck, &x),
        Ty::Fn { params, ret, .. } => params.iter().any(|p| unsolved_ty(ck, p)) || unsolved_ty(ck, &ret),
        _ => false,
    }
}

const READ_UNIQUE_DYN: &str = "$read_unique_dyn";

fn is_read_unique_dyn_ast(ty: &Type) -> bool {
    ty.name == "borrow" && ty.args.first().is_some_and(|a| a.source.as_deref() == Some(READ_UNIQUE_DYN))
}

/// One parameter in its internal form (D3): the kind of its type decides the mode, and nothing else does. `own` is
/// unique -> `unique T`, counted -> `T`, a `Result` or `Option` of a unique payload -> `T` (a plain move, lane 300); an unmarked parameter of a `// modes: new` function is unique -> read (`borrow T`,
/// `read`), counted -> unchanged. The explicit old spellings (`var`, `borrow`, `unique`) are unchanged.
fn norm_param(ck: &mut Ck, p: &Param, read_default: bool, tparams: &[String], fn_name: &str, line: usize, ret_src: Option<&str>) -> Result<Param, Vec<String>> {
    // G2 (DECISIONS 117.38): in a `// modes: new` function `unique dyn T` is a type, never the old `unique` mode. Unmarked it
    // reads like `dyn T` (G1), except `unique` stays marked inside `borrow` so a counted `dyn T` is refused; `own x: unique dyn T` below moves.
    if read_default
        && p.ty.name == "unique"
        && p.ty.args.len() == 1
        && (p.ty.args[0].name == "dyn" || (p.ty.args[0].args.is_empty() && p.ty.args[0].name.ends_with("$dyn")))
    {
        let mut inner = p.ty.clone();
        inner.source = Some(READ_UNIQUE_DYN.to_string());
        return Ok(Param { name: p.name.clone(), ty: crate::parser::Type { name: "borrow".to_string(), args: vec![inner], source: None, region: None }, read: true });
    }
    if matches!(p.ty.name.as_str(), "var" | "borrow" | "unique") {
        return Ok(p.clone());
    }
    let own = p.ty.name == "own" && p.ty.args.len() == 1;
    if !own && !read_default {
        return Ok(p.clone());
    }
    let inner = if own { p.ty.args[0].clone() } else { p.ty.clone() };
    if inner.name == "Slice" && !inner.args.is_empty() {
        return Ok(p.clone());
    }
    let saved = std::mem::replace(&mut ck.tparams_in_scope, tparams.to_vec());
    let n = ck.errs.len();
    let t = ck.conv(&inner, true, line);
    ck.tparams_in_scope = saved;
    if ck.errs.len() > n {
        return Err(ck.errs.split_off(n));
    }
    if unsolved_ty(ck, &t) {
        return Err(vec![format!("error: internal: cannot tell the kind of parameter `{}` of `{}`", p.name, fn_name)]);
    }
    let wrap = |mode: &str| crate::parser::Type { name: mode.to_string(), args: vec![inner.clone()], source: None, region: None };
    let unique = unique_kind(ck, &t);
    // A `Result` or `Option` that holds a unique payload is moved like a counted value and cannot be matched or passed as
    // `unique Result[..]` (B-836), so `own` of it is today's plain move (lane 300, A2).
    let holder = matches!(ck.resolve(&t), Ty::Result(..) | Ty::Option(_));
    match (own, unique) {
        (true, true) if !holder => Ok(Param { name: p.name.clone(), ty: wrap("unique"), read: false }),
        (true, true) => Ok(Param { name: p.name.clone(), ty: inner, read: false }),
        (true, false) => Ok(Param { name: p.name.clone(), ty: inner, read: false }),
        (false, true) => Ok(Param { name: p.name.clone(), ty: wrap("borrow"), read: true }),
        // G4, G1, G7 and K4 (DECISIONS 117.38): an unmarked parameter whose type is a bare type parameter or a `dyn`, an
        // unmarked receiver `self`, and the parameter the result's `borrow[p]` names, read: each can stand for unique data or
        // is the borrow source. `own x: T`, `own d: dyn T` and `own self` above are today's plain copies (a move of a unique
        // `self`); an explicit `own p` named by `borrow[p]` stays E0104.
        (false, false) if p.name == "self" || ret_src == Some(p.name.as_str()) || matches!(ck.resolve(&t), Ty::Param(_) | Ty::Dyn(_)) || lowered_dyn(&ck.resolve(&t)) => Ok(Param { name: p.name.clone(), ty: wrap("borrow"), read: true }),
        (false, false) => Ok(p.clone()),
    }
}

/// Lane 448 (B-1087): the parser reads `T::name(args)` as a call of a bound's method whenever `T` is a type parameter in
/// scope, because it does not know the program's enums. When an enum named `T` has a variant `name` and no bound of `T`
/// declares a method `name`, the call is the enum's variant (a bound's method still wins, and an unknown name stays E0605).
/// Types written in annotations are not touched: `: T` is the parameter.
pub fn resolve_param_variants(prog: &mut Program) {
    struct Fix<'a> {
        bounds: &'a [(String, Vec<String>)],
        enums: &'a BTreeMap<&'a str, BTreeSet<&'a str>>,
        traits: &'a BTreeMap<&'a str, BTreeSet<&'a str>>,
    }
    impl Visit for Fix<'_> {
        fn expr(&mut self, e: &mut Expr) {
            let ExprKind::StaticCall { ty, name, .. } = &e.kind else { return };
            let Some((_, bounds)) = self.bounds.iter().find(|(n, _)| n == ty) else { return };
            let is_variant = self.enums.get(ty.as_str()).is_some_and(|vs| vs.contains(name.as_str()));
            let declared = bounds.iter().any(|b| self.traits.get(b.as_str()).is_some_and(|ms| ms.contains(name.as_str())));
            if is_variant && !declared {
                let ExprKind::StaticCall { ty, name, args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) else { unreachable!("matched a static call") };
                e.kind = ExprKind::Variant { ty, name, args };
            }
        }
    }
    let enums: BTreeMap<String, BTreeSet<String>> = prog.enums.iter().map(|d| (d.name.clone(), d.variants.iter().map(|(v, _)| v.clone()).collect())).collect();
    if enums.is_empty() {
        return;
    }
    let traits: BTreeMap<String, BTreeSet<String>> = prog.traits.iter().map(|t| (t.name.clone(), t.methods.iter().map(|m| m.name.clone()).collect())).collect();
    let enums_ref: BTreeMap<&str, BTreeSet<&str>> = enums.iter().map(|(k, v)| (k.as_str(), v.iter().map(|x| x.as_str()).collect())).collect();
    let traits_ref: BTreeMap<&str, BTreeSet<&str>> = traits.iter().map(|(k, v)| (k.as_str(), v.iter().map(|x| x.as_str()).collect())).collect();
    for f in &mut prog.fns {
        if f.tparams.is_empty() || !f.tparams.iter().any(|t| enums_ref.contains_key(t.name.as_str())) {
            continue;
        }
        let bounds: Vec<(String, Vec<String>)> = f.tparams.iter().map(|t| (t.name.clone(), t.bounds.clone())).collect();
        let mut fix = Fix { bounds: &bounds, enums: &enums_ref, traits: &traits_ref };
        walk_block(&mut f.body, &mut fix);
    }
}

/// A `dyn Trait` after `mono` lowered it to the enum `Trait$dyn` (the trait declarations are normalised again on the lowered
/// program, so the read default of G1 must see it as a `dyn` there too).
fn lowered_dyn(t: &Ty) -> bool {
    matches!(t, Ty::Named(n, a) if a.is_empty() && n.ends_with("$dyn"))
}

/// The D3 normaliser, run before any check: rewrites every parameter of every function and registry into the internal
/// modes (`borrow`, `unique`, `var`, or plain), so the checker and the backends see the same trees as today. Trait
/// declarations keep their surface form (R-TRT-8 compares normalised copies, see `check_traits`). Every error is returned.
fn has_fn_type(t: &Type) -> bool {
    t.name == "fn" || t.args.iter().any(has_fn_type)
}

fn norm_ty_fns(ck: &mut Ck, t: &Type, read_default: bool, tparams: &[String], fn_name: &str, line: usize) -> Result<Type, Vec<String>> {
    if t.name == "fn" && !t.args.is_empty() {
        let n = t.args.len() - 1;
        let mut new_args = Vec::with_capacity(t.args.len());
        for (i, pty) in t.args[..n].iter().enumerate() {
            let norm_inner = norm_ty_fns(ck, pty, read_default, tparams, fn_name, line)?;
            let syn = Param { name: format!("#fn{}", i), ty: norm_inner, read: false };
            let normed = norm_param(ck, &syn, read_default, tparams, fn_name, line, None)?;
            new_args.push(normed.ty);
        }
        let ret = norm_ty_fns(ck, &t.args[n], read_default, tparams, fn_name, line)?;
        new_args.push(ret);
        return Ok(Type { name: t.name.clone(), args: new_args, source: t.source.clone(), region: t.region.clone() });
    }
    if t.args.is_empty() {
        return Ok(t.clone());
    }
    let mut new_args = Vec::with_capacity(t.args.len());
    for a in &t.args {
        new_args.push(norm_ty_fns(ck, a, read_default, tparams, fn_name, line)?);
    }
    Ok(Type { name: t.name.clone(), args: new_args, source: t.source.clone(), region: t.region.clone() })
}

pub fn normalise_modes(prog: &mut Program) -> Result<(), Vec<String>> {
    let needed = prog.fns.iter().any(|f| f.read_default || f.params.iter().any(|p| p.ty.name == "own" || has_fn_type(&p.ty)) || f.ret.as_ref().is_some_and(has_fn_type))
        || prog.registries.iter().any(|r| r.read_default || r.params.iter().any(|t| t.name == "own" || has_fn_type(t)) || has_fn_type(&r.ret))
        || prog.structs.iter().any(|s| s.fields.iter().any(|(_, t)| has_fn_type(t)))
        || prog.enums.iter().any(|e| e.variants.iter().any(|(_, ts)| ts.iter().any(has_fn_type)));
    if !needed {
        return Ok(());
    }
    let mut ck = build_decl_ck(&*prog, &BTreeMap::new(), None);
    let mut errs = Vec::new();
    let mut fn_params = Vec::with_capacity(prog.fns.len());
    let mut fn_rets = Vec::with_capacity(prog.fns.len());
    for f in &prog.fns {
        let tparams: Vec<String> = f.tparams.iter().map(|t| t.name.clone()).collect();
        let mut ps = Vec::with_capacity(f.params.len());
        for p in &f.params {
            let mut q_pre = p.clone();
            if has_fn_type(&q_pre.ty) {
                match norm_ty_fns(&mut ck, &q_pre.ty, f.read_default, &tparams, &f.name, f.line) {
                    Ok(nt) => q_pre.ty = nt,
                    Err(e) => errs.extend(e),
                }
            }
            match norm_param(&mut ck, &q_pre, f.read_default, &tparams, &f.name, f.line, decl_ret_src(&f.ret).as_deref()) {
                Ok(q) => ps.push(q),
                Err(e) => {
                    errs.extend(e);
                    ps.push(q_pre);
                }
            }
        }
        let ret = match &f.ret {
            Some(r) if has_fn_type(r) => match norm_ty_fns(&mut ck, r, f.read_default, &tparams, &f.name, f.line) {
                Ok(nr) => Some(nr),
                Err(e) => {
                    errs.extend(e);
                    Some(r.clone())
                }
            },
            other => other.clone(),
        };
        fn_params.push(ps);
        fn_rets.push(ret);
    }
    let mut reg_params = Vec::with_capacity(prog.registries.len());
    for r in &prog.registries {
        let mut ps = Vec::with_capacity(r.params.len());
        for (i, t) in r.params.iter().enumerate() {
            let p = Param { name: format!("#{}", i + 1), ty: t.clone(), read: false };
            match norm_param(&mut ck, &p, r.read_default, &[], &r.name, r.line, None) {
                Ok(q) => ps.push(q.ty),
                Err(e) => {
                    errs.extend(e);
                    ps.push(t.clone());
                }
            }
        }
        reg_params.push(ps);
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    for ((f, ps), r) in prog.fns.iter_mut().zip(fn_params).zip(fn_rets) {
        f.params = ps;
        f.ret = r;
    }
    for (r, ps) in prog.registries.iter_mut().zip(reg_params) {
        r.params = ps;
    }
    Ok(())
}

/// Lane 119 (`fix --modes`): the kinds `norm_param` decides by, on the declarations of one program.
pub(crate) struct Kinds {
    ck: Ck,
}

impl Kinds {
    pub(crate) fn new(prog: &Program) -> Kinds {
        Kinds { ck: build_decl_ck(prog, &BTreeMap::new(), None) }
    }

    /// `conv` on `t` as `norm_param` runs it (the function's type parameters in scope). `None` when it reports an error,
    /// which is dropped.
    fn converted(&mut self, t: &crate::parser::Type, tparams: &[String], line: usize) -> Option<Ty> {
        let saved = std::mem::replace(&mut self.ck.tparams_in_scope, tparams.to_vec());
        let n = self.ck.errs.len();
        self.ck.reported.clear();
        let ty = self.ck.conv(t, true, line);
        let failed = self.ck.errs.len() > n;
        self.ck.errs.truncate(n);
        self.ck.tparams_in_scope = saved;
        (!failed).then_some(ty)
    }

    /// Some(true): unique-kind (`unique_kind`); Some(false): counted; None: unresolved (an error from `conv`, or
    /// `unsolved_ty`), exactly as `norm_param` decides. `tparams` are in scope as in `norm_param`.
    pub(crate) fn unique_kind(&mut self, t: &crate::parser::Type, tparams: &[String], line: usize) -> Option<bool> {
        let ty = self.converted(t, tparams, line)?;
        if unsolved_ty(&self.ck, &ty) {
            return None;
        }
        Some(unique_kind(&self.ck, &ty))
    }

    /// The converted type is already `unique` (`Ty::Unique`), so `unique T` and `T` are the same type.
    pub(crate) fn is_unique_ty(&mut self, t: &crate::parser::Type, tparams: &[String], line: usize) -> bool {
        matches!(self.converted(t, tparams, line), Some(Ty::Unique(_)))
    }
}

/// Lane 119 (`fix --modes`): the mode and the converted type of one written type, as `internal_view` keys them.
fn view_type(ck: &mut Ck, t: &crate::parser::Type, tparams: &[String], line: usize) -> (String, String) {
    let mode = match t.name.as_str() {
        m @ ("borrow" | "unique" | "var") => m.to_string(),
        _ => String::new(),
    };
    // `conv` has no arm for `var` (R-VAR-3): the argument is the type.
    let inner = if t.name == "var" && t.args.len() == 1 { &t.args[0] } else { t };
    let saved = std::mem::replace(&mut ck.tparams_in_scope, tparams.to_vec());
    let n = ck.errs.len();
    ck.reported.clear();
    let ty = if t.name == "var" && t.args.len() == 1 && inner.name == "Slice" && !inner.args.is_empty() {
        ck.conv_typed_slice(inner, line, false)
    } else {
        ck.conv(inner, true, line)
    };
    ck.errs.truncate(n);
    ck.tparams_in_scope = saved;
    (mode, format!("{:?}", ty))
}

/// Lane 119 (`fix --modes`): every parameter and return type of a program in its internal form, keyed by position, to
/// compare a program with its rewrite. Runs `normalise_modes` on a clone. `counted_dyn` holds the trait names the text
/// writes as a counted `dyn` (`fix_modes::counted_dyn_of`): a trait with such a `dyn` gets its `dyn counted` entry even
/// when every implementor is unique-kind. Each entry: (key, mode, ty) where
///   key  = "fn <FnDef name> @<line> #<i> <param name>" | "fn <name> @<line> ret"
///        | "trait <T> <method> @<line> for <Type> #<i> <param name>" (each implementor of T, via `normalised_decl`)
///        | "trait <T> <method> @<line> dyn counted" and "... dyn unique" (the receiver mode through `dyn`, `trait_recv_mode`;
///          the counted one when an implementor of the trait is counted or `counted_dyn` names the trait, the unique one
///          when an implementor is unique-kind: lane 119, C-b)
///        | "registry <name> @<line> #<i>" | "registry <name> @<line> ret"
///   mode = "borrow" | "unique" | "var" | "" (plain): the normalised type's name for a parameter; "" for a return; for
///          the `dyn` entries the mode is `trait_recv_mode` of the receiver and ty is ""
///   ty   = `format!("{:?}", conv(type))`, the mode wrapper included (`borrow T` is `Ty::Borrow`, `unique T` is
///          `Ty::Unique`, `own T` is `T`); a `var` wrapper converts its argument.
/// Lines are those of `prog` as given: a rewrite with the marker line inserted has every line one further down.
/// Errors: the `normalise_modes` errors.
pub(crate) fn internal_view(prog: &Program, counted_dyn: &HashSet<String>) -> Result<Vec<(String, String, String)>, Vec<String>> {
    let mut norm = prog.clone();
    normalise_modes(&mut norm)?;
    let mut kinds = Kinds { ck: build_decl_ck(&norm, &BTreeMap::new(), None) };
    let mut out = Vec::new();
    for f in &norm.fns {
        let tparams: Vec<String> = f.tparams.iter().map(|t| t.name.clone()).collect();
        for (i, p) in f.params.iter().enumerate() {
            let (mode, ty) = view_type(&mut kinds.ck, &p.ty, &tparams, f.line);
            out.push((format!("fn {} @{} #{} {}", f.name, f.line, i + 1, p.name), mode, ty));
        }
        if let Some(r) = &f.ret {
            let (_, ty) = view_type(&mut kinds.ck, r, &tparams, f.line);
            out.push((format!("fn {} @{} ret", f.name, f.line), String::new(), ty));
        }
    }
    for t in &norm.traits {
        for m in &t.methods {
            let tparams: Vec<String> = m.tparams.iter().map(|x| x.name.clone()).collect();
            for ti in norm.trait_impls.iter().filter(|ti| ti.trait_name == t.name) {
                // An implementor that does not normalise keeps its key with the mode `error`, so the keys of both views line up.
                let Some(d) = kinds.ck.normalised_decl(m, &ti.type_name) else {
                    out.push((format!("trait {} {} @{} for {} error", t.name, m.name, m.line, ti.type_name), "error".to_string(), String::new()));
                    continue;
                };
                for (i, p) in d.params.iter().enumerate() {
                    let (mode, ty) = view_type(&mut kinds.ck, &p.ty, &tparams, m.line);
                    out.push((format!("trait {} {} @{} for {} #{} {}", t.name, m.name, m.line, ti.type_name, i + 1, p.name), mode, ty));
                }
            }
            // Lane 119 (C-b): a `dyn` entry exists only for a kind that some implementor of the trait has, decided by
            // `Kinds::unique_kind` on the implementor's named type. A `dyn` of a kind no implementor has cannot be made,
            // except that the program writes a counted `dyn` of the trait (`counted_dyn`): a call through it reads the
            // counted receiver mode whatever the implementors are.
            let (mut counted_impl, mut unique_impl) = (false, false);
            for ti in norm.trait_impls.iter().filter(|ti| ti.trait_name == t.name) {
                let named = crate::parser::Type { name: ti.type_name.clone(), args: Vec::new(), source: None, region: None };
                match kinds.unique_kind(&named, &[], m.line) {
                    Some(true) => unique_impl = true,
                    Some(false) => counted_impl = true,
                    None => {}
                }
            }
            let counted_written = counted_dyn.contains(&t.name);
            for (counted, word, present) in [(true, "counted", counted_impl || counted_written), (false, "unique", unique_impl)] {
                if present {
                    out.push((format!("trait {} {} @{} dyn {}", t.name, m.name, m.line, word), trait_recv_mode(m, counted).to_string(), String::new()));
                }
            }
        }
    }
    for r in &norm.registries {
        for (i, t) in r.params.iter().enumerate() {
            let (mode, ty) = view_type(&mut kinds.ck, t, &[], r.line);
            out.push((format!("registry {} @{} #{}", r.name, r.line, i + 1), mode, ty));
        }
        let (_, ty) = view_type(&mut kinds.ck, &r.ret, &[], r.line);
        out.push((format!("registry {} @{} ret", r.name, r.line), String::new(), ty));
    }
    Ok(out)
}

/// `Self` replaced by the implementing type.
fn subst_self(t: &crate::parser::Type, me: &str) -> crate::parser::Type {
    subst_self_with(t, &crate::parser::Type { name: me.to_string(), args: Vec::new(), source: None, region: None })
}

/// `Self` replaced by the type `me` (G6: `dyn Trait`, which is a type with an argument).
fn subst_self_with(t: &crate::parser::Type, me: &crate::parser::Type) -> crate::parser::Type {
    if t.name == "Self" {
        return crate::parser::Type { name: me.name.clone(), args: if t.args.is_empty() { me.args.clone() } else { t.args.clone() }, source: None, region: None };
    }
    crate::parser::Type { name: t.name.clone(), args: t.args.iter().map(|a| subst_self_with(a, me)).collect(), source: t.source.clone(), region: t.region.clone() }
}

/// Two types are the same by name and arguments (borrow sources and arenas are not compared).
fn same_type(a: &crate::parser::Type, b: &crate::parser::Type) -> bool {
    a.name == b.name && a.args.len() == b.args.len() && a.args.iter().zip(&b.args).all(|(x, y)| same_type(x, y))
}

fn norm_name(name: &str) -> String {
    if name == "Str" { "String".to_string() } else { name.to_string() }
}

/// The name a converted type is keyed by (R-RES-3); `None` for types the `Convert` impls cannot name.
fn conv_key(t: &Ty) -> Option<String> {
    match t {
        Ty::Named(n, args) if args.is_empty() => Some(n.clone()),
        Ty::Unique(inner) => conv_key(inner),
        Ty::Str => Some("String".to_string()),
        Ty::Int => Some("Int".to_string()),
        Ty::Float => Some("Float".to_string()),
        Ty::Bool => Some("Bool".to_string()),
        Ty::Width(w) => Some(w.name().to_string()),
        _ => None,
    }
}

fn line_of(msg: &str) -> usize {
    // The first line only: a `help:` line may follow the location.
    msg.lines().next().unwrap_or("").rsplit(" at line ")
        .next()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

fn contains_var(t: &Ty, v: usize) -> bool {
    match t {
        Ty::Var(w) => *w == v,
        Ty::Named(_, args) => args.iter().any(|a| contains_var(a, v)),
        Ty::Result(e, x) => contains_var(e, v) || contains_var(x, v),
        Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Cell(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::At(x, _) => {
            contains_var(x, v)
        }
        Ty::Fn { params, ret, .. } => params.iter().any(|p| contains_var(p, v)) || contains_var(ret, v),
        _ => false,
    }
}

/// The type variables in a zonked type.
fn vars_in(t: &Ty) -> Vec<usize> {
    let mut out = Vec::new();
    fn walk(t: &Ty, out: &mut Vec<usize>) {
        match t {
            Ty::Var(v) => out.push(*v),
            Ty::Named(_, args) => args.iter().for_each(|a| walk(a, out)),
            Ty::Result(e, x) => {
                walk(e, out);
                walk(x, out);
            }
            Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Cell(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::At(x, _) => walk(x, out),
            Ty::Fn { params, ret, .. } => {
                params.iter().for_each(|p| walk(p, out));
                walk(ret, out);
            }
            _ => {}
        }
    }
    walk(t, &mut out);
    out
}

/// `t` with every region removed: the type a `borrow` or `var` parameter, or a copy of a type that holds no arena memory,
/// sees (R-REG-3). Takes a zonked type.
fn erase(t: &Ty) -> Ty {
    let b = |x: &Ty| Box::new(erase(x));
    match t {
        Ty::At(x, _) => erase(x),
        Ty::Named(n, args) => Ty::Named(n.clone(), args.iter().map(erase).collect()),
        Ty::Result(e, x) => Ty::Result(b(e), b(x)),
        Ty::Option(x) => Ty::Option(b(x)),
        Ty::Vec(x) => Ty::Vec(b(x)),
        Ty::Slice(x) => Ty::Slice(b(x)),
        Ty::Channel(x) => Ty::Channel(b(x)),
        Ty::Cell(x) => Ty::Cell(b(x)),
        Ty::Unique(x) => Ty::Unique(b(x)),
        Ty::Borrow(x) => Ty::Borrow(b(x)),
        Ty::Sender(x) => Ty::Sender(b(x)),
        Ty::Receiver(x) => Ty::Receiver(b(x)),
        Ty::Handle(x) => Ty::Handle(b(x)),
        Ty::Fn { params, param_vars, ret, effects } => Ty::Fn {
            params: params.iter().map(erase).collect(),
            param_vars: param_vars.clone(),
            ret: b(ret),
            effects: effects.clone(),
        },
        other => other.clone(),
    }
}

/// Names of structs and enums reachable from a field type, each with whether the path to it
/// passes through a `Cell` (R-OWN-8).
fn named_refs(t: &Ty, cell: bool, adts: &HashMap<String, AdtDef>, out: &mut Vec<(String, bool)>) {
    match t {
        Ty::Named(n, args) => {
            if adts.contains_key(n) {
                out.push((n.clone(), cell));
            }
            for a in args {
                named_refs(a, cell, adts, out);
            }
        }
        Ty::Cell(x) => named_refs(x, true, adts, out),
        Ty::Result(e, x) => {
            named_refs(e, cell, adts, out);
            named_refs(x, cell, adts, out);
        }
        Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) => {
            named_refs(x, cell, adts, out)
        }
        _ => {}
    }
}

impl Ck {
    fn new() -> Ck {
        Ck {
            foreign_types: ForeignTypes::default(),
            errs: Vec::new(),
            notes: Vec::new(),
            subst: Vec::new(),
            sigs: HashMap::new(),
            vars: Vec::new(),
            moved: HashMap::new(),
            move_log: Vec::new(),
            open_moved: HashMap::new(),
            open_move_uses: Vec::new(),
            late_open_move_uses: Vec::new(),
            open_loop_moves: Vec::new(),
            late_open_loop_moves: Vec::new(),
            next_id: 0,
            arenas: Vec::new(),
            var_scope: Vec::new(),
            reg_clash: None,
            cur_fn: String::new(),
            cur_is_method: false,
            cur_ret: Ty::Unit,
            cur_ret_src: None,
            cur_is_result: false,
            int_vars: HashSet::new(),
            no_float: HashSet::new(),
            pending: Vec::new(),
            int_only: Vec::new(),
            open_vars: Vec::new(),
            widths: Vec::new(),
            error_impls: HashSet::new(),
            error_impl_names: HashSet::new(),
            adts: HashMap::new(),
            variants: HashMap::new(),
            converts: HashMap::new(),
            trait_decls: HashMap::new(),
            trait_impls: HashSet::new(),
            tparams_in_scope: Vec::new(),
            tbounds: Vec::new(),
            trait_fns: HashMap::new(),
            sealed: HashSet::new(),
            pkg_facts: PkgFacts::default(),
            read_registries: HashSet::new(),
            reported: HashSet::new(),
            pending_insts: Vec::new(),
            pending_spawn_insts: Vec::new(),
            pending_converts: Vec::new(),
            cur_fn_needs_converts: Vec::new(),
            pending_send_fn_args: Vec::new(),
            wrapper_sites: Vec::new(),
            late_wrapper_sites: Vec::new(),
            vec_sites: Vec::new(),
            late_vec_sites: Vec::new(),
            eq_param_sites: Vec::new(),
            join_sites: Vec::new(),
            nested_sites: Vec::new(),
            late_nested_sites: Vec::new(),
            late_join_sites: Vec::new(),
            bcast_sites: Vec::new(),
            late_bcast_sites: Vec::new(),
            cur_inst: None,
            try_stack: Vec::new(),
            try_scope: Vec::new(),
            leak_reported: HashSet::new(),
            root_reported: HashSet::new(),
            reads: Vec::new(),
            changes: Vec::new(),
            set_by: HashMap::new(),
            cell_set_reported: HashSet::new(),
            view_lent: Vec::new(),
            scrut_owned: false,
            scrut_e0109: false,
            e0109_types: HashSet::new(),
            poisoned_e0118_vars: HashSet::new(),
            fn_e0118_errs: Vec::new(),
            narrow_pos: false,
            cell_setters: HashSet::new(),
            cell_set_params: HashMap::new(),
            param_sets: Vec::new(),
            tick: 0,
            temps: Vec::new(),
            suspending: HashSet::new(),
            fn_first_id: 0,
            fn_first_subst: 0,
            hold: 0,
            lift: 0,
            held: Vec::new(),
            last_use: HashMap::new(),
            live_in: None,
            arms: Rc::new(Vec::new()),
            branches: 0,
            fn_effects: HashMap::new(),
            non_escaping_params: HashSet::new(),
            spawned_fn_params: HashSet::new(),
            in_non_escaping_arg: false,
            expected_fn: None,
            capture_stack: Vec::new(),
            last_lambda_var_caps: Vec::new(),
            pending_lambdas: Vec::new(),
            capture_records: Vec::new(),
            tmp_lam_caps: HashMap::new(),
            eff_vars_in_scope: HashSet::new(),
            in_iter_stub: false,
            in_flat_map_cb: false,
            iter_bound_sites: Vec::new(),
            iter_vec_elem_sites: Vec::new(),
            iter_err_sites: Vec::new(),
            iter_ctx_err_sites: Vec::new(),
            for_srcs: HashMap::new(),
            statics: HashMap::new(),
            idempotent: HashSet::new(),
            field_group: HashMap::new(),
            next_group: 0,
            regions: Vec::new(),
            loops: Vec::new(),
            moved_to_arg: HashSet::new(),
            temp_facts: TempFacts::default(),
            temp_aliasing: Vec::new(),
            temp_copies: Vec::new(),
            lend_arg: false,
            take_at: None,
            loop_moves: Vec::new(),
            e0114_reported: HashSet::new(),
            try_moves: Vec::new(),
            try_open_moves: Vec::new(),
            withs: Vec::new(),
        }
    }

    fn err(&mut self, line: usize, code: Option<&str>, msg: String) {
        let text = match code {
            Some(c) => format!("error[{}]: {} at line {}", c, msg, line),
            None => format!("error: {} at line {}", msg, line),
        };
        self.errs.push(text);
    }

    /// Like `err`, with a one-line suggested fix on the next line (`help: ...`, DECISIONS.md 46.3c).
    fn err_help(&mut self, line: usize, code: &str, msg: String, help: &str) {
        self.errs.push(format!("error[{}]: {} at line {}\nhelp: {}", code, msg, line, help));
    }

    // ----- unification -----

    fn fresh(&mut self) -> Ty {
        self.subst.push(None);
        self.var_scope.push(self.regions.last().copied());
        Ty::Var(self.subst.len() - 1)
    }

    /// A type variable for an integer literal: it becomes `Int` or a fixed width, never another type.
    fn fresh_int(&mut self) -> Ty {
        let t = self.fresh();
        if let Ty::Var(v) = t {
            self.int_vars.insert(v);
        }
        t
    }

    /// A name bound without a type (`let n = 3`) is a whole number from then on: a later `n + 2.5` is an error, and
    /// `n / 2` cannot turn into a Float division because of code elsewhere (the literal `3` alone may still be a
    /// `Float` where the context says so: `let x: Float = 3`).
    fn commit_whole(&mut self, t: &Ty) {
        if let Ty::Var(v) = self.resolve(t) {
            if self.int_vars.contains(&v) {
                self.no_float.insert(v);
            }
        }
    }

    /// One step of the evaluation order (E0118 liveness). The tests record every step to compare pass 1 with pass 2.
    fn bump_tick(&mut self) {
        self.tick += 1;
        #[cfg(test)]
        TICK_TRACE.with(|t| t.borrow_mut().push((self.cur_fn.clone(), self.tick, self.arms.to_vec())));
    }

    /// Bind a variable, refusing a non-integer type for an integer-kinded variable.
    fn bind_var(&mut self, v: usize, t: &Ty) -> bool {
        // A number literal is an `Int`, a fixed width, or a `Float` (`7.0 / 2` is `3.5`); never another type.
        if self.int_vars.contains(&v) && !matches!(t, Ty::Int | Ty::Float | Ty::Width(_)) {
            return false;
        }
        if matches!(t, Ty::Float) && self.no_float.contains(&v) {
            return false;
        }
        self.bind(v, t)
    }

    fn resolve(&self, t: &Ty) -> Ty {
        let mut cur = t.clone();
        while let Ty::Var(v) = cur {
            match self.subst[v].clone() {
                Some(b) => cur = b,
                None => break,
            }
        }
        cur
    }

    fn resolve_compress(&mut self, t: &Ty) -> Ty {
        let Ty::Var(mut cur) = t.clone() else {
            return t.clone();
        };
        let mut path: Vec<usize> = Vec::new();
        while let Some(next) = &self.subst[cur] {
            if let Ty::Var(w) = next {
                path.push(cur);
                cur = *w;
            } else {
                let root = next.clone();
                for v in path {
                    self.subst[v] = Some(root.clone());
                }
                return root;
            }
        }
        let root = Ty::Var(cur);
        if path.len() > 1 {
            for v in &path[..path.len() - 1] {
                self.subst[*v] = Some(root.clone());
            }
        }
        root
    }

    fn zonk(&self, t: &Ty) -> Ty {
        match self.resolve(t) {
            Ty::Named(n, args) => Ty::Named(n, args.iter().map(|a| self.zonk(a)).collect()),
            Ty::Result(e, x) => Ty::Result(Box::new(self.zonk(&e)), Box::new(self.zonk(&x))),
            Ty::Option(x) => Ty::Option(Box::new(self.zonk(&x))),
            Ty::Vec(x) => Ty::Vec(Box::new(self.zonk(&x))),
            Ty::Slice(x) => Ty::Slice(Box::new(self.zonk(&x))),
            Ty::Channel(x) => Ty::Channel(Box::new(self.zonk(&x))),
            Ty::Cell(x) => Ty::Cell(Box::new(self.zonk(&x))),
            Ty::Unique(x) => Ty::Unique(Box::new(self.zonk(&x))),
            Ty::Borrow(x) => Ty::Borrow(Box::new(self.zonk(&x))),
            Ty::Sender(x) => Ty::Sender(Box::new(self.zonk(&x))),
            Ty::Receiver(x) => Ty::Receiver(Box::new(self.zonk(&x))),
            Ty::Handle(x) => Ty::Handle(Box::new(self.zonk(&x))),
            Ty::At(x, r) => Ty::At(Box::new(self.zonk(&x)), r),
            Ty::Fn { params, param_vars, ret, effects } => Ty::Fn {
                params: params.iter().map(|p| self.zonk(p)).collect(),
                param_vars,
                ret: Box::new(self.zonk(&ret)),
                effects,
            },
            other => other,
        }
    }

    // ----- regions (R-REG-1 to R-REG-4, lane 112) -----

    /// The type with its top region removed, and that region: what a shape test (is it Bytes, which struct) looks at.
    fn leaf(&self, t: &Ty) -> (Ty, Option<usize>) {
        match self.resolve(t) {
            Ty::At(x, r) => (self.resolve(&x), Some(r)),
            other => (other, None),
        }
    }

    fn base(&self, t: &Ty) -> Ty {
        self.leaf(t).0
    }

    /// The regions a type mentions anywhere inside, outermost first.
    fn regions_in(&self, t: &Ty) -> Vec<usize> {
        fn walk(t: &Ty, out: &mut Vec<usize>) {
            match t {
                Ty::At(x, r) => {
                    if !out.contains(r) {
                        out.push(*r);
                    }
                    walk(x, out);
                }
                Ty::Named(_, args) => args.iter().for_each(|a| walk(a, out)),
                Ty::Result(e, x) => {
                    walk(e, out);
                    walk(x, out);
                }
                Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Cell(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) => walk(x, out),
                Ty::Fn { params, ret, .. } => {
                    params.iter().for_each(|p| walk(p, out));
                    walk(ret, out);
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(&self.zonk(t), &mut out);
        out.sort_unstable();
        out
    }

    /// The innermost region a type mentions: blocks are numbered in the order they open, so an inner block has the larger index.
    fn arena_in(&self, t: &Ty) -> Option<usize> {
        self.regions_in(t).last().copied()
    }

    fn arena_name(&self, r: usize) -> String {
        self.arenas[r].0.clone()
    }

    /// Whether code in `scope` (the innermost open block, or none) may hold a value of region `r`: `r` is that block or encloses it.
    fn sees(&self, scope: Option<usize>, r: usize) -> bool {
        let mut cur = scope;
        while let Some(x) = cur {
            if x == r {
                return true;
            }
            cur = self.arenas[x].1;
        }
        false
    }

    /// The innermost block that encloses both scopes.
    fn common_scope(&self, a: Option<usize>, b: Option<usize>) -> Option<usize> {
        let mut cur = a;
        while let Some(x) = cur {
            if b.is_some() && self.sees(b, x) {
                return Some(x);
            }
            cur = self.arenas[x].1;
        }
        None
    }

    /// `t` as a value of region `r`: the region goes on each leaf that can hold a pointer or a unique value (a Bytes buffer, a
    /// struct or enum with one, a `dyn`, a channel end), through `unique`, `borrow`, `Cell`, `Result`, `Option` and `Vec`. With `force`, on every
    /// struct or enum leaf (a value allocated with `new_in`, or a holder field). A leaf already in a region keeps it.
    fn put_region(&self, t: &Ty, r: usize, force: bool) -> Ty {
        let t = self.zonk(t);
        self.put_in(&t, r, force)
    }

    fn put_in(&self, t: &Ty, r: usize, force: bool) -> Ty {
        let b = |x: &Ty| Box::new(self.put_in(x, r, force));
        match t {
            Ty::Unique(x) => Ty::Unique(b(x)),
            Ty::Borrow(x) => Ty::Borrow(b(x)),
            Ty::Cell(x) => Ty::Cell(b(x)),
            Ty::Option(x) => Ty::Option(b(x)),
            Ty::Vec(x) => Ty::Vec(b(x)),
            Ty::Slice(x) => Ty::Slice(b(x)),
            Ty::Result(e, x) => Ty::Result(b(e), b(x)),
            Ty::At(..) | Ty::Int | Ty::Float | Ty::Width(_) | Ty::Bool | Ty::Str | Ty::Unit | Ty::Never => t.clone(),
            // A holder is any type for which `holds_unique` is true (a unique type holds a buffer), or one that can hold a pointer.
            _ if (force && matches!(t, Ty::Named(..))) || self.holds_pointer(t) || self.holds_unique(t) => Ty::At(Box::new(t.clone()), r),
            _ => t.clone(),
        }
    }

    /// The regions of the value type `vt` moved onto the written type `at` of a `let` or `var` (`let b: Bytes = bytes_new_in(a, 8)`
    /// binds `Bytes@a`). Both zonked. When the shapes differ the value's own type is kept, so no region is lost.
    fn transfer(&self, at: &Ty, vt: &Ty) -> Ty {
        let out = self.transfer_in(at, vt);
        let have = self.regions_in(&out);
        if self.regions_in(vt).iter().all(|r| have.contains(r)) {
            out
        } else {
            vt.clone()
        }
    }

    fn transfer_in(&self, at: &Ty, vt: &Ty) -> Ty {
        let peel = |v: &Ty| match v {
            Ty::Unique(y) | Ty::Borrow(y) => (**y).clone(),
            o => o.clone(),
        };
        let bx = |a: &Ty, v: &Ty| Box::new(self.transfer_in(a, v));
        match (at, vt) {
            (Ty::Unique(a), v) => Ty::Unique(bx(a, &peel(v))),
            (Ty::Borrow(a), v) => Ty::Borrow(bx(a, &peel(v))),
            (Ty::Cell(a), Ty::Cell(y)) => Ty::Cell(bx(a, y)),
            (Ty::Option(a), Ty::Option(y)) => Ty::Option(bx(a, y)),
            (Ty::Vec(a), Ty::Vec(y)) => Ty::Vec(bx(a, y)),
            (Ty::Slice(a), Ty::Slice(y)) => Ty::Slice(bx(a, y)),
            (Ty::Result(a, b), Ty::Result(e, x)) => Ty::Result(bx(a, e), bx(b, x)),
            (Ty::At(..), _) => at.clone(),
            (_, Ty::At(_, r)) => Ty::At(Box::new(at.clone()), *r),
            _ => at.clone(),
        }
    }

    /// The types of the branches of an `if` or `match`, each typed in the innermost region they mention (R-REG-4: a value of an
    /// outer region, or of none, may be used as one of an inner region, which it outlives). Not inside a `Cell`, which is
    /// invariant. When the regions are not nested the types are returned as they are, and `unify` rejects them.
    fn join_regions(&self, tys: &[Ty]) -> Vec<Ty> {
        let zs: Vec<Ty> = tys.iter().map(|t| self.zonk(t)).collect();
        let mut all: Vec<usize> = zs.iter().flat_map(|t| self.regions_in(t)).collect();
        all.sort_unstable();
        all.dedup();
        let Some(&inner) = all.last() else { return tys.to_vec() };
        if !all.iter().all(|r| self.sees(Some(inner), *r)) {
            return tys.to_vec();
        }
        // A pointer-free counted type holds no region data, so `put_in` leaves it without a region; where a sibling branch
        // has the same type in a region at the same position, it takes the inner region too, and the branches unify
        // (B-812, D1). `sibs` are the types at this position in the other branches.
        fn widen(ck: &Ck, t: &Ty, inner: usize, sibs: &[&Ty]) -> Ty {
            fn kids<'a>(sibs: &[&'a Ty], pick: impl Fn(&'a Ty) -> Option<&'a Ty>) -> Vec<&'a Ty> {
                sibs.iter().filter_map(|s| pick(s)).collect()
            }
            macro_rules! one {
                ($v:ident, $x:expr) => {
                    Ty::$v(Box::new(widen(ck, $x, inner, &kids(sibs, |s| if let Ty::$v(y) = s { Some(&**y) } else { None }))))
                };
            }
            match t {
                Ty::At(x, _) => Ty::At(Box::new((**x).clone()), inner),
                Ty::Unique(x) => one!(Unique, x),
                Ty::Borrow(x) => one!(Borrow, x),
                Ty::Option(x) => one!(Option, x),
                Ty::Vec(x) => one!(Vec, x),
                Ty::Slice(x) => one!(Slice, x),
                Ty::Result(e, x) => Ty::Result(
                    Box::new(widen(ck, e, inner, &kids(sibs, |s| if let Ty::Result(a, _) = s { Some(&**a) } else { None }))),
                    Box::new(widen(ck, x, inner, &kids(sibs, |s| if let Ty::Result(_, b) = s { Some(&**b) } else { None }))),
                ),
                Ty::Cell(_) | Ty::Var(_) => t.clone(),
                Ty::Named(..) if sibs.iter().any(|s| matches!(s, Ty::At(y, _) if **y == *t)) => Ty::At(Box::new(t.clone()), inner),
                other => ck.put_in(other, inner, false),
            }
        }
        zs.iter()
            .enumerate()
            .map(|(i, t)| {
                let sibs: Vec<&Ty> = zs.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, z)| z).collect();
                widen(self, t, inner, &sibs)
            })
            .collect()
    }

    fn bind(&mut self, v: usize, t: &Ty) -> bool {
        if let Ty::Var(w) = t {
            if *w == v {
                return true;
            }
        }
        let z = self.zonk(t);
        if contains_var(&z, v) {
            return false;
        }
        // R-REG-2, the level check: a variable made outside an arena block never takes a type that mentions its region.
        let scope = self.var_scope[v];
        if let Some(r) = self.regions_in(&z).into_iter().find(|r| !self.sees(scope, *r)) {
            self.reg_clash = Some(r);
            return false;
        }
        for w in vars_in(&z) {
            self.var_scope[w] = self.common_scope(self.var_scope[w], scope);
        }
        self.subst[v] = Some(t.clone());
        true
    }

    fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let a = self.resolve_compress(a);
        let b = self.resolve_compress(b);
        match (&a, &b) {
            (Ty::Never, _) | (_, Ty::Never) => true,
            (Ty::Var(x), Ty::Var(y)) if x == y => true,
            (Ty::Var(x), Ty::Var(y)) => {
                if self.no_float.contains(x) || self.no_float.contains(y) {
                    self.no_float.insert(*x);
                    self.no_float.insert(*y);
                }
                // The root keeps the outer of the two scopes (R-REG-2).
                let scope = self.common_scope(self.var_scope[*x], self.var_scope[*y]);
                self.var_scope[*x] = scope;
                self.var_scope[*y] = scope;
                // Bind the non-integer variable to the integer one, so the root keeps the mark.
                if self.int_vars.contains(x) && !self.int_vars.contains(y) {
                    self.subst[*y] = Some(a.clone());
                } else {
                    self.subst[*x] = Some(b.clone());
                }
                true
            }
            (Ty::Var(x), _) => self.bind_var(*x, &b),
            (_, Ty::Var(y)) => self.bind_var(*y, &a),
            (Ty::Int, Ty::Int) | (Ty::Float, Ty::Float) | (Ty::Bool, Ty::Bool) | (Ty::Str, Ty::Str) | (Ty::Unit, Ty::Unit) => true,
            (Ty::Width(x), Ty::Width(y)) => x == y,
            (Ty::Param(x), Ty::Param(y)) => x == y,
            (Ty::Dyn(x), Ty::Dyn(y)) => x == y,
            (Ty::Result(e1, t1), Ty::Result(e2, t2)) => {
                let x = self.unify(e1, e2);
                let y = self.unify(t1, t2);
                x && y
            }
            (Ty::Option(x), Ty::Option(y))
            | (Ty::Vec(x), Ty::Vec(y))
            | (Ty::Slice(x), Ty::Slice(y))
            | (Ty::Channel(x), Ty::Channel(y))
            | (Ty::Cell(x), Ty::Cell(y))
            | (Ty::Unique(x), Ty::Unique(y))
            | (Ty::Borrow(x), Ty::Borrow(y))
            | (Ty::Sender(x), Ty::Sender(y))
            | (Ty::Receiver(x), Ty::Receiver(y))
            | (Ty::Handle(x), Ty::Handle(y)) => self.unify(x, y),
            (
                Ty::Fn { params: p1, param_vars: pv1, ret: r1, .. },
                Ty::Fn { params: p2, param_vars: pv2, ret: r2, .. },
            ) => {
                if p1.len() != p2.len() || pv1 != pv2 {
                    return false;
                }
                let mut ok = true;
                for (x, y) in p1.iter().zip(p2.iter()) {
                    ok &= self.unify(x, y);
                }
                ok &= self.unify(r1, r2);
                ok
            }
            // R-REG-1, R-REG-2: a region is part of the type; `T@a` and `T@b` are different types, and so are `T@a` and `T`.
            (Ty::At(x, r), Ty::At(y, s)) if r == s => self.unify(x, y),
            (Ty::At(_, r), _) | (_, Ty::At(_, r)) => {
                self.reg_clash = Some(*r);
                false
            }
            (Ty::Named(n1, a1), Ty::Named(n2, a2)) => {
                if n1 != n2 || a1.len() != a2.len() {
                    return false;
                }
                let mut ok = true;
                for (x, y) in a1.iter().zip(a2.iter()) {
                    ok &= self.unify(x, y);
                }
                ok
            }
            _ => false,
        }
    }

    fn unify_or_err(&mut self, a: &Ty, b: &Ty, line: usize) {
        self.unify_or_mismatch(a, b, line, false);
    }

    fn unify_or_mismatch(&mut self, a: &Ty, b: &Ty, line: usize, allow_param_mismatch: bool) {
        self.reg_clash = None;
        if !self.unify(a, b) {
            if let Some(r) = self.reg_clash.take() {
                let name = self.arenas[r].0.clone();
                self.err_help(line, "E0202", format!("a value of arena `{}` is used where its arena is not in its type: an outer value, a result or a type argument (R-REG-2)", name), ARENA_REWRITES);
                return;
            }
            // The two types without their `unique` and `borrow` modes (a layer 0 to 3 reader has no such words), unless
            // the modes are the only difference.
            let (pe, pf) = (self.show_plain(b), self.show_plain(a));
            let (te, tf) = if pe == pf { (self.show(b), self.show(a)) } else { (pe, pf) };
            let msg = format!("type mismatch: expected {}, found {} (R-TYP-1)", te, tf);
            let te_help = te.clone();
            let (ra, rb) = (self.resolve(a), self.resolve(b));
            if !allow_param_mismatch {
                if let Some(p) = [&ra, &rb].iter().find_map(|t| if let Ty::Param(p) = t { Some(p.clone()) } else { None }) {
                    self.param_operation(&p, line);
                    return;
                }
            }
            let number = |t: &Ty| matches!(t, Ty::Int | Ty::Width(_)) || matches!(t, Ty::Var(v) if self.int_vars.contains(v));
            if (ra == Ty::Float && number(&rb)) || (rb == Ty::Float && number(&ra)) {
                self.err_help(line, "E1401", msg, "a whole number and a Float do not mix: write `float(n)` to turn a whole number into a Float, or `to_int(x)` to turn a Float into a whole number");
            } else {
                let help = format!("give a value of type {} here, or change what it is used for", te_help);
                self.err_help(line, "E1401", msg, &help);
            }
        }
    }

    /// An operation on a value of type parameter `p` (R-TRT-5): only the methods of its bounds apply. One error per line.
    fn param_operation(&mut self, p: &str, line: usize) {
        let key = format!("at line {}", line);
        if self.errs.iter().any(|e| e.starts_with("error[E0605]") && e.lines().next().unwrap_or("").ends_with(&key)) {
            return;
        }
        self.err_help(line, "E0605", format!("a value of type `{}` takes only the methods of its bounds, not this operation (R-TRT-5)", p), "call a method of a bound of the type parameter instead");
    }

    /// `show` without the `unique` and `borrow` modes.
    fn show_plain(&self, t: &Ty) -> String {
        match self.resolve(t) {
            Ty::Unique(x) | Ty::Borrow(x) => self.show_plain(&x),
            other => self.show(&other),
        }
    }

    /// The type without its `unique`, `borrow` and `@` wrappers, each inner type resolved (a channel behind a mode is still a channel).
    fn without_modes(&self, t: &Ty) -> Ty {
        match self.resolve(t) {
            Ty::Unique(x) | Ty::Borrow(x) | Ty::At(x, _) => self.without_modes(&x),
            other => other,
        }
    }

    fn show(&self, t: &Ty) -> String {
        match self.resolve(t) {
            Ty::Int => "Int".to_string(),
            Ty::Float => "Float".to_string(),
            Ty::Width(w) => w.name().to_string(),
            Ty::Bool => "Bool".to_string(),
            Ty::Str => "String".to_string(),
            Ty::Unit => "Unit".to_string(),
            Ty::Never => "!".to_string(),
            Ty::Var(v) if self.int_vars.contains(&v) => "integer".to_string(),
            Ty::Var(_) => "_".to_string(),
            Ty::Named(n, args) => {
                if args.is_empty() {
                    if let Some(tr) = n.strip_suffix("$dyn") {
                        format!("dyn {}", tr)
                    } else {
                        n
                    }
                } else {
                    let parts: Vec<String> = args.iter().map(|a| self.show(a)).collect();
                    format!("{}[{}]", n, parts.join(", "))
                }
            }
            Ty::Result(e, x) => format!("Result[{}, {}]", self.show(&e), self.show(&x)),
            Ty::Option(x) => format!("Option[{}]", self.show(&x)),
            Ty::Vec(x) => format!("Vec[{}]", self.show(&x)),
            Ty::Slice(x) => format!("Slice[{}]", self.show(&x)),
            Ty::Channel(x) => format!("Channel[{}]", self.show(&x)),
            Ty::Sender(x) => format!("Sender[{}]", self.show(&x)),
            Ty::Receiver(x) => format!("Receiver[{}]", self.show(&x)),
            Ty::Handle(x) => format!("Handle[{}]", self.show(&x)),
            Ty::Cell(x) => format!("Cell[{}]", self.show(&x)),
            Ty::Unique(x) => format!("unique {}", self.show(&x)),
            Ty::Borrow(x) => format!("borrow {}", self.show(&x)),
            Ty::Param(p) => p,
            Ty::Dyn(t) => format!("dyn {}", t),
            Ty::At(x, r) => format!("{}@{}", self.show(&x), self.arenas[r].0),
            Ty::Fn { params, param_vars, ret, effects } => {
                let ps: Vec<String> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        if param_vars.get(i).copied().unwrap_or(false) {
                            format!("var {}", self.show(p))
                        } else {
                            self.show(p)
                        }
                    })
                    .collect();
                let mut out = format!("fn({}): {}", ps.join(", "), self.show(&ret));
                if !effects.is_empty() {
                    out.push_str(" with ");
                    out.push_str(&effects.join(", "));
                }
                out
            }
        }
    }

    /// Whether a type implements `Error`: only by an explicit `impl Error` (R-RES-1). An unresolved
    /// type variable counts as an error, so one unknown type does not cause a second error.
    fn is_error(&self, t: &Ty) -> bool {
        let name = match self.resolve(t) {
            Ty::Var(v) if self.int_vars.contains(&v) => "Int".to_string(),
            Ty::Var(_) | Ty::Never => return true,
            Ty::Unique(x) | Ty::Borrow(x) | Ty::At(x, _) => return self.is_error(&x),
            Ty::Int => "Int".to_string(),
            Ty::Float => "Float".to_string(),
            Ty::Width(w) => w.name().to_string(),
            Ty::Bool => "Bool".to_string(),
            Ty::Unit => "Unit".to_string(),
            Ty::Str => "String".to_string(),
            Ty::Named(n, _) => n,
            Ty::Channel(_) | Ty::Sender(_) | Ty::Receiver(_) | Ty::Handle(_) | Ty::Cell(_) | Ty::Result(..) | Ty::Option(_) | Ty::Vec(_) | Ty::Slice(_) => {
                return false
            }
            // A type parameter is an error type only by a bound that is `Error`, checked on monomorphized instances.
            Ty::Param(p) => return self.tparams_in_scope.iter().any(|n| n == &p) || self.tbounds.iter().any(|(n, _)| n == &p),
            Ty::Dyn(_) | Ty::Fn { .. } => return false,
        };
        self.error_impls.contains(&name)
    }

    // ----- surface types and modes -----

    /// `dyn Trait` (lane 035 S3, R-TRT-9): the trait must be a sealed user trait (E0601), and object-safe (E0606,
    /// R-TRT-6). The mode comes from the wrapper around it (`unique dyn T`), as for any type.
    fn dyn_type(&mut self, tr: &str, line: usize) -> Ty {
        match self.trait_fns.get(tr).cloned() {
            None => self.err_help(
                line,
                "E0601",
                format!("`dyn {}`: `{}` is not a user trait (R-TRT-9)", tr, tr),
                "declare the trait with `sealed trait`, and write `dyn` only for a sealed trait",
            ),
            Some(ms) => {
                // A `dyn` type is converted once per use, so each diagnostic is reported once per line.
                if let Some(why) = object_safety_problem(&ms) {
                    let msg = format!("`dyn {}`: the trait is not object-safe, {} (R-TRT-6)", tr, why);
                    if self.reported.insert(format!("{}@{}", msg, line)) {
                        self.err(line, Some("E0606"), msg);
                    }
                }
                if !self.sealed.contains(tr) && self.reported.insert(format!("unsealed {}@{}", tr, line)) {
                    self.err_help(
                        line,
                        "E0601",
                        format!("`dyn {}`: unsealed dyn not supported yet (R-TRT-9)", tr),
                        "mark the trait `sealed trait`; unsealed traits need vtables (lane 035 S5)",
                    );
                }
            }
        }
        Ty::Dyn(tr.to_string())
    }

    /// Convert a parameterized typed numeric slice `Slice[T]` (Stage F1.5: `Float` or `Int` only).
    fn conv_typed_slice(&mut self, t: &Type, line: usize, report_err: bool) -> Ty {
        if t.args.len() != 1 {
            if report_err {
                self.err_help(
                    line,
                    "E0105",
                    format!("`Slice` takes one element type (`Slice[Float]` or `Slice[Int]`), found {}", t.args.len()),
                    "write `borrow Slice[Float]`, `var Slice[Float]`, `borrow Slice[Int]`, or `var Slice[Int]`",
                );
            }
            for a in &t.args {
                self.conv(a, false, line);
            }
            return slice_ty(self.fresh());
        }
        let elem = self.conv(&t.args[0], false, line);
        if !matches!(self.resolve(&elem), Ty::Float | Ty::Int | Ty::Param(_)) {
            if report_err {
                let shown = self.show(&elem);
                self.err_help(
                    line,
                    "E0105",
                    format!("`Slice[{}]` is not supported: typed slices hold only `Float` or `Int`", shown),
                    "use `borrow Slice[Float]`, `var Slice[Float]`, `borrow Slice[Int]`, or `var Slice[Int]`",
                );
            }
        }
        slice_ty(elem)
    }

    /// Convert a surface type. `top` is false inside a type argument, where `borrow` is R-OWN-5.
    fn conv(&mut self, t: &Type, top: bool, line: usize) -> Ty {
        match t.name.as_str() {
            "fn" if !t.args.is_empty() => {
                let (p_asts, r_ast) = t.args.split_at(t.args.len() - 1);
                let mut params = Vec::with_capacity(p_asts.len());
                let mut param_vars = Vec::with_capacity(p_asts.len());
                for pa in p_asts {
                    if pa.name == "var" {
                        param_vars.push(true);
                        let inner = pa.args.first().cloned().unwrap_or(Type { name: String::new(), args: vec![], source: None, region: None });
                        let pt = if inner.name == "Slice" && !inner.args.is_empty() {
                            self.conv_typed_slice(&inner, line, true)
                        } else {
                            self.conv(&inner, true, line)
                        };
                        if has_fn_ty(&pt) {
                            self.err(line, Some("E0105"), "`var` inside a `fn(...)` type cannot hold a function value".to_string());
                        } else if !self.plain(&pt) && !self.is_bytes_owned(&pt) && !self.owned_record(&pt) {
                            let shown = self.show(&pt);
                            self.err(line, Some("E0111"), format!("`var` parameter in `fn(...)` has type `{}`, which a `var` cannot hold (R-VAR-1)", shown));
                        }
                        params.push(pt);
                    } else {
                        param_vars.push(false);
                        let pt = self.conv(pa, true, line);
                        params.push(pt);
                    }
                }
                let ret = self.conv(&r_ast[0], true, line);
                if matches!(self.resolve(&ret), Ty::Borrow(_)) {
                    self.err(line, Some("E0105"), "a `fn(...)` type cannot return a `borrow`".to_string());
                }
                let effects = crate::parser::fn_type_effects(t);
                Ty::Fn { params, param_vars, ret: Box::new(ret), effects }
            }
            "unique" if t.args.len() == 1 => match self.conv(&t.args[0], false, line) {
                // A resource is already unique (R-OWN-7), so `unique File` is `File`.
                u @ Ty::Unique(_) => u,
                other => Ty::Unique(Box::new(other)),
            },
            // `borrow Slice` is the parameter mode of R-SLC-1: the same type as `borrow Bytes` (a slice is read like a borrow).
            "borrow" if t.args.len() == 1 && t.args[0].name == "Slice" && t.args[0].args.is_empty() => {
                if !top {
                    self.err_help(line, "E0105", "`borrow` used as a type argument (R-OWN-5)".to_string(), "pass the borrow as a parameter instead, or use an owned type");
                }
                Ty::Borrow(Box::new(bytes_ty()))
            }
            // Stage F1.5: `borrow Slice[Float]` / `borrow Slice[Int]`.
            "borrow" if t.args.len() == 1 && t.args[0].name == "Slice" && !t.args[0].args.is_empty() => {
                if !top {
                    self.err_help(line, "E0105", "`borrow` used as a type argument (R-OWN-5)".to_string(), "pass the borrow as a parameter instead, or use an owned type");
                }
                Ty::Borrow(Box::new(self.conv_typed_slice(&t.args[0], line, top)))
            }
            "Slice" if t.args.is_empty() => {
                if !top {
                    self.err_help(line, "E0105", "`Slice` is a borrow and may not be stored in a field or a type argument (R-SLC-1)".to_string(), "keep the slice in a local, or copy the range with a Bytes builtin");
                }
                Ty::Borrow(Box::new(bytes_ty()))
            }
            "Slice" if !t.args.is_empty() => {
                if self.in_iter_stub && t.args.len() == 1 {
                    let el = self.conv(&t.args[0], false, line);
                    return slice_ty(el);
                }
                self.err_help(
                    line,
                    "E0105",
                    format!("`{}` is a borrowed slice view and may only be used as a `borrow Slice[Float|Int]` or `var Slice[Float|Int]` parameter", written(t)),
                    "use `borrow Slice[Float|Int]` or `var Slice[Float|Int]` on a parameter, or use `Vec[T]` for owned storage",
                );
                self.fresh()
            }
            "borrow" if t.args.len() == 1 => {
                if !top {
                    self.err_help(line, "E0105", "`borrow` used as a type argument (R-OWN-5)".to_string(), "pass the borrow as a parameter instead, or use an owned type");
                }
                let inner = self.conv(&t.args[0], false, line);
                if has_fn_ty(&inner) {
                    self.err(line, Some("E0105"), "`borrow` cannot wrap a function type".to_string());
                }
                Ty::Borrow(Box::new(inner))
            }
            "dyn" if t.args.len() == 1 => self.dyn_type(&t.args[0].name, line),
            // `own T` is the parameter prefix of D2; the normaliser rewrites it (D3), and a trait declaration keeps it, so
            // here it is the type it wraps.
            "own" if t.args.len() == 1 => self.conv(&t.args[0], top, line),
            name if self.tparams_in_scope.iter().any(|p| p == name) => {
                if !t.args.is_empty() {
                    self.err(
                        line,
                        Some("E0601"),
                        format!(
                            "type parameter `{}` cannot be applied to type arguments (`{}[...]`): higher-kinded types are not supported (R-TRT-7)",
                            name, name
                        ),
                    );
                    for a in &t.args {
                        self.conv(a, false, line);
                    }
                    return self.fresh();
                }
                Ty::Param(name.to_string())
            }
            // Lane 342 (D2): `Classified[T]` is the erased wrapper of `classify`; its payload is `Int` or `Str`, nothing else.
            "Classified" => {
                if t.args.len() != 1 {
                    self.err_help(line, "E1401", format!("type `Classified` takes one payload type, found {}", t.args.len()), "write `Classified[Int]` or `Classified[Str]`");
                    return self.fresh();
                }
                let arg = self.conv(&t.args[0], false, line);
                self.classified_payload(&arg, line);
                Ty::Named("Classified".to_string(), vec![arg])
            }
            name => {
                let want = match name {
                    "Int" | "Float" | "Bool" | "Str" | "String" | "Unit" => Some(0),
                    n if Width::from_name(n).is_some() => Some(0),
                    "Result" => Some(2),
                    "Option" => Some(1),
                    "Vec" => Some(1),
                    "Iter" => Some(1),
                    "Iter2" | "Map" => Some(2),
                    "Pair" if !self.adts.contains_key("Pair") => Some(2),
                    "Bytes" => Some(0),
                    "Channel" | "Cell" | "Sender" | "Receiver" => Some(1),
                    // A program that declares its own `Handle` keeps it (a file handle is a natural name).
                    "Handle" if !self.adts.contains_key("Handle") => Some(1),
                    n if !self.adts.contains_key(n) => syncx_builtin_spec(n).map(|sp| sp.arity),
                    _ => None,
                };
                if let Some(n) = want {
                    if t.args.len() != n {
                        self.err(
                            line,
                            None,
                            format!("type `{}` takes {} type argument(s), found {}", name, n, t.args.len()),
                        );
                        return self.fresh();
                    }
                }
                let args: Vec<Ty> = t.args.iter().map(|a| self.conv(a, false, line)).collect();
                match name {
                    "Int" => Ty::Int,
                    "Float" => Ty::Float,
                    n if Width::from_name(n).is_some() => Ty::Width(Width::from_name(n).unwrap()),
                    "Bool" => Ty::Bool,
                    "Str" | "String" => Ty::Str,
                    "Unit" => Ty::Unit,
                    // `Bytes` is a builtin unique buffer (R-BYT-1); `unique Bytes` is the same type.
                    "Bytes" => bytes_ty(),
                    "Result" => {
                        let mut it = args.into_iter();
                        let e = it.next().unwrap();
                        let x = it.next().unwrap();
                        if has_fn_ty(&e) || has_fn_ty(&x) {
                            self.err(line, Some("E0105"), "function types cannot be stored inside `Result` yet".to_string());
                        }
                        if self.owning_result(&x) || self.owning_result(&e) {
                            self.err(
                                line,
                                Some("E0120"),
                                "a `Result` or `Option` that holds a unique payload is the type argument of another `Result` or `Option`; a match could not move the inner payload out (R-MAT-3)".to_string(),
                            );
                        }
                        if !self.in_iter_stub && !self.is_error(&e) {
                            let shown = self.show(&e);
                            self.err(
                                line,
                                Some("E0501"),
                                format!("error type `{}` of `Result` does not implement `Error` (R-RES-1)", shown),
                            );
                        }
                        Ty::Result(Box::new(e), Box::new(x))
                    }
                    "Option" => {
                        let x = args.into_iter().next().unwrap();
                        if has_fn_ty(&x) {
                            self.err(line, Some("E0105"), "function types cannot be stored inside `Option` yet".to_string());
                        }
                        if self.owning_result(&x) {
                            self.err(
                                line,
                                Some("E0120"),
                                "a `Result` or `Option` that holds a unique payload is the type argument of another `Result` or `Option`; a match could not move the inner payload out (R-MAT-3)".to_string(),
                            );
                        }
                        Ty::Option(Box::new(x))
                    }
                    "Vec" => {
                        let e = args.into_iter().next().unwrap();
                        if !self.in_iter_stub {
                            self.vec_elem_check(&e, line);
                        }
                        vec_ty(e)
                    }
                    "Iter" => iter_ty(args.into_iter().next().unwrap()),
                    "Iter2" => {
                        let mut it = args.into_iter();
                        iter2_ty(it.next().unwrap(), it.next().unwrap())
                    }
                    "Pair" if !self.adts.contains_key("Pair") => {
                        let mut it = args.into_iter();
                        pair_ty(it.next().unwrap(), it.next().unwrap())
                    }
                    "Map" => {
                        let mut it = args.into_iter();
                        map_ty(it.next().unwrap(), it.next().unwrap())
                    }
                    "Ordering" if !self.adts.contains_key("Ordering") && args.is_empty() => Ty::Named("Ordering".to_string(), Vec::new()),
                    "Arena" if self.in_iter_stub && args.is_empty() => Ty::Named("arena".to_string(), Vec::new()),
                    "Channel" => {
                        let x = args.into_iter().next().unwrap();
                        if has_fn_ty(&x) {
                            self.err(line, Some("E0105"), "function types cannot be sent through `Channel`".to_string());
                        }
                        Ty::Channel(Box::new(x))
                    }
                    // `Sender[T]` is counted (cloneable); `Receiver[T]` is unique (R-CHN-3).
                    "Sender" => {
                        let x = args.into_iter().next().unwrap();
                        if has_fn_ty(&x) {
                            self.err(line, Some("E0105"), "function types cannot be stored inside `Sender`".to_string());
                        }
                        Ty::Sender(Box::new(x))
                    }
                    "Receiver" => {
                        let x = args.into_iter().next().unwrap();
                        if has_fn_ty(&x) {
                            self.err(line, Some("E0105"), "function types cannot be stored inside `Receiver`".to_string());
                        }
                        Ty::Unique(Box::new(Ty::Receiver(Box::new(x))))
                    }
                    "Cell" => {
                        let x = args.into_iter().next().unwrap();
                        if has_fn_ty(&x) {
                            self.err(line, Some("E0105"), "function types cannot be stored inside `Cell` yet".to_string());
                        }
                        Ty::Cell(Box::new(x))
                    }
                    // B-859 (lane 460 D4): a written `Handle[T]` is the type `spawn` gives (R-SCP-1).
                    "Handle" if !self.adts.contains_key("Handle") => Ty::Handle(Box::new(args.into_iter().next().unwrap())),
                    _ if self.is_unique_name(name) => Ty::Unique(Box::new(Ty::Named(name.to_string(), args))),
                    _ if self.is_syncx_builtin(name) => Ty::Named(name.to_string(), args),
                    // B-740 (D2): a name that is no declared type, trait, generic parameter in scope or host type is unresolved.
                    _ if !self.adts.contains_key(name) && !self.trait_fns.contains_key(name) && !self.error_impl_names.contains(name) && !is_host_type_name(name) => {
                        if self.reported.insert(format!("unknown type {}@{}", name, line)) {
                            if name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_') {
                                self.err_help(
                                    line,
                                    "E1402",
                                    format!("`{}` is not a type (type names start with an uppercase letter, R-TYP-2)", name),
                                    "write a concrete type such as `Int` or `Str`, or omit the type argument to let inference decide",
                                );
                            } else {
                                self.err_help(
                                    line,
                                    "E1402",
                                    format!("unknown type `{}` (R-TYP-2)", name),
                                    "declare the type, import the module that declares it, or check the spelling",
                                );
                            }
                        }
                        self.fresh()
                    }
                    _ => Ty::Named(name.to_string(), args),
                }
            }
        }
    }

    /// The surface type of a resolved type, for an inferred return type; `None` for the shapes that must be written
    /// (a borrow, a unique value, a handle, a channel end, or a type that is still open).
    fn surface_type(&self, t: &Ty) -> Option<Type> {
        let simple = |n: &str, args: Vec<Type>| Some(Type { name: n.to_string(), args, source: None, region: None });
        match self.zonk(t) {
            Ty::Int => simple("Int", vec![]),
            Ty::Float => simple("Float", vec![]),
            Ty::Bool => simple("Bool", vec![]),
            Ty::Str => simple("Str", vec![]),
            Ty::Unit => simple("Unit", vec![]),
            Ty::Width(w) => simple(w.name(), vec![]),
            Ty::Named(n, args) => {
                if n == "Iter" || n == "Iter2" {
                    return None;
                }
                let args: Option<Vec<Type>> = args.iter().map(|a| self.surface_type(a)).collect();
                simple(&n, args?)
            }
            Ty::Result(e, x) => simple("Result", vec![self.surface_type(&e)?, self.surface_type(&x)?]),
            Ty::Option(x) => simple("Option", vec![self.surface_type(&x)?]),
            Ty::Vec(x) => simple("Vec", vec![self.surface_type(&x)?]),
            Ty::Channel(x) => simple("Channel", vec![self.surface_type(&x)?]),
            _ => None,
        }
    }

    fn ty_to_ast_type(&self, t: &Ty) -> Type {
        let simple = |n: &str, args: Vec<Type>| Type { name: n.to_string(), args, source: None, region: None };
        match self.zonk(t) {
            Ty::Int => simple("Int", vec![]),
            Ty::Float => simple("Float", vec![]),
            Ty::Bool => simple("Bool", vec![]),
            Ty::Str => simple("Str", vec![]),
            Ty::Unit | Ty::Never => simple("Unit", vec![]),
            Ty::Width(w) => simple(w.name(), vec![]),
            Ty::Param(p) => simple(&p, vec![]),
            Ty::Named(n, args) => simple(&n, args.iter().map(|a| self.ty_to_ast_type(a)).collect()),
            Ty::Result(e, x) => simple("Result", vec![self.ty_to_ast_type(&e), self.ty_to_ast_type(&x)]),
            Ty::Option(x) => simple("Option", vec![self.ty_to_ast_type(&x)]),
            Ty::Vec(x) => simple("Vec", vec![self.ty_to_ast_type(&x)]),
            Ty::Slice(x) => simple("Slice", vec![self.ty_to_ast_type(&x)]),
            Ty::Channel(x) => simple("Channel", vec![self.ty_to_ast_type(&x)]),
            Ty::Sender(x) => simple("Sender", vec![self.ty_to_ast_type(&x)]),
            Ty::Receiver(x) => simple("Receiver", vec![self.ty_to_ast_type(&x)]),
            Ty::Handle(x) => simple("Handle", vec![self.ty_to_ast_type(&x)]),
            Ty::Cell(x) => simple("Cell", vec![self.ty_to_ast_type(&x)]),
            Ty::Unique(x) => simple("unique", vec![self.ty_to_ast_type(&x)]),
            Ty::Borrow(x) => simple("borrow", vec![self.ty_to_ast_type(&x)]),
            Ty::Dyn(tr) => simple("dyn", vec![simple(&tr, vec![])]),
            Ty::At(x, _) => self.ty_to_ast_type(&x),
            Ty::Var(_) => simple("Int", vec![]),
            Ty::Fn { params, param_vars, ret, effects } => {
                let mut args: Vec<Type> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let base = self.ty_to_ast_type(p);
                        if param_vars.get(i).copied().unwrap_or(false) {
                            simple("var", vec![base])
                        } else {
                            base
                        }
                    })
                    .collect();
                args.push(self.ty_to_ast_type(&ret));
                let source = if effects.is_empty() {
                    None
                } else {
                    Some(format!("with:{}", effects.join(",")))
                };
                Type { name: "fn".to_string(), args, source, region: None }
            }
        }
    }

    fn norm(&self, ty: &Ty, mut s: Srcs) -> Srcs {
        if matches!(self.resolve(ty), Ty::Borrow(_)) && s.is_empty() {
            s.insert(LOCAL.to_string());
        }
        s
    }

    fn mk(&self, ty: Ty, srcs: Srcs) -> V {
        let srcs = self.norm(&ty, srcs);
        V {
            ty,
            srcs,
            fresh: false,
            from_field: false,
            from_cell: false,
            roots: BTreeSet::new(),
            lent_field: false,
            lent_roots: BTreeSet::new(),
            tail_spawn: false,
            fn_once: false,
            fn_not_send: None,
            fn_non_idemp: None,
            fn_is_idemp: false,
        }
    }

    fn is_syncx_builtin(&self, name: &str) -> bool {
        !self.adts.contains_key(name) && syncx_builtin_spec(name).is_some()
    }

    fn syncx_enum_variants(&self, name: &str, args: &[Ty]) -> Option<Vec<(String, Vec<Ty>)>> {
        if !self.is_syncx_builtin(name) {
            return None;
        }
        match name {
            "OnceAcquire" if args.len() == 1 => {
                let t = args[0].clone();
                let ticket = Ty::Unique(Box::new(Ty::Named("OnceTicket".to_string(), vec![t.clone()])));
                Some(vec![("Ready".to_string(), vec![t]), ("Init".to_string(), vec![ticket])])
            }
            "PoolAcquire" if args.len() == 1 => {
                let t = args[0].clone();
                let lease = Ty::Unique(Box::new(Ty::Named("Lease".to_string(), vec![t.clone()])));
                let ticket = Ty::Unique(Box::new(Ty::Named("PoolInitTicket".to_string(), vec![t])));
                Some(vec![("Hit".to_string(), vec![lease]), ("Init".to_string(), vec![ticket])])
            }
            "SfOutcome" if args.len() == 2 => {
                let v = args[0].clone();
                let e = args[1].clone();
                let leader = Ty::Unique(Box::new(Ty::Named("SfLeader".to_string(), vec![v.clone(), e.clone()])));
                let res = Ty::Result(Box::new(e), Box::new(v));
                Some(vec![("Lead".to_string(), vec![leader]), ("Shared".to_string(), vec![res, Ty::Int])])
            }
            _ => None,
        }
    }

    fn is_resource_name(&self, name: &str) -> bool {
        match self.adts.get(name) {
            Some(d) => d.resource,
            None => syncx_builtin_spec(name).is_some_and(|s| s.resource),
        }
    }

    /// A declared `unique type` or `resource type`: its values are unique (R-OWN-10).
    fn is_unique_name(&self, name: &str) -> bool {
        match self.adts.get(name) {
            Some(d) => d.unique,
            None => syncx_builtin_spec(name).is_some_and(|s| s.unique),
        }
    }

    /// The struct a type names, through `Unique` or not; `None` for enums and other types.
    fn struct_name(&self, t: &Ty) -> Option<String> {
        match self.base(t) {
            Ty::Named(n, _) if self.adts.get(&n).map_or(false, |d| !d.is_enum) => Some(n),
            _ => None,
        }
    }

    /// Whether a type is a resource: a `unique` value of a resource struct (R-OWN-7).
    fn is_resource(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(x) => match self.base(&x) {
                Ty::Named(n, _) => self.is_resource_name(&n),
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether a field of this type is not counted (R-OWN-10): a unique value, a `Result` that holds a unique payload
    /// and is moved like it (lane 038), or a `Cell` whose content holds a unique value, which a `set` could fill with
    /// arena memory, also inside a `Result` (lane 122, DECISIONS 103.79).
    fn unique_field(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(_) => true,
            Ty::Cell(x) => self.holds_unique(&x),
            Ty::Result(e, x) => self.owning_result(t) || [e, x].iter().any(|p| !matches!(self.resolve(p), Ty::Unique(_)) && self.unique_field(p)),
            // B-778: an `Option` of a unique payload is as unique as the payload (`Option[Bytes]`, `Option[Cell[Bytes]]`).
            Ty::Option(x) => self.unique_field(&x),
            _ => false,
        }
    }

    /// R-OWN-10 (E0109): a counted type (`struct`, enum) has only counted fields. A unique type
    /// with a resource field must be declared `resource type`, so that it is closed (R-OWN-7).
    fn check_counted_field(&mut self, owner: &str, field: &str, t: &Ty, line: usize) {
        if !self.unique_field(t) {
            return;
        }
        let (owner_unique, owner_resource) = self.adts.get(owner).map_or((false, false), |d| (d.unique, d.resource));
        // lane 129 (U4, B-649): the enum `Trait$dyn` of the lowered `dyn` was checked as a `dyn` before lowering; a unique
        // implementor in a counted enum is how the instance recheck sees it, and the mode of the `dyn` decides ownership.
        if owner.ends_with("$dyn") {
            return;
        }
        if !owner_unique {
            self.e0109_types.insert(owner.to_string());
            self.err(
                line,
                Some("E0109"),
                format!(
                    "field `{}` of counted type `{}` has a unique or resource type, or a `Cell` of one; a counted type has only counted fields (R-OWN-10)",
                    field, owner
                ),
            );
        } else if self.linear(t) && !owner_resource {
            self.e0109_types.insert(owner.to_string());
            self.err(
                line,
                Some("E0109"),
                format!(
                    "field `{}` of unique type `{}` is a resource, so `{}` must be declared `resource type` (R-OWN-10)",
                    field, owner, owner
                ),
            );
        }
    }

    /// A value against the written type of a `let` or `var` (R-REG-1): a written type on `let` names no region in `conv`, so
    /// the value is checked without its regions and the binding keeps them (`let b: Bytes = bytes_new_in(a, 8)` binds `Bytes@a`).
    /// On a `var` with explicit `@region` annotations (`apply_written_regions`), the initializer's regions must fit inside `at`
    /// and the binding keeps `at`'s regions.
    fn coerce_written(&mut self, v: &V, at: &Ty, line: usize) -> Ty {
        let vz = self.zonk(&v.ty);
        let az = self.zonk(at);
        if self.regions_in(&az).is_empty() {
            if self.regions_in(&vz).is_empty() {
                self.coerce_in(v, at, line, CoercePos::Binding);
                return at.clone();
            }
            let mut plain = v.clone();
            plain.ty = erase(&vz);
            self.coerce_in(&plain, at, line, CoercePos::Binding);
            return self.transfer(&az, &vz);
        }
        self.check_region_fit(&vz, &az, line, None, false);
        let mut plain = v.clone();
        plain.ty = erase(&vz);
        self.coerce_in(&plain, &erase(&az), line, CoercePos::Binding);
        az
    }

    /// Apply explicit `@region` annotations from a `var` surface type onto its converted `Ty`.
    fn apply_written_regions(&self, ast: &Type, ty: &Ty) -> Ty {
        let ty = self.resolve(ty);
        let out = match (ast.name.as_str(), &ty) {
            ("unique", Ty::Unique(x)) if ast.args.len() == 1 => Ty::Unique(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("borrow", Ty::Borrow(x)) if ast.args.len() == 1 => Ty::Borrow(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("own", _) if ast.args.len() == 1 => self.apply_written_regions(&ast.args[0], &ty),
            (_, Ty::Unique(x)) => Ty::Unique(Box::new(self.apply_written_regions(ast, x))),
            ("Option", Ty::Option(x)) if ast.args.len() == 1 => Ty::Option(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Vec", Ty::Vec(x)) if ast.args.len() == 1 => Ty::Vec(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Slice", Ty::Slice(x)) if ast.args.len() == 1 => Ty::Slice(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Result", Ty::Result(e, x)) if ast.args.len() == 2 => Ty::Result(
                Box::new(self.apply_written_regions(&ast.args[0], e)),
                Box::new(self.apply_written_regions(&ast.args[1], x)),
            ),
            ("Cell", Ty::Cell(x)) if ast.args.len() == 1 => Ty::Cell(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Channel", Ty::Channel(x)) if ast.args.len() == 1 => Ty::Channel(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Sender", Ty::Sender(x)) if ast.args.len() == 1 => Ty::Sender(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Receiver", Ty::Receiver(x)) if ast.args.len() == 1 => Ty::Receiver(Box::new(self.apply_written_regions(&ast.args[0], x))),
            ("Handle", Ty::Handle(x)) if ast.args.len() == 1 => Ty::Handle(Box::new(self.apply_written_regions(&ast.args[0], x))),
            (_, Ty::Named(n, args)) if ast.args.len() == args.len() => {
                Ty::Named(n.clone(), ast.args.iter().zip(args).map(|(a, t)| self.apply_written_regions(a, t)).collect())
            }
            _ => ty,
        };
        if let Some(r) = ast.region.as_ref().filter(|r| !r.is_empty()) {
            if let Some(rid) = self.arena_of(r) {
                return self.put_region(&out, rid, true);
            }
        }
        out
    }

    fn report_region_escape(&mut self, r: usize, line: usize, target_desc: Option<&str>, is_set_var: bool) {
        let rn = self.arena_name(r);
        let msg = match (target_desc, is_set_var) {
            (Some(name), true) => format!("a value of arena `{}` is stored in the outer var `{}` (R-REG-2)", rn, name),
            (Some(name), false) => format!("a value of arena `{}` is stored in `{}`, which outlives the arena (R-REG-2)", rn, name),
            (None, _) => format!("a value of arena `{}` is stored in an outer value, which outlives the arena (R-REG-2)", rn),
        };
        self.err_help(line, "E0202", msg, ARENA_REWRITES);
    }

    /// Check that every arena region in `val` outlives (is seen by) the corresponding region or open variable scope in `slot`.
    fn check_region_fit(&mut self, val: &Ty, slot: &Ty, line: usize, target_desc: Option<&str>, is_set_var: bool) -> bool {
        let v = self.resolve(val);
        let s = self.resolve(slot);
        match (&v, &s) {
            (Ty::Never, _) | (_, Ty::Never) => true,
            (Ty::At(vx, vr), Ty::At(sx, sr)) => {
                if !self.sees(Some(*sr), *vr) {
                    self.report_region_escape(*vr, line, target_desc, is_set_var);
                    return false;
                }
                self.check_region_fit(vx, sx, line, target_desc, is_set_var)
            }
            (Ty::At(_, vr), Ty::Var(w)) => {
                let scope = self.var_scope[*w];
                if !self.sees(scope, *vr) {
                    self.report_region_escape(*vr, line, target_desc, is_set_var);
                    return false;
                }
                true
            }
            (Ty::At(_, vr), _) => {
                self.report_region_escape(*vr, line, target_desc, is_set_var);
                false
            }
            (_, Ty::At(sx, _)) => self.check_region_fit(&v, sx, line, target_desc, is_set_var),
            (Ty::Unique(vx), Ty::Unique(sx))
            | (Ty::Borrow(vx), Ty::Borrow(sx))
            | (Ty::Option(vx), Ty::Option(sx))
            | (Ty::Vec(vx), Ty::Vec(sx))
            | (Ty::Slice(vx), Ty::Slice(sx))
            | (Ty::Cell(vx), Ty::Cell(sx))
            | (Ty::Channel(vx), Ty::Channel(sx))
            | (Ty::Sender(vx), Ty::Sender(sx))
            | (Ty::Receiver(vx), Ty::Receiver(sx))
            | (Ty::Handle(vx), Ty::Handle(sx)) => self.check_region_fit(vx, sx, line, target_desc, is_set_var),
            (Ty::Result(ve, vx), Ty::Result(se, sx)) => {
                let ok1 = self.check_region_fit(ve, se, line, target_desc, is_set_var);
                let ok2 = self.check_region_fit(vx, sx, line, target_desc, is_set_var);
                ok1 && ok2
            }
            (Ty::Named(vn, va), Ty::Named(sn, sa)) if vn == sn && va.len() == sa.len() => {
                let mut ok = true;
                for (a, b) in va.iter().zip(sa.iter()) {
                    ok &= self.check_region_fit(a, b, line, target_desc, is_set_var);
                }
                ok
            }
            (_, Ty::Var(w)) => {
                let scope = self.var_scope[*w];
                if let Some(r) = self.regions_in(&v).into_iter().rev().find(|r| !self.sees(scope, *r)) {
                    self.report_region_escape(r, line, target_desc, is_set_var);
                    return false;
                }
                true
            }
            _ => {
                let have = self.regions_in(&s);
                if let Some(r) = self.regions_in(&v).into_iter().rev().find(|r| !have.iter().any(|sr| self.sees(Some(*sr), *r))) {
                    self.report_region_escape(r, line, target_desc, is_set_var);
                    return false;
                }
                true
            }
        }
    }

    /// Widen outer regions in `val` to match `slot`'s regions while preserving regions where `slot` has open type variables.
    fn widen_to(&self, val: &Ty, slot: &Ty) -> Ty {
        let v = self.resolve(val);
        let s = self.resolve(slot);
        match (&v, &s) {
            (Ty::At(vx, _), Ty::At(sx, sr)) => Ty::At(Box::new(self.widen_to(vx, sx)), *sr),
            (Ty::At(_, _), Ty::Var(_)) => v,
            (Ty::Unique(vx), Ty::Unique(sx)) => Ty::Unique(Box::new(self.widen_to(vx, sx))),
            (Ty::Borrow(vx), Ty::Borrow(sx)) => Ty::Borrow(Box::new(self.widen_to(vx, sx))),
            (Ty::Option(vx), Ty::Option(sx)) => Ty::Option(Box::new(self.widen_to(vx, sx))),
            (Ty::Vec(vx), Ty::Vec(sx)) => Ty::Vec(Box::new(self.widen_to(vx, sx))),
            (Ty::Slice(vx), Ty::Slice(sx)) => Ty::Slice(Box::new(self.widen_to(vx, sx))),
            (Ty::Cell(vx), Ty::Cell(sx)) => Ty::Cell(Box::new(self.widen_to(vx, sx))),
            (Ty::Channel(vx), Ty::Channel(sx)) => Ty::Channel(Box::new(self.widen_to(vx, sx))),
            (Ty::Sender(vx), Ty::Sender(sx)) => Ty::Sender(Box::new(self.widen_to(vx, sx))),
            (Ty::Receiver(vx), Ty::Receiver(sx)) => Ty::Receiver(Box::new(self.widen_to(vx, sx))),
            (Ty::Handle(vx), Ty::Handle(sx)) => Ty::Handle(Box::new(self.widen_to(vx, sx))),
            (Ty::Result(ve, vx), Ty::Result(se, sx)) => Ty::Result(Box::new(self.widen_to(ve, se)), Box::new(self.widen_to(vx, sx))),
            (Ty::Named(vn, va), Ty::Named(sn, sa)) if vn == sn && va.len() == sa.len() => {
                Ty::Named(vn.clone(), va.iter().zip(sa).map(|(a, b)| self.widen_to(a, b)).collect())
            }
            _ => v,
        }
    }

    /// B-1711: explain why a `spawn` in tail position yielded `Unit` when a non-`Unit` value (such as `Handle[T]`) was expected.
    fn report_tail_spawn_mismatch(&mut self, expected: &Ty, line: usize) {
        let te = self.show_plain(expected);
        let (msg, help) = if matches!(self.resolve(expected), Ty::Handle(_)) {
            (
                format!("type mismatch: expected {}, found Unit — a `spawn` in tail position drops its join handle and yields Unit (R-EFF-7)", te),
                "bind the handle and return it: `let h = spawn f(); h`",
            )
        } else {
            (
                format!("type mismatch: expected {}, found Unit (a `spawn` in tail position drops its join handle and yields Unit) (R-TYP-1, R-EFF-7)", te),
                "bind the handle with `let h = spawn f();` and join it or return `h`, or yield a value of the expected type",
            )
        };
        self.err_help(line, "E1401", msg, help);
    }

    /// `coerce` for a value that may be fresh: a new struct or enum value may become `unique`.
    fn coerce_v(&mut self, v: &V, expected: &Ty, line: usize) {
        self.coerce_in(v, expected, line, CoercePos::Value);
    }

    fn coerce_in(&mut self, v: &V, expected: &Ty, line: usize, pos: CoercePos) {
        if v.tail_spawn && matches!(self.resolve(&v.ty), Ty::Unit) {
            let exp = self.resolve(expected);
            if !matches!(exp, Ty::Unit | Ty::Never | Ty::Var(_)) {
                self.report_tail_spawn_mismatch(expected, line);
                return;
            }
        }
        // R-OWN-11: a field read never moves, so a unique field cannot go to a unique place.
        if v.from_field && matches!(self.resolve(expected), Ty::Unique(_)) {
            self.err(
                line,
                Some("E0110"),
                "a unique field read is a borrow, not a move; destructure its owner to take the field out (R-OWN-11)"
                    .to_string(),
            );
            return;
        }
        if v.fresh {
            if let Ty::Unique(x) = self.resolve(expected) {
                if matches!(self.resolve(&v.ty), Ty::Named(..)) {
                    self.unify_or_err(&v.ty, &x, line);
                    return;
                }
            }
        }
        let read_src = self.read_src(v);
        self.coerce_at(&v.ty, expected, line, pos, read_src.as_deref());
    }

    /// Cycle check (R-OWN-8), per group of mutually referring type declarations: a group is the
    /// set of types that reach each other. A group is rejected when one of its edges through a
    /// `Cell` stays inside it, which is a cycle through a `Cell`. It is reported once.
    fn check_cycles(&mut self) {
        let mut names: Vec<(String, usize)> = self.adts.iter().map(|(n, d)| (n.clone(), d.line)).collect();
        names.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
        let n = names.len();
        let idx: HashMap<String, usize> = names.iter().enumerate().map(|(i, (name, _))| (name.clone(), i)).collect();
        // reach[i][j]: j is reachable from i by one or more field references.
        let mut reach = vec![vec![false; n]; n];
        for i in 0..n {
            let mut stack: Vec<String> = self.edges_from(&names[i].0).into_iter().map(|(m, _)| m).collect();
            while let Some(m) = stack.pop() {
                let j = idx[&m];
                if reach[i][j] {
                    continue;
                }
                reach[i][j] = true;
                stack.extend(self.edges_from(&m).into_iter().map(|(k, _)| k));
            }
        }
        let same = |i: usize, j: usize| i == j || (reach[i][j] && reach[j][i]);
        let mut reported: HashSet<usize> = HashSet::new();
        for i in 0..n {
            for (m, cell) in self.edges_from(&names[i].0) {
                if !cell {
                    continue;
                }
                let j = idx[&m];
                if !same(i, j) {
                    continue;
                }
                let members: Vec<usize> = (0..n).filter(|&k| same(i, k)).collect();
                let rep = members[0];
                if reported.insert(rep) {
                    let shown: Vec<&str> = members.iter().map(|&k| names[k].0.as_str()).collect();
                    self.err(
                        names[rep].1,
                        Some("E0108"),
                        format!("{} can reach itself through a `Cell`, a possible reference cycle (R-OWN-8)", shown.join(", ")),
                    );
                }
            }
        }
    }

    /// Lane 120 (DECISIONS 107.3): whether a type declaration reaches itself through fields or variant payloads, not through a
    /// `Cell`, a channel or a handle. Such a type is a counted heap node in C, and a node cannot be made in an arena yet
    /// (`new_in`, E0205) until lane 112 types it.
    fn is_recursive(&self, name: &str) -> bool {
        fn refs(t: &Ty, adts: &HashMap<String, AdtDef>, out: &mut Vec<String>) {
            match t {
                Ty::Named(n, _) if adts.contains_key(n) => out.push(n.clone()),
                Ty::Result(e, x) => {
                    refs(e, adts, out);
                    refs(x, adts, out);
                }
                Ty::Option(x) | Ty::Unique(x) | Ty::Borrow(x) => refs(x, adts, out),
                _ => {}
            }
        }
        let next = |n: &str| -> Vec<String> {
            let mut out = Vec::new();
            if let Some(d) = self.adts.get(n) {
                for (_, t) in &d.fields {
                    refs(t, &self.adts, &mut out);
                }
            }
            out
        };
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack = next(name);
        while let Some(m) = stack.pop() {
            if m == name {
                return true;
            }
            if seen.insert(m.clone()) {
                stack.extend(next(&m));
            }
        }
        false
    }

    fn edges_from(&self, name: &str) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        if let Some(d) = self.adts.get(name) {
            // A holder field refers within its arena, which carries no counts (R-REG-5, R-OWN-8).
            for (f, t) in &d.fields {
                if !d.holder.contains(f) {
                    named_refs(t, false, &self.adts, &mut out);
                }
            }
        }
        out
    }

    /// The first foreign handle (lane 315) a type holds: itself, an `Option`, `Result`, `Vec` or struct field, or a channel end.
    fn handle_in_ty(&self, t: &Ty, seen: &mut HashSet<String>) -> Option<String> {
        match self.resolve(t) {
            Ty::Unique(x) | Ty::Borrow(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::At(x, _) => self.handle_in_ty(&x, seen),
            Ty::Result(e, x) => self.handle_in_ty(&e, seen).or_else(|| self.handle_in_ty(&x, seen)),
            Ty::Named(n, _) if self.foreign_types.is_handle(&n) => Some(n),
            Ty::Named(n, _) => {
                if !seen.insert(n.clone()) {
                    return None;
                }
                let fields = self.adts.get(&n)?.fields.clone();
                fields.iter().find_map(|(_, ft)| self.handle_in_ty(ft, seen))
            }
            _ => None,
        }
    }

    /// Why a type is not `Send` (R-SND-3), or `None` when it is. A `Cell` is never Send.
    fn not_send(&self, t: &Ty, seen: &mut HashSet<String>) -> Option<String> {
        match self.resolve(t) {
            Ty::Cell(_) => Some("a Cell".to_string()),
            // R-REG-2: a value of an arena region is never Send; the arena ends with its block.
            Ty::At(_, r) => Some(format!("a value of arena `{}`", self.arenas[r].0)),
            // Lane 035b (B5): v1 has no Send bound on a trait, so no `dyn` value is Send.
            Ty::Dyn(t) => Some(format!("a `dyn {}`, and a trait has no Send bound in v1", t)),
            Ty::Unique(x) | Ty::Borrow(x) => self.not_send(&x, seen),
            // Lane 035c (A4): after `mono.rs` lowers a `dyn` to the enum `Trait$dyn`, the instance recheck still sees one.
            Ty::Named(n, _) if n.ends_with("$dyn") => Some(format!("a `dyn {}`, and a trait has no Send bound in v1", n.trim_end_matches("$dyn"))),
            // Lane 520 (D2, B-1844, R-DER-7): untyped input cannot be sent on a channel; `Raw` is no declared record, so it is named here.
            Ty::Named(n, _) if n == "Raw" => Some("untyped `Raw` input".to_string()),
            // Lane 315 D2: a foreign handle belongs to the shard that made it; the C object is not shared across shards.
            Ty::Named(n, _) if self.foreign_types.is_handle(&n) => Some(format!("a foreign handle `{}` (it stays on the shard that made it)", n)),
            Ty::Named(n, args) if self.is_syncx_builtin(&n) => {
                if matches!(n.as_str(), "MutexGuard" | "OnceTicket" | "PoolInitTicket" | "Lease" | "SfLeader") {
                    return Some(format!("a `{}` resource (stays on the owning riverflow)", n));
                }
                args.iter().find_map(|a| self.not_send(a, seen))
            }
            Ty::Named(n, _) => {
                if !seen.insert(n.clone()) {
                    return None;
                }
                let fields = self.adts.get(&n)?.fields.clone();
                for (f, ft) in fields {
                    if let Some(r) = self.not_send(&ft, seen) {
                        return Some(format!("field `{}` of `{}` is {}", f, n, r));
                    }
                }
                None
            }
            Ty::Result(e, x) => {
                let first = self.not_send(&e, seen);
                first.or_else(|| self.not_send(&x, seen))
            }
            Ty::Option(x) | Ty::Vec(x) => self.not_send(&x, seen),
            Ty::Slice(_) => Some("a Slice borrow view (cannot cross riverflows)".to_string()),
            Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) => self.not_send(&x, seen),
            _ => None,
        }
    }

    /// The Send check on a value sent or captured (R-SND-1, R-SND-3). Reports and returns false.
    fn send_check(&mut self, t: &Ty, line: usize, what: &str) -> bool {
        let inner = match self.resolve(t) {
            Ty::Unique(x) => self.base(&x),
            other => other,
        };
        if matches!(inner, Ty::Cell(_)) {
            self.err(line, Some("E0401"), format!("a Cell (not Send) is {} (R-SND-1)", what));
            return false;
        }
        if let Some(reason) = self.not_send(t, &mut HashSet::new()) {
            let msg = format!("{} is not Send, so it cannot be {}: {} (R-SND-3)", self.show(t), what, reason);
            self.err(line, Some("E0403"), msg);
            return false;
        }
        true
    }

    fn fresh_v(&mut self) -> V {
        let t = self.fresh();
        self.mk(t, BTreeSet::new())
    }

    /// Check a value against an expected type. Ownership modes: a borrow or shared value may be
    /// read where a borrow is expected; any other mode change is R-OWN-6 (E0106).
    fn coerce_at(&mut self, actual: &Ty, expected: &Ty, line: usize, pos: CoercePos, read_src: Option<&str>) {
        let a = self.resolve(actual);
        let e = self.resolve(expected);
        if matches!(a, Ty::Never) || matches!(e, Ty::Never) {
            return;
        }
        let explicit = matches!(pos, CoercePos::ExplicitParam | CoercePos::ExplicitVarParam);
        // Lane 458 (B-1124): an open integer (a literal, or a name not fixed yet) for a `borrow T` parameter is a fresh scalar the
        // callee only reads, so it takes the type the `(_, Borrow(x))` arm below gives a closed value: the stripped target.
        if let (Ty::Var(v), Ty::Borrow(x)) = (&a, &e) {
            if self.int_vars.contains(v) {
                let target = match self.resolve(x) {
                    Ty::Unique(z) => *z,
                    other => other,
                };
                self.unify_or_mismatch(&a, &target, line, explicit);
                return;
            }
        }
        if matches!(a, Ty::Var(_)) || matches!(e, Ty::Var(_)) {
            self.unify_or_mismatch(&a, &e, line, explicit);
            return;
        }
        // A channel value holds both ends (single-value model, RULE_FINDINGS finding 38): it may be
        // used where a sender or receiver end is declared, and the element types must agree.
        if self.is_end_type(&e) {
            if let Some((ka, xa)) = self.chan_kind(&a) {
                let (ke, ye) = self.chan_kind(&e).expect("an end type is a channel kind");
                if ka == 0 || ke == 0 || ka == ke {
                    self.unify_or_mismatch(&xa, &ye, line, explicit);
                } else {
                    let msg = format!("expected {}, found {}", self.show(&e), self.show(&a));
                    self.err(line, Some("E1401"), format!("type mismatch: {} (R-TYP-1)", msg));
                }
                return;
            }
        }
        match (&a, &e) {
            (_, Ty::Borrow(x)) => {
                let mut base = match &a {
                    Ty::Borrow(y) | Ty::Unique(y) => (**y).clone(),
                    other => other.clone(),
                };
                // A borrow parameter of a unique type (Bytes) is passed on as a borrow: strip the inner unique
                // on this side too, as the target side does below (R-OWN-6, reborrow of a borrow parameter).
                if let Ty::Unique(z) = self.resolve(&base) {
                    base = *z;
                }
                // A resource is already unique (R-OWN-7): `borrow Conn` is a borrow of `Conn`, not of `unique Conn`.
                let target = match self.resolve(x) {
                    Ty::Unique(z) => *z,
                    other => other,
                };
                match (self.resolve(&base), self.resolve(&target)) {
                    (Ty::Vec(ae), Ty::Slice(ee)) | (Ty::Slice(ae), Ty::Vec(ee)) => {
                        self.unify_or_mismatch(&ae, &ee, line, explicit);
                    }
                    _ => self.unify_or_mismatch(&base, &target, line, explicit),
                }
            }
            (Ty::Borrow(_), _) => {
                // B-849 (lane 460 D2): `own(x)` of a borrow is E0106 for a type that holds a Bytes, a unique value,
                // a join handle, an arena value, or a resource (R-OWN-6, DECISIONS 105.2, 117.295); under `read`
                // default (DECISIONS 118.71), suggest `own <param>` instead of `own(x)`.
                let what = if self.holds_unique(&e) {
                    Some("a Bytes or a unique value")
                } else if self.holds_handle(&e) {
                    Some("a join handle")
                } else if self.arena_in(&a).is_some() || self.arena_in(&e).is_some() {
                    Some("an arena value")
                } else {
                    None
                };
                let msg = if let Some(what) = what {
                    let shown = self.show(&e);
                    let plain = shown.strip_prefix("unique ").unwrap_or(&shown);
                    match pos {
                        CoercePos::Param | CoercePos::ExplicitParam | CoercePos::VarParam | CoercePos::ExplicitVarParam => format!(
                            "a borrow cannot be passed where an owned `{shown}` is expected: `{shown}` holds {what}, and `own(x)` of a borrow is E0106 too (R-OWN-6, DECISIONS 105.2); take the parameter as `borrow {plain}`, or pass the owner and let the callee move it"
                        ),
                        CoercePos::Binding => format!(
                            "a borrow cannot be bound where an owned `{shown}` is expected: `{shown}` holds {what}, and `own(x)` of a borrow is E0106 too (R-OWN-6, DECISIONS 105.2); bind a `borrow {plain}` view, or move an owned value"
                        ),
                        CoercePos::Field => format!(
                            "a borrow cannot be stored in a field where an owned `{shown}` is expected: `{shown}` holds {what}, and `own(x)` of a borrow is E0106 too (R-OWN-6, DECISIONS 105.2); move an owned value into the field instead"
                        ),
                        CoercePos::Value => format!(
                            "a borrow cannot be used where an owned `{shown}` is expected: `{shown}` holds {what}, and `own(x)` of a borrow is E0106 too (R-OWN-6, DECISIONS 105.2); use `borrow {plain}`, or move the owner"
                        ),
                    }
                } else if self.is_resource(&e) {
                    let shown = self.show(&e);
                    format!(
                        "a borrow cannot be used where an owned resource `{shown}` is expected: `own(x)` cannot make a resource counted (R-OWN-6, R-OWN-7); pass it as `borrow {shown}` or move the resource"
                    )
                } else if let Some(param) = read_src {
                    format!(
                        "`{param}` is only read here where an owned `{}` is expected; write `own {param}` (R-OWN-6)",
                        self.show(&e)
                    )
                } else {
                    format!("borrow passed where an owned `{}` is expected; write `own(x)` to convert (R-OWN-6)", self.show(&e))
                };
                self.err(line, Some("E0106"), msg);
            }
            (Ty::Unique(x), Ty::Unique(y)) => match (self.resolve(x), self.resolve(y)) {
                (Ty::Vec(ae), Ty::Slice(ee)) if matches!(pos, CoercePos::VarParam | CoercePos::ExplicitVarParam) => {
                    self.unify_or_mismatch(&ae, &ee, line, explicit);
                }
                _ => self.unify_or_mismatch(x, y, line, explicit),
            },
            // lane 129 (U4, B-649): the variant that stands for a coercion to `unique dyn` has the plain type of the enum;
            // the mode was checked at the coercion, before lowering.
            (Ty::Unique(x), other) | (other, Ty::Unique(x)) if self.lowered_dyn_name(x).is_some() && self.lowered_dyn_name(other).is_some() => {
                self.unify_or_mismatch(x, other, line, explicit)
            }
            (Ty::Unique(_), _) | (_, Ty::Unique(_)) => {
                let msg = format!(
                    "ownership mode mismatch: expected `{}`, found `{}` (R-OWN-6)",
                    self.show(&e),
                    self.show(&a)
                );
                self.err(line, Some("E0106"), msg);
            }
            _ => self.unify_or_mismatch(&a, &e, line, explicit),
        }
    }

    // ----- scopes and moves -----

    /// A payload or field of a value of region `r` (from `leaf`), read out by a field read, a destructuring or a pattern: it is in
    /// that region too when its type can hold a pointer (R-REG-5; a struct's declared field types name no region).
    fn lift(&self, t: &Ty, r: Option<usize>) -> Ty {
        match r {
            Some(r) => self.put_region(t, r, false),
            None => t.clone(),
        }
    }

    /// The region that `name` names right now, if the innermost binding of that name is an open `arena` block.
    fn arena_of(&self, name: &str) -> Option<usize> {
        let id = self.vars.iter().rev().find(|v| v.name == name).and_then(|v| v.arena_id)?;
        self.regions.contains(&id).then_some(id)
    }

    /// The region `name` names for `new_in` or `bytes_new_in`; a name that is not an open `arena` block is E0201 and gets a region
    /// that no scope sees, so its values still fail every sink (R-REG-1).
    fn arena_or_closed(&mut self, name: &str, line: usize) -> usize {
        if let Some(r) = self.arena_of(name) {
            return r;
        }
        self.err(line, Some("E0201"), format!("arena `{}` is not in scope (R-REG-1)", name));
        self.arenas.push((name.to_string(), None));
        self.arenas.len() - 1
    }

    /// Check every `@region` written in a surface type outside a struct field (`let`, `var`, explicit type argument, `decode[T]`):
    /// an empty `T@` has no meaning outside a struct field (E0201), and a named `T@a` must refer to an open `arena` block (R-REG-1).
    fn check_written_regions(&mut self, t: &Type, line: usize) {
        let mut written = Vec::new();
        written_regions(t, &mut written);
        for r in written {
            if r.is_empty() {
                self.err(
                    line,
                    Some("E0201"),
                    "missing arena name after `@`; `T@` is only valid in a struct field (R-REG-1)".to_string(),
                );
            } else if self.arena_of(&r).is_none() {
                self.err(line, Some("E0201"), format!("arena `{}` is not in scope (R-REG-1)", r));
            }
        }
    }

    fn mentions_e0109(&self, t: &Ty) -> bool {
        if self.e0109_types.is_empty() {
            return false;
        }
        match self.resolve(t) {
            Ty::Named(n, args) => self.e0109_types.contains(&n) || args.iter().any(|a| self.mentions_e0109(a)),
            Ty::Unique(x)
            | Ty::Borrow(x)
            | Ty::Option(x)
            | Ty::Cell(x)
            | Ty::Vec(x)
            | Ty::Slice(x)
            | Ty::Channel(x)
            | Ty::Sender(x)
            | Ty::Receiver(x)
            | Ty::Handle(x)
            | Ty::At(x, _) => self.mentions_e0109(&x),
            Ty::Result(e, x) => self.mentions_e0109(&e) || self.mentions_e0109(&x),
            _ => false,
        }
    }

    fn emit_e0118(&mut self, root: usize, line: usize, help: Option<&str>, msg: String) {
        if self.poisoned_e0118_vars.contains(&root) {
            return;
        }
        let before = self.errs.len();
        match help {
            Some(h) => self.err_help(line, "E0118", msg, h),
            None => self.err(line, Some("E0118"), msg),
        }
        if self.errs.len() > before {
            let text = self.errs.last().unwrap().clone();
            self.fn_e0118_errs.push((root, line, text));
        }
    }

    fn poison_e0118(&mut self, root: usize, from_line: usize) {
        self.poisoned_e0118_vars.insert(root);
        let mut drop_texts: Vec<String> = Vec::new();
        self.fn_e0118_errs.retain(|(id, line, text)| {
            if *id == root && *line >= from_line {
                drop_texts.push(text.clone());
                false
            } else {
                true
            }
        });
        for t in drop_texts {
            if let Some(pos) = self.errs.iter().rposition(|e| e == &t) {
                self.errs.remove(pos);
            }
        }
    }

    fn push_var(&mut self, name: &str, ty: Ty, srcs: Srcs, is_let: bool, line: usize) {
        self.next_id += 1;
        let id = self.next_id;
        if self.mentions_e0109(&ty) {
            self.poisoned_e0118_vars.insert(id);
        }
        self.vars.push(Var {
            name: name.to_string(),
            id,
            ty,
            arena_id: None,
            srcs,
            is_let,
            is_var: false,
            is_varparam: false,
            read: false,
            is_param: false,
            roots: BTreeSet::new(),
            from_owned: false,
            fn_once: false,
            fn_not_send: None,
            fn_non_idemp: None,
            fn_is_idemp: false,
            line,
            used: false,
        });
    }

    /// Pop bindings above `mark`; an unused `let` of type `Result` is a dropped Result (R-RES-4).
    fn pop_to(&mut self, mark: usize) {
        self.promote_open_moves();
        while self.vars.len() > mark {
            let v = self.vars.pop().unwrap();
            if v.is_let && !v.used && matches!(self.resolve(&v.ty), Ty::Result(..)) {
                self.err(
                    v.line,
                    Some("E0504"),
                    format!(
                        "`{}` holds a Result that is never used; consume it with `?` or write `discard` (R-RES-4)",
                        v.name
                    ),
                );
            }
            if self.linear(&v.ty) && !self.moved.contains_key(&v.id) && self.leak_reported.insert(v.id) {
                let held = self.holds_resource(&v.ty);
                self.err_help(
                    v.line,
                    "E0107",
                    format!("{} `{}` goes out of scope without being {} (R-OWN-7)", if held { "Result" } else { "resource" }, v.name, if held { "consumed" } else { "closed" }),
                    &if held { format!("match `{}`, use `{}?`, or move it before the block ends", v.name, v.name) } else { format!("call `{}.close()` before the block ends, or move it", v.name) },
                );
                self.poison_e0118(v.id, v.line);
            }
        }
    }

    /// Report each unclosed resource in scope from index `from` on: an early exit (`return`, `?`)
    /// drops them (R-OWN-7).
    fn check_leaks(&mut self, line: usize, from: usize) {
        self.promote_open_moves();
        let mut leaks = Vec::new();
        for v in self.vars.iter().skip(from) {
            // The resource of an enclosing `with` that this exit leaves is closed by it (R-OWN-12).
            if self.withs.iter().any(|w| w.0 == v.id) {
                continue;
            }
            if self.linear(&v.ty) && !self.moved.contains_key(&v.id) && !self.leak_reported.contains(&v.id) {
                leaks.push((v.id, v.name.clone(), v.line));
            }
        }
        for (id, name, decl) in leaks {
            self.leak_reported.insert(id);
            self.err_help(
                line,
                "E0107",
                format!("resource `{}` (declared at line {}) is not closed before this exit (R-OWN-7)", name, decl),
                &format!("call `{}.close()` before this exit, or move it", name),
            );
            self.poison_e0118(id, line);
        }
    }

    /// A resource closed or moved on one branch of an `if` only is unclosed on the other (R-OWN-7).
    fn one_branch_closes(&mut self, then: &HashMap<usize, usize>, els: &HashMap<usize, usize>, line: usize) {
        self.one_path_closes(then, els, line, "branch of this `if`");
    }

    /// The same for the exits of a `try` block (D1 of lane 319): `what` names the construct in the message.
    fn one_path_closes(&mut self, then: &HashMap<usize, usize>, els: &HashMap<usize, usize>, line: usize, what: &str) {
        let mut ids: Vec<usize> = then.keys().filter(|k| !els.contains_key(k)).copied().collect();
        ids.extend(els.keys().filter(|k| !then.contains_key(k)).copied());
        ids.sort_unstable();
        for id in ids {
            let found = self.vars.iter().find(|v| v.id == id).map(|v| (v.name.clone(), v.ty.clone()));
            if let Some((name, ty)) = found {
                if self.linear(&ty) && self.leak_reported.insert(id) {
                    self.err(
                        line,
                        Some("E0107"),
                        format!("resource `{}` is closed on one {} only (R-OWN-7)", name, what),
                    );
                    self.poison_e0118(id, line);
                }
            }
        }
    }

    fn is_moved_ty(&self, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Unique(_) | Ty::Handle(_) => true,
            Ty::Result(..) | Ty::Option(..) => self.owning_result(ty) || self.handle_result(ty),
            Ty::Named(n, _) => self.is_syncx_builtin(&n) && syncx_builtin_spec(&n).is_some_and(|s| s.is_enum),
            _ => false,
        }
    }

    fn can_become_moved_ty(&self, ty: &Ty) -> bool {
        match self.resolve(ty) {
            Ty::Var(_) => true,
            Ty::Result(e, x) => self.can_become_moved_ty(&e) || self.can_become_moved_ty(&x),
            Ty::Option(x) => self.can_become_moved_ty(&x),
            _ => false,
        }
    }

    /// B-1955: promote any binding moved while its type was open once its type resolves to a moved type,
    /// or drop it from `open_moved` once it resolves to a non-moved (Copy/counted) type.
    fn promote_open_moves(&mut self) {
        if self.open_moved.is_empty() {
            return;
        }
        let entries: Vec<(usize, usize)> = self.open_moved.iter().map(|(&id, &line)| (id, line)).collect();
        for (id, line) in entries {
            let Some(ty) = self.vars.iter().rev().find(|v| v.id == id).map(|v| v.ty.clone()) else {
                self.open_moved.remove(&id);
                continue;
            };
            if self.is_moved_ty(&ty) {
                self.open_moved.remove(&id);
                if !self.moved.contains_key(&id) {
                    self.root_check(id, "moved", line);
                    self.mark_moved(id, line);
                }
                for lm in &mut self.loop_moves {
                    if lm.open_sites.remove(&(id, line)) {
                        lm.sites.insert((id, line));
                    }
                    if lm.open_flagged.remove(&(id, line)) {
                        lm.flagged.insert((id, line));
                    }
                }
            } else if !self.can_become_moved_ty(&ty) {
                self.open_moved.remove(&id);
                for lm in &mut self.loop_moves {
                    lm.open_sites.remove(&(id, line));
                    lm.open_flagged.remove(&(id, line));
                }
            }
        }
    }

    fn report_use_after_move(&mut self, id: usize, name: &str, ty: &Ty, moved_at: usize, line: usize) {
        if matches!(self.resolve(ty), Ty::Handle(_)) {
            self.err(
                line,
                Some("E1301"),
                format!("`{}` is a join handle that was already joined (moved at line {}) (R-SCP-1)", name, moved_at),
            );
        } else if self.linear(ty) {
            self.err(
                line,
                Some("E0107"),
                format!("resource `{}` is used after it was closed or moved (moved at line {}) (R-OWN-7)", name, moved_at),
            );
        } else if self.moved_to_arg.contains(&id) && self.is_bytes_owned(ty) {
            self.err_help(
                line,
                "E0102",
                format!("`{}` is used after it was moved to a helper (moved at line {}) (R-OWN-2)", name, moved_at),
                "declare the parameter as borrow",
            );
        } else if matches!(self.chan_kind(ty), Some((0 | 1, _))) {
            // Only Channel and Sender accept `.clone()` (R-CHN-3).
            self.err_help(
                line,
                "E0102",
                format!("`{}` is used after it was moved (moved at line {}) (R-OWN-2)", name, moved_at),
                &format!("clone `{}` before the move, or move it last", name),
            );
        } else if matches!(self.chan_kind(ty), Some((2, _))) {
            self.err_help(
                line,
                "E0102",
                format!("`{}` is used after it was moved (moved at line {}) (R-OWN-2)", name, moved_at),
                &format!("move `{}` last; a receiver end cannot be cloned", name),
            );
        } else {
            // Non-channel values (Bytes, Vec, unique records, Option/Result holding unique values) have no `clone`,
            // so only suggest valid options.
            self.err_help(
                line,
                "E0102",
                format!("`{}` is used after it was moved (moved at line {}) (R-OWN-2)", name, moved_at),
                &format!("move `{}` last, or pass it as `borrow` where it is only read", name),
            );
        }
    }

    fn var_use(&mut self, name: &str, mv: bool, line: usize) -> V {
        self.promote_open_moves();
        let idx = match self.vars.iter().rposition(|v| v.name == name) {
            Some(i) => i,
            None => {
                // A static is an immutable, Send global in scope everywhere (R-SND-7).
                if let Some(t) = self.statics.get(name).cloned() {
                    return self.mk(t, BTreeSet::new());
                }
                return self.fresh_v();
            }
        };
        self.vars[idx].used = true;
        let id = self.vars[idx].id;
        self.reads.push(id);
        self.bump_tick();
        // Only a `let` borrow (a binding with roots) is asked whether it is live (E0118), so only its reads are kept.
        if !self.vars[idx].roots.is_empty() {
            let at = self.arms.clone();
            if self.hold > 0 {
                self.held.push((id, at));
            } else {
                self.last_use.entry(id).or_default().push((self.tick, at));
            }
        }
        let ty = self.vars[idx].ty.clone();
        // R-REG-1 (lane 111): the handle is not a value; it is only the first argument of `new_in` or `bytes_new_in`,
        // which read the name without evaluating it.
        if matches!(&ty, Ty::Named(n, _) if n == "arena") {
            self.err_help(line, "E0201", format!("the arena handle `{}` is used as a value; it is only the first argument of `new_in` or `bytes_new_in` (R-REG-1)", name), ARENA_REWRITES);
        }
        let srcs = self.vars[idx].srcs.clone();
        let captured_outer = self.capture_stack.last().is_some_and(|s| id <= s.outer_fn_id_max);
        if captured_outer {
            let is_linear = self.linear(&ty);
            let is_moved = mv && self.is_moved_ty(&ty);
            let is_var = self.vars[idx].is_var || self.vars[idx].is_varparam;
            let is_varparam = self.vars[idx].is_varparam;
            let is_plain_scalar = matches!(self.resolve(&ty), Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Width(_));
            let is_borrow = matches!(self.resolve(&ty), Ty::Borrow(_) | Ty::Slice(_));
            let arena_reg = self.arena_in(&ty);
            let arena_rname = arena_reg
                .and_then(|r| self.arenas.get(r).map(|a| a.0.clone()))
                .unwrap_or_else(|| "arena".to_string());
            let is_unique_cap = self.is_moved_ty(&ty) || self.holds_unique(&ty) || self.vars[idx].fn_once;
            let var_once_fn = self.vars[idx].fn_once;
            let mut defer_errs: Vec<(Option<&'static str>, String, Option<&'static str>)> = Vec::new();
            if is_linear {
                defer_errs.push((
                    Some("E0107"),
                    format!("cannot capture resource `{}` in a closure; resources cannot cross closure boundaries (R-OWN-7)", name),
                    None,
                ));
            }
            let mut reported_esc_borrow = false;
            for scope in &mut self.capture_stack {
                if id <= scope.outer_fn_id_max {
                    let esc = scope.escaping;
                    let entry = scope.captures.entry(id).or_insert_with(|| CaptureEntry {
                        id,
                        name: name.to_string(),
                        ty: ty.clone(),
                        is_var,
                        moved: false,
                        mutated: false,
                        once_fn: var_once_fn,
                        consumed_in_body: false,
                    });
                    if esc {
                        if !reported_esc_borrow {
                            if is_varparam && !is_plain_scalar {
                                defer_errs.push((
                                    Some("E0103"),
                                    format!("`{}` is a var parameter; it cannot be captured by an escaping closure (R-VAR-3)", name),
                                    None,
                                ));
                                reported_esc_borrow = true;
                            } else if is_borrow {
                                defer_errs.push((
                                    Some("E0103"),
                                    format!("cannot capture borrow `{}` in an escaping closure; own or copy the value instead (R-OWN-3)", name),
                                    None,
                                ));
                                reported_esc_borrow = true;
                            } else if arena_reg.is_some() {
                                defer_errs.push((
                                    Some("E0202"),
                                    format!("a value of arena `{}` is captured in an escaping closure (R-REG-2)", arena_rname),
                                    Some(ARENA_REWRITES),
                                ));
                                reported_esc_borrow = true;
                            }
                        }
                        if !is_linear && is_unique_cap {
                            if mv && entry.consumed_in_body {
                                defer_errs.push((
                                    Some("E0102"),
                                    format!("`{}` was already moved inside this closure (R-OWN-2)", name),
                                    None,
                                ));
                            }
                            if mv {
                                entry.consumed_in_body = true;
                            }
                            entry.moved = true;
                        }
                    } else if !is_linear && is_moved {
                        if !entry.moved {
                            defer_errs.push((
                                Some("E0106"),
                                format!("cannot move captured unique value `{}` out of a non-escaping closure; pass it by borrow instead (R-OWN-6)", name),
                                None,
                            ));
                        }
                        entry.moved = true;
                    }
                    if var_once_fn {
                        entry.once_fn = true;
                    }
                }
            }
            for (code, msg, help) in defer_errs {
                if let (Some(c), Some(h)) = (code, help) {
                    self.err_help(line, c, msg, h);
                } else {
                    self.err(line, code, msg);
                }
            }
        }
        if let Some(moved_at) = self.moved.get(&id).copied() {
            self.report_use_after_move(id, name, &ty, moved_at, line);
        } else if let Some(moved_at) = self.open_moved.get(&id).copied() {
            if self.can_become_moved_ty(&ty) {
                self.open_move_uses.push((id, name.to_string(), ty.clone(), moved_at, line));
            } else {
                self.open_moved.remove(&id);
            }
        }
        if mv && self.vars[idx].is_varparam && !self.plain(&ty) {
            // A `var` parameter is a borrow of the caller's buffer for the call (R-VAR-3): it is never moved.
            self.err(line, Some("E0103"), format!("`{}` is a var parameter; it may not be moved, returned, stored or sent (R-VAR-3)", name));
        } else if !captured_outer && mv && (self.is_moved_ty(&ty) || self.vars[idx].fn_once) {
            self.root_check(id, "moved", line);
            self.mark_moved(id, line);
            if self.hold > 0 && self.held_owned(&ty) {
                self.temps.push((self.hold, line, self.bytes_form(&ty)));
            }
            // A `let` or parameter from before an enclosing loop cannot be assigned, so its move inside the loop is E0114
            // (R-LOP-3), even when the loop is left by a `break` after it.
            for lm in self.loop_moves.iter_mut().filter(|lm| id <= lm.start_id) {
                lm.sites.insert((id, line));
                if !self.vars[idx].is_var {
                    lm.flagged.insert((id, line));
                }
            }
        } else if mv && self.can_become_moved_ty(&ty) {
            if !self.open_moved.contains_key(&id) && !self.moved.contains_key(&id) {
                self.open_moved.insert(id, line);
                for lm in self.loop_moves.iter_mut().filter(|lm| id <= lm.start_id) {
                    lm.open_sites.insert((id, line));
                    if !self.vars[idx].is_var {
                        lm.open_flagged.insert((id, line));
                    }
                }
            }
        } else if mv && self.hold > 0 && self.held_owned(&ty) {
            // Lane 441 (D3, B-860): a name that holds a `Result` or `Option` with an owned part next to a `Cell` or a handle is not
            // an owning Result (no match moves it, so it is not tracked as moved), but passing it on takes it out of the frame that
            // the cancel unwind frees, as the moved name above: it is a frame temporary until the call consumes it.
            self.temps.push((self.hold, line, self.bytes_form(&ty)));
        }
        // Lane 530 (B-1295, D1): a `borrow` parameter whose type holds a `Cell` is a root in its own body, as a local holder is: a `get`
        // view of its cell, and a `set` through it, then meet at R-VAR-4. Its own `roots` stay empty (it is no `let` borrow of anything).
        // Lane 897 (B-1983): a `let` alias of a `Cell` field keeps its holder's roots (set by the `let` arm), so a view of the alias is
        // a view of the holder and a `set` through the holder ends it.
        let cell_alias = !self.vars[idx].is_param && matches!(self.resolve(&ty), Ty::Cell(_)) && !self.vars[idx].roots.is_empty();
        let roots = if cell_alias {
            self.vars[idx].roots.clone()
        } else if !matches!(self.resolve(&ty), Ty::Borrow(_)) || (self.vars[idx].is_param && self.holds_cell_in(&ty, &mut HashSet::new())) {
            BTreeSet::from([id])
        } else {
            self.vars[idx].roots.clone()
        };
        let mut out = self.mk(ty, srcs);
        out.roots = roots;
        out.fn_once = self.vars[idx].fn_once;
        out.fn_not_send = self.vars[idx].fn_not_send.clone();
        out.fn_non_idemp = self.vars[idx].fn_non_idemp.clone();
        out.fn_is_idemp = self.vars[idx].fn_is_idemp;
        out
    }

    // ----- functions -----

    fn check_fn(&mut self, f: &FnDef) {
        // Lane 035 S1: a generic body sees its type parameters, and the signatures of its bounds' methods as `Trait::m[T]`.
        let eff_vars = fn_declared_eff_vars(f);
        self.eff_vars_in_scope = eff_vars.clone();
        self.tparams_in_scope = f.tparams.iter().filter(|t| !eff_vars.contains(&t.name)).map(|t| t.name.clone()).collect();
        self.tbounds = f.tparams.iter().filter(|t| !eff_vars.contains(&t.name)).map(|t| (t.name.clone(), t.bounds.clone())).collect();
        self.pending_lambdas.clear();
        self.pending_spawn_insts.clear();
        self.cur_fn_needs_converts.clear();
        self.pending_send_fn_args.clear();
        self.capture_stack.clear();
        self.last_lambda_var_caps.clear();
        self.tmp_lam_caps.clear();
        self.in_non_escaping_arg = false;
        self.expected_fn = None;
        self.in_flat_map_cb = false;
        self.iter_bound_sites.clear();
        self.iter_vec_elem_sites.clear();
        self.iter_err_sites.clear();
        self.iter_ctx_err_sites.clear();
        self.for_srcs.clear();
        for tp in &f.tparams {
            if eff_vars.contains(&tp.name) {
                continue;
            }
            for b in &tp.bounds {
                for m in self.trait_fns.get(b).cloned().unwrap_or_default() {
                    // B-740: the method's own type parameters are in scope while its signature is converted.
                    let outer_tp = self.tparams_in_scope.clone();
                    self.tparams_in_scope.extend(m.tparams.iter().map(|t| t.name.clone()));
                    // lane 282: a `var T` parameter of a trait method keeps its mode at a call through a bound (`w: var Bytes`).
                    let var_params: Vec<bool> = m.params.iter().map(|p| p.ty.name == "var").collect();
                    // G3 (DECISIONS 117.38): the parameters and read flags come from the declaration normalised, `Self` read as the
                    // type parameter, so a marked declaration means the same here as in a direct call. As written when it does not
                    // normalise (its error is the trait's).
                    let self_ty = crate::parser::Type { name: tp.name.clone(), args: Vec::new(), source: None, region: None };
                    let outer: Vec<String> = f.tparams.iter().map(|t| t.name.clone()).collect();
                    let norm = if m.read_default { self.normalised_decl_as(&m, &self_ty, &outer) } else { None };
                    // A parameter written `Self` besides the receiver stays a copy here, as the instance `Trait::m[C]` of a counted
                    // implementor declares it; reading it would pass a borrow where that instance wants a copy.
                    let plain_self: Vec<bool> = m.params.iter().enumerate().map(|(i, p)| i > 0 && p.ty.name == "Self" && p.ty.args.is_empty()).collect();
                    let reads: Vec<bool> = match &norm {
                        Some(nd) => nd.params.iter().zip(&plain_self).map(|(p, ps)| p.read && !ps).collect(),
                        None => vec![false; m.params.len()],
                    };
                    let read_unique_dyn: Vec<bool> = match &norm {
                        Some(nd) => nd.params.iter().zip(&plain_self).map(|(p, ps)| !ps && is_read_unique_dyn_ast(&p.ty)).collect(),
                        None => vec![false; m.params.len()],
                    };
                    let params: Vec<(String, Ty)> = norm
                        .as_ref()
                        .map_or(&m, |nd| nd)
                        .params
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let ty = if norm.is_some() && !plain_self[i] { p.ty.clone() } else { subst_self(&m.params[i].ty, &tp.name) };
                            let is_var = ty.name == "var";
                            let ty = if is_var { ty.args.first().cloned().unwrap_or(ty) } else { ty };
                            let converted = if is_var && ty.name == "Slice" && !ty.args.is_empty() {
                                self.conv_typed_slice(&ty, f.line, true)
                            } else {
                                self.conv(&ty, true, f.line)
                            };
                            (p.name.clone(), converted)
                        })
                        .collect();
                    let ret = match &m.ret {
                        Some(t) => self.conv(&subst_self(t, &tp.name), true, f.line),
                        None => Ty::Unit,
                    };
                    // lane 035 review (batch A): the trait's declared `borrow[p]` result source, as a concrete call has (E0118).
                    let ret_src = decl_ret_src(&m.ret);
                    self.tparams_in_scope = outer_tp;
                    let sig = Sig {
                        params,
                        reads,
                        read_unique_dyn,
                        var_params,
                        ret,
                        ret_src,
                        tparams: Vec::new(),
                        idempotent_fn_params: Vec::new(),
                        needs_converts: Vec::new(),
                    };
                    self.sigs.insert(format!("{}::{}[{}]", b, m.name, tp.name), sig);
                }
            }
        }
        let sig = self.sigs[&f.name].clone();
        self.cur_ret = sig.ret.clone();
        self.cur_ret_src = sig.ret_src.clone();
        self.cur_is_result = matches!(sig.ret, Ty::Result(..));
        self.vars.clear();
        self.moved.clear();
        self.move_log.clear();
        self.open_moved.clear();
        self.open_move_uses.clear();
        self.open_loop_moves.clear();
        self.reads.clear();
        self.changes.clear();
        self.set_by.clear();
        self.cell_set_reported.clear();
        self.param_sets.clear();
        self.view_lent.clear();
        self.tick = 0;
        self.temps.clear();
        self.fn_first_id = self.next_id;
        self.fn_first_subst = self.subst.len();
        self.hold = 0;
        self.lift = 0;
        self.held.clear();
        self.arms = Rc::new(Vec::new());
        self.branches = 0;
        self.pending.clear();
        self.field_group.clear();
        self.loops.clear();
        self.withs.clear();
        self.regions.clear();
        self.cur_fn = f.name.clone();
        self.cur_is_method = f.impl_method;
        self.try_scope.clear();
        for (i, (name, ty)) in sig.params.iter().enumerate() {
            let srcs: Srcs = if matches!(ty, Ty::Borrow(_)) {
                BTreeSet::from([name.clone()])
            } else {
                BTreeSet::new()
            };
            self.push_var(name, ty.clone(), srcs, false, f.line);
            self.vars.last_mut().unwrap().is_varparam = sig.var_params.get(i).copied().unwrap_or(false);
            self.vars.last_mut().unwrap().read = sig.reads.get(i).copied().unwrap_or(false);
            self.vars.last_mut().unwrap().is_param = true;
            self.vars.last_mut().unwrap().fn_is_idemp = sig.idempotent_fn_params.get(i).copied().unwrap_or(false);
        }
        let v = self.block(&f.body, true);
        let line = f.body.tail.as_ref().map_or(f.line, |t| t.line);
        // Parameters outlive the body block, so an unclosed resource parameter is caught here.
        self.check_leaks(f.line, 0);
        self.check_return(&v, line);
        self.finish_fn();
        let needs_convs = std::mem::take(&mut self.cur_fn_needs_converts);
        if !needs_convs.is_empty() {
            if let Some(s) = self.sigs.get_mut(&f.name) {
                s.needs_converts = needs_convs;
            }
        }
        self.tparams_in_scope.clear();
        self.tbounds.clear();
        self.eff_vars_in_scope.clear();
    }

    fn ty_to_inst_ast_type(&self, t: &Ty) -> Type {
        match self.zonk(t) {
            Ty::Unique(x) => match self.resolve(&x) {
                Ty::Vec(_) | Ty::Receiver(_) => self.ty_to_ast_type(&x),
                Ty::Named(ref n, _) if n == "Bytes" || self.is_unique_name(n) => self.ty_to_ast_type(&x),
                _ => self.ty_to_ast_type(&Ty::Unique(x)),
            },
            other => self.ty_to_ast_type(&other),
        }
    }

    fn check_inst_converts(&mut self, callee: &str, tparams: &[(String, Vec<String>)], concrete_tys: &[Ty], line: usize) {
        let Some(reqs) = self.sigs.get(callee).map(|s| s.needs_converts.clone()) else {
            return;
        };
        if reqs.is_empty() {
            return;
        }
        let map: HashMap<String, Ty> = tparams
            .iter()
            .zip(concrete_tys.iter())
            .map(|((n, _), t)| (n.clone(), t.clone()))
            .collect();
        for (from_ty, to_tp, _) in reqs {
            let cf = erase(&subst_ty(&from_ty, &map));
            let ct = erase(&map.get(&to_tp).cloned().unwrap_or(Ty::Param(to_tp.clone())));
            if matches!(cf, Ty::Param(_) | Ty::Var(_)) || matches!(ct, Ty::Param(_) | Ty::Var(_)) {
                continue;
            }
            let ok = match (conv_key(&cf), conv_key(&ct)) {
                (Some(a), Some(b)) => self.converts.contains_key(&(a, b)),
                _ => false,
            };
            if !ok {
                self.err(
                    line,
                    Some("E0503"),
                    format!("no `impl Convert[{}, {}]` required by `{}` (R-RES-3)", self.show(&cf), self.show(&ct), callee),
                );
            }
        }
    }

    /// The type arguments of each generic call in the body (lane 035 S1): each must have an impl of every bound of its
    /// parameter (E0601), or be a type parameter of this function with the same bounds (E0605). The arguments are
    /// written into the call's site, which `mono.rs` reads.
    fn check_insts(&mut self) {
        for p in std::mem::take(&mut self.pending_insts) {
            let mut targs: Vec<Type> = Vec::new();
            let mut concrete_tys: Vec<Ty> = Vec::new();
            let mark = if p.explicit { Some(crate::parser::EXPLICIT_TYPE_ARG.to_string()) } else { None };
            let mut ok = true;
            for (i, v) in p.vars.iter().enumerate() {
                let (tp, bounds) = &p.tparams[i];
                let t = self.zonk(v);
                concrete_tys.push(t.clone());
                // R-REG-2: a type that mentions a region is not a type argument of a user function (its body is checked once).
                if let Some(r) = self.arena_in(&t) {
                    let name = self.arena_name(r);
                    self.err_help(p.line, "E0202", format!("a value of arena `{}` is passed for the type parameter `{}`; a type that mentions an arena is not a type argument (R-REG-2)", name, tp), ARENA_REWRITES);
                    ok = false;
                    continue;
                }
                if let Ty::Param(q) = &t {
                    let own = self.tbounds.iter().find(|(n, _)| n == q).map(|(_, b)| b.clone()).unwrap_or_default();
                    for b in bounds.iter().filter(|b| !own.contains(b)) {
                        self.err(p.line, Some("E0605"), format!("`{}` is passed for `{}`, which needs `{}`, a bound `{}` does not have (R-TRT-5)", q, tp, b, q));
                        ok = false;
                    }
                    targs.push(Type { name: q.clone(), args: Vec::new(), source: mark.clone(), region: None });
                    continue;
                }
                if bounds.iter().any(|b| b == "Send") {
                    if !self.send_check(&t, p.line, &format!("passed for `Send`-bounded `{}`", tp)) {
                        ok = false;
                    }
                    let known: Vec<String> = bounds.iter().filter(|b| *b != "Send" && self.trait_decls.contains_key(b.as_str())).cloned().collect();
                    if known.is_empty() {
                        let mut ast_t = self.ty_to_inst_ast_type(&t);
                        if p.explicit {
                            crate::parser::mark_explicit_type_arg(&mut ast_t);
                        }
                        targs.push(ast_t);
                        continue;
                    }
                }
                if matches!(&t, Ty::Fn { .. }) && bounds.is_empty() {
                    let mut ast_t = self.ty_to_ast_type(&t);
                    if p.explicit {
                        crate::parser::mark_explicit_type_arg(&mut ast_t);
                    }
                    targs.push(ast_t);
                    continue;
                }
                let Some(key) = impl_key(&t) else {
                    let shown = self.show(&t);
                    // lane 459 (B-1043, D4): say what is wrong with the type argument, bounded or not; the trait list is never printed.
                    if matches!(&t, Ty::Unique(x) if impl_key(x).is_some()) {
                        // A `borrow` parameter strips the `unique` before its type variable is bound, so a `unique` type argument comes
                        // from an `own` parameter: a generic body may copy a `T`, and a unique instance would copy its buffer (R-TRT-5).
                        self.err(
                            p.line,
                            Some("E0601"),
                            format!("a `unique` value (`{}`) cannot be passed for the type parameter `{}` of an `own` parameter or named by a result, because the body may copy a `{}` (R-TRT-5); take the parameter as `borrow` or pass a counted type", shown, tp, tp),
                        );
                    } else if matches!(&t, Ty::Borrow(_)) {
                        self.err(
                            p.line,
                            Some("E0601"),
                            format!("a `borrow` view (`{}`) cannot bind the owned type parameter `{}` (R-TRT-5); declare the parameter `borrow {}` or pass an owned value", shown, tp, tp),
                        );
                    } else {
                        // A `unique` Vec (or any `unique` type that has no impl key under the wrapper) is named without the wrapper:
                        // `borrow` would not help, since no `impl` can name the type itself.
                        let bare = if let Ty::Unique(x) = &t { self.show(x) } else { shown.clone() };
                        self.err(
                            p.line,
                            Some("E0601"),
                            format!("no `impl` can name `{}`; an `impl` is allowed for a named type and for Int, Float, Bool, Str, Bytes and the integer widths (R-TRT-1)", bare),
                        );
                    }
                    ok = false;
                    continue;
                };
                let known: Vec<String> = bounds.iter().filter(|b| *b != "Send" && self.trait_decls.contains_key(b.as_str())).cloned().collect();
                for b in &known {
                    if !self.trait_impls.contains(&(b.clone(), key.clone())) {
                        self.err(p.line, Some("E0601"), format!("trait `{}` is not implemented for `{}` (R-TRT-1)", b, key));
                        ok = false;
                    }
                }
                targs.push(Type { name: key, args: Vec::new(), source: mark.clone(), region: None });
            }
            if ok {
                *p.site.borrow_mut() = Some(targs);
                self.check_inst_converts(&p.callee, &p.tparams, &concrete_tys, p.line);
            }
        }
        for (callee, vars, tparams, line) in std::mem::take(&mut self.pending_spawn_insts) {
            let mut concrete_tys = Vec::with_capacity(vars.len());
            for (i, v) in vars.iter().enumerate() {
                let (tp, bounds) = &tparams[i];
                let t = self.zonk(v);
                concrete_tys.push(t.clone());
                if let Some(r) = self.arena_in(&t) {
                    let name = self.arena_name(r);
                    self.err_help(line, "E0202", format!("a value of arena `{}` is passed for `{}` in `spawn` (R-REG-2)", name, tp), ARENA_REWRITES);
                    continue;
                }
                if let Ty::Param(q) = &t {
                    let own = self.tbounds.iter().find(|(n, _)| n == q).map(|(_, b)| b.clone()).unwrap_or_default();
                    for b in bounds.iter().filter(|b| !own.contains(b)) {
                        self.err(line, Some("E0605"), format!("`{}` is passed for `{}`, which needs `{}`, a bound `{}` does not have (R-TRT-5)", q, tp, b, q));
                    }
                    continue;
                }
                if bounds.iter().any(|b| b == "Send") {
                    self.send_check(&t, line, "captured by spawn");
                }
            }
            self.check_inst_converts(&callee, &tparams, &concrete_tys, line);
        }
    }

    fn check_converts(&mut self) {
        for p in std::mem::take(&mut self.pending_converts) {
            let ee = erase(&self.zonk(&p.arg_ty));
            let cc = erase(&self.zonk(&p.ret_ty));
            if !self.tparams_in_scope.is_empty() {
                if let Ty::Param(tp) = &cc {
                    self.cur_fn_needs_converts.push((ee.clone(), tp.clone(), p.line));
                    *p.site.borrow_mut() = Some(vec![Type {
                        name: "__defer_convert".to_string(),
                        args: vec![self.ty_to_inst_ast_type(&ee), self.ty_to_inst_ast_type(&cc)],
                        source: None,
                        region: None,
                    }]);
                    continue;
                }
            }
            if matches!(&cc, Ty::Var(_)) {
                self.err_help(
                    p.line,
                    "E0503",
                    format!(
                        "multiple `Convert` impls apply to `{}`; write the target error type (R-RES-3)",
                        self.show(&p.arg_ty)
                    ),
                    "annotate the binding, e.g. `let e: TargetErr = convert(...)`",
                );
                continue;
            }
            let key = match (conv_key(&ee), conv_key(&cc)) {
                (Some(a), Some(b)) => self.converts.get(&(a, b)).cloned(),
                _ => None,
            };
            if let Some(conv_fn) = key {
                if let (Some(r), true) = (p.arena, self.holds_arena_memory(&ee)) {
                    let rname = self.arena_name(r);
                    self.err_help(
                        p.line,
                        "E0202",
                        format!("a value of arena `{}` is passed by value to `convert`; it escapes its arena (R-REG-2, R-RES-3)", rname),
                        ARENA_REWRITES,
                    );
                }
                if let Some(sig) = self.sigs.get(&conv_fn).cloned() {
                    if let Some((_, pty)) = sig.params.first() {
                        if p.from_field && matches!(self.resolve(pty), Ty::Unique(_)) {
                            self.err(
                                p.line,
                                Some("E0110"),
                                "a unique field read is a borrow, not a move; destructure its owner to take the field out (R-OWN-11)".to_string(),
                            );
                        } else {
                            self.coerce_at(&p.arg_ty, pty, p.line, CoercePos::Param, p.read_src.as_deref());
                        }
                    }
                    *p.site.borrow_mut() = Some(vec![Type { name: conv_fn, args: Vec::new(), source: None, region: None }]);
                }
            } else {
                self.err(
                    p.line,
                    Some("E0503"),
                    format!("no Convert[{}, {}] for `convert` (R-RES-3)", self.show(&ee), self.show(&cc)),
                );
            }
        }
    }

    /// Default unconstrained integer literals to `Int`, then range-check the constant integer
    /// expressions of the function against their resolved types (R-RES-5).
    fn finish_fn(&mut self) {
        let mut ints: Vec<usize> = self.int_vars.iter().copied().collect();
        ints.sort_unstable();
        for v in ints {
            if self.subst[v].is_none() {
                self.subst[v] = Some(Ty::Int);
            }
        }
        for v in self.fn_first_subst..self.subst.len() {
            if self.subst[v].is_some() {
                let r = self.resolve_compress(&Ty::Var(v));
                if r != Ty::Var(v) {
                    self.subst[v] = Some(r);
                }
            }
        }
        self.check_insts();
        self.finalize_lambdas();
        self.check_iter_pending();
        self.check_converts();
        self.recheck_wrapper_sites();
        self.recheck_vec_sites();
        for (ty, line) in std::mem::take(&mut self.eq_param_sites) {
            let z = self.zonk(&ty);
            if let Some(p) = self.uncomparable_param_in(&z) {
                self.param_operation(&p, line);
            }
        }
        self.recheck_join_sites();
        self.recheck_nested_sites();
        self.promote_open_moves();
        self.recheck_open_move_uses();
        self.recheck_open_loop_moves();
        // B-923: a `var` whose type was open at its declaration is tested again now that the function fixed it.
        for (name, id, ty, line) in std::mem::take(&mut self.open_vars) {
            let ty = self.zonk(&ty);
            if !self.plain(&ty) && !self.is_bytes_owned(&ty) && !self.owned_record(&ty) {
                self.var_not_plain(&name, &ty, line);
                self.poison_e0118(id, line);
            }
        }
        for (site, ty) in std::mem::take(&mut self.widths) {
            let t = match self.zonk(&ty) {
                Ty::Width(w) => int_ty(w),
                Ty::Float => IntTy::Float,
                _ => IntTy::Int,
            };
            *site.borrow_mut() = t;
        }
        for (ty, line, op) in std::mem::take(&mut self.int_only) {
            if self.zonk(&ty) == Ty::Float {
                self.err(line, Some("E1401"), format!("{} works on whole numbers, not on Float", op));
            }
        }
        for (val, ty, line) in std::mem::take(&mut self.pending) {
            let range = match self.zonk(&ty) {
                Ty::Int => Some(("Int".to_string(), (i64::MIN as i128, i64::MAX as i128))),
                Ty::Width(w) => Some((w.name().to_string(), w.range())),
                _ => None,
            };
            if let Some((name, (lo, hi))) = range {
                if val < lo || val > hi {
                    self.err_help(
                        line,
                        "E0505",
                        format!("integer overflow: {} does not fit in {} (R-RES-5)", val, name),
                        "use a smaller number, or a type that holds more (`Int` is the widest everyday type)",
                    );
                }
            }
        }
        self.int_vars.clear();
        self.no_float.clear();
    }

    /// The constant value of an integer expression built from literals only (R-RES-5, DECISIONS 103.61: a name bound by
    /// `let` is not folded, so an overflow through a name is a run-time stop). `None` when not constant or beyond `i128`.
    fn const_of(&self, e: &Expr) -> Option<i128> {
        match &e.kind {
            ExprKind::Int(n, _) => Some(*n as i128),
            ExprKind::Neg(inner, _) => self.const_of(inner)?.checked_neg(),
            ExprKind::Binary { op, lhs, rhs, .. } => {
                let a = self.const_of(lhs)?;
                let b = self.const_of(rhs)?;
                match op {
                    BinOp::Add => a.checked_add(b),
                    BinOp::Sub => a.checked_sub(b),
                    BinOp::Mul => a.checked_mul(b),
                    // A zero divisor is a run-time error, so it is not a constant (R-OPS-1).
                    BinOp::Div => if b == 0 { None } else { a.checked_div(b) },
                    BinOp::Rem => if b == 0 { None } else { a.checked_rem(b) },
                    BinOp::BitAnd => Some(a & b),
                    BinOp::BitOr => Some(a | b),
                    BinOp::BitXor => Some(a ^ b),
                    // Shifts and `~` depend on the width, which is known only after checking (R-OPS-4).
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Returned values: a borrow is allowed only from the parameter the signature names (R-OWN-4);
    /// any other borrow escapes the call (R-OWN-3).
    fn check_return(&mut self, v: &V, line: usize) {
        if self.raw_use(v, line, "returned") {
            return;
        }
        if self.is_iter_ty(&v.ty) && !self.in_flat_map_cb {
            self.err_e1417(line);
            return;
        }
        // R-REG-2: a value of an arena never leaves a function (no signature names an arena, R-REG-3).
        if let Some(r) = self.arena_in(&v.ty) {
            self.err_help(line, "E0202", format!("a value of arena `{}` is returned from its arena (R-REG-2)", self.arena_name(r)), ARENA_REWRITES);
            return;
        }
        let vt = self.resolve(&v.ty);
        let ret = self.cur_ret.clone();
        match (&vt, &ret) {
            (Ty::Borrow(inner), Ty::Borrow(rinner)) => {
                // Lane 918 (B-2198): a unique field is read as `borrow F` and a signature writes `borrow unique F`: the same borrow.
                let strip = |t: Ty| if let Ty::Unique(x) = t { *x } else { t };
                let (inner, rinner) = (strip(self.resolve(inner)), strip(self.resolve(rinner)));
                self.unify_or_err(&inner, &rinner, line);
                if let Some(s) = self.cur_ret_src.clone() {
                    for src in &v.srcs {
                        if *src == LOCAL {
                            self.err_help(line, "E0104", format!("returns a borrow of a local value, but the signature names `{}` (R-OWN-4)", s), &format!("return an owned value, or borrow from the parameter `{}`", s));
                        } else if *src != s {
                            self.err_help(line, "E0104", format!("returns a borrow of `{}`, but the signature names `{}` (R-OWN-4)", src, s), &format!("name `{}` in the signature, or return a borrow of `{}`", src, s));
                        }
                    }
                }
            }
            (Ty::Borrow(_), _) => match self.read_src(v) {
                Some(n) => self.err_help(
                    line,
                    "E0103",
                    format!("`{n}` is only read here; write `own {n}` to keep it (R-OWN-3)"),
                    &format!("write `own {n}`"),
                ),
                None => self.err(
                    line,
                    Some("E0103"),
                    "a borrow is returned from its function; it escapes the call (R-OWN-3)".to_string(),
                ),
            },
            _ => self.coerce_v(v, &ret, line),
        }
    }

    fn block(&mut self, b: &Block, mv: bool) -> V {
        let mark = self.vars.len();
        let mut diverges = false;
        for s in &b.stmts {
            match s {
                Stmt::Let { name, ty, value, line } => {
                    if name.starts_with("__for_src#") {
                        let pre_lends = self.lent_roots(value);
                        let v = self.expr(value, false);
                        let view = self.view_lends(value, &v);
                        let mut roots = pre_lends;
                        for r in view {
                            if !roots.iter().any(|(id, _)| *id == r.0) {
                                roots.push(r);
                            }
                        }
                        let (elem_ty, idx2_ty, mut src_roots, srcs) = self.for_src_prepare(value, &v, *line);
                        for id in src_roots.drain(..) {
                            if !roots.iter().any(|(x, _)| *x == id) {
                                let nm = self.vars.iter().rev().find(|vr| vr.id == id).map_or_else(String::new, |vr| vr.name.clone());
                                roots.push((id, nm));
                            }
                        }
                        let bind_ty = match &idx2_ty {
                            Some(a) => iter2_ty(a.clone(), elem_ty.clone()),
                            None => iter_ty(elem_ty.clone()),
                        };
                        self.for_srcs.insert(
                            name.clone(),
                            ForSrcInfo { elem_ty, idx2_ty, used_idx: false, roots: roots.clone(), srcs: srcs.clone() },
                        );
                        self.push_var(name, bind_ty, srcs, true, *line);
                        self.vars.last_mut().unwrap().roots = roots.into_iter().map(|(id, _)| id).collect();
                        continue;
                    }
                    self.at_field(value, "`let` of");
                    let is_tmp_lam = name.starts_with("tmp#")
                        && matches!(&value.kind, ExprKind::Call { name: ln, .. } if ln.starts_with("__lam#"));
                    let v = if is_tmp_lam {
                        let prev = self.in_non_escaping_arg;
                        self.in_non_escaping_arg = true;
                        let out = self.expr(value, true);
                        self.in_non_escaping_arg = prev;
                        let caps = std::mem::take(&mut self.last_lambda_var_caps);
                        self.tmp_lam_caps.insert(name.clone(), caps);
                        out
                    } else {
                        let prev_exp = self.expected_fn.take();
                        if let Some(t) = ty.as_ref().filter(|t| t.name == "fn") {
                            if let Ty::Fn { params, param_vars, ret, effects } = self.conv(t, true, *line) {
                                self.expected_fn = Some((params, param_vars, *ret, effects));
                            }
                        }
                        let out = self.expr(value, true);
                        self.expected_fn = prev_exp;
                        out
                    };
                    if let Some(t) = ty {
                        self.check_written_regions(t, *line);
                    }
                    let bind = match ty {
                        Some(t) => {
                            let at = self.conv(t, true, *line);
                            self.coerce_written(&v, &at, *line)
                        }
                        None => {
                            self.cell_get_owner_check(&v, *line);
                            self.commit_whole(&v.ty);
                            self.open_vec_check(&v.ty, *line);
                            v.ty.clone()
                        }
                    };
                    if !name.starts_with("tmp#") && self.is_iter_ty(&bind) {
                        self.err_e1417(*line);
                    }
                    let srcs = if matches!(self.resolve(&bind), Ty::Borrow(_)) { v.srcs.clone() } else { BTreeSet::new() };
                    let srcs = self.norm(&bind, srcs);
                    // Lane 897 (B-1983): a `Cell` is a handle on its holder's field, so a `let` alias of it keeps the holder's roots.
                    let is_cell_bind = matches!(self.resolve(&bind), Ty::Cell(_));
                    let roots = if matches!(self.resolve(&bind), Ty::Borrow(_)) || is_cell_bind { v.roots.clone() } else { BTreeSet::new() };
                    self.push_var(name, bind, srcs, true, *line);
                    let vr = self.vars.last_mut().unwrap();
                    vr.roots = roots;
                    vr.fn_once = v.fn_once;
                    vr.fn_not_send = v.fn_not_send.clone();
                    vr.fn_non_idemp = v.fn_non_idemp.clone();
                    vr.fn_is_idemp = v.fn_is_idemp;
                }
                Stmt::Expr(e) => {
                    // Evaluated as a move: a resource named here is consumed and dropped.
                    self.narrow_pos = matches!(e.kind, ExprKind::If { .. });
                    let v = self.expr(e, true);
                    self.narrow_pos = false;
                    if self.is_iter_ty(&v.ty) {
                        self.err_e1417(e.line);
                    }
                    if matches!(self.resolve(&v.ty), Ty::Result(..)) {
                        self.err(
                            e.line,
                            Some("E0504"),
                            "unused Result; consume it with `?` or write `discard` (R-RES-4)".to_string(),
                        );
                    }
                    if self.linear(&v.ty) {
                        self.err_help(e.line, "E0107", "a resource is dropped without being closed (R-OWN-7)".to_string(), "call `close()` on the value instead of discarding it");
                    }
                }
                Stmt::Discard(e) => {
                    self.at_field(e, DISCARD_AT);
                    let v = self.expr(e, true);
                    if self.is_iter_ty(&v.ty) {
                        self.err_e1417(e.line);
                    }
                    if self.linear(&v.ty) {
                        self.err_help(e.line, "E0107", "a resource is dropped without being closed (R-OWN-7)".to_string(), "call `close()` on the value instead of discarding it");
                    }
                }
                Stmt::Assign { base, path, value, line } => self.assign(base, path, value, *line),
                Stmt::IndexAssign { base, vec_path, index, path, value, line } => self.index_assign(base, vec_path, index, path, value, *line),
                Stmt::Var { name, ty, value, line } => self.var_decl(name, ty.as_ref(), value, *line),
                Stmt::SetVar { name, value, line } => self.set_var(name, value, *line),
                Stmt::While { cond, body, line } => {
                    let mark = self.temps.len();
                    self.while_stmt(cond, body, *line);
                    self.release_lifted(mark);
                }
                Stmt::Break(line) => {
                    self.break_stmt(*line);
                    diverges = true;
                }
                Stmt::Continue(line) => {
                    self.continue_stmt(*line);
                    diverges = true;
                }
                Stmt::LetFields { ty, fields, rest, value, line } => self.let_fields(ty, fields, *rest, value, *line),
                Stmt::LetPair { tx, rx, value, line } => {
                    // `let (tx, rx) = channel(n, p)` or `WatchPair`/`OneshotPair`/`BroadcastPair`.
                    let v = self.expr(value, true);
                    let el = self.fresh();
                    let mut left_ty = Ty::Sender(Box::new(el.clone()));
                    let mut right_ty = Ty::Unique(Box::new(Ty::Receiver(Box::new(el.clone()))));
                    match self.without_modes(&v.ty) {
                        Ty::Var(_) | Ty::Never | Ty::Channel(_) => self.unify_or_err(&v.ty, &Ty::Channel(Box::new(el.clone())), *line),
                        Ty::Named(n, args) if self.is_syncx_builtin(&n) && args.len() == 1 && matches!(n.as_str(), "WatchPair" | "OneshotPair" | "BroadcastPair") => {
                            let inner_el = args[0].clone();
                            match n.as_str() {
                                "WatchPair" => {
                                    left_ty = Ty::Named("WatchTx".to_string(), vec![inner_el.clone()]);
                                    right_ty = Ty::Named("WatchRx".to_string(), vec![inner_el]);
                                }
                                "OneshotPair" => {
                                    left_ty = Ty::Unique(Box::new(Ty::Named("OneshotTx".to_string(), vec![inner_el.clone()])));
                                    right_ty = Ty::Unique(Box::new(Ty::Named("OneshotRx".to_string(), vec![inner_el])));
                                }
                                _ => {
                                    left_ty = Ty::Named("BroadcastTx".to_string(), vec![inner_el.clone()]);
                                    right_ty = Ty::Unique(Box::new(Ty::Named("BroadcastRx".to_string(), vec![inner_el])));
                                }
                            }
                        }
                        _ => {
                            let found = self.show_plain(&v.ty);
                            self.err_help(*line, "E1401", format!("type mismatch: `let ({}, {}) = e` binds a channel pair, found {} (R-TYP-4)", tx, rx, found), crate::parser::STRUCT_FORM_FIX);
                        }
                    }
                    if tx != "_" && tx == rx {
                        self.err_help(
                            *line,
                            "E1403",
                            format!("binder `{}` is bound more than once in `let ({}, {})` (R-TYP-4)", tx, tx, rx),
                            "give the two channel ends distinct names, or write `_` for an unused end",
                        );
                        self.push_var(tx, left_ty, BTreeSet::new(), true, *line);
                    } else {
                        self.push_var(tx, left_ty, BTreeSet::new(), true, *line);
                        self.push_var(rx, right_ty, BTreeSet::new(), true, *line);
                    }
                }
                Stmt::Return(e, _) => {
                    self.at_field(e, "`return` of");
                    let v = self.expr(e, true);
                    self.check_return(&v, e.line);
                    self.check_leaks(e.line, 0);
                    // R-OWN-12: a close error of an open `with` here replaces the returned value, so that value may not hold a
                    // resource, and it may end a `try` around the `with` instead of the function.
                    if self.withs.iter().any(|w| !self.moved.contains_key(&w.0)) && self.linear(&v.ty) {
                        self.err_help(e.line, "E0107", "the returned value holds a resource, which a close error of an open `with` would drop (R-OWN-12, R-OWN-7)".to_string(), "close the `with` resource by hand before this `return` (`discard f.close();`)");
                    }
                    self.with_try_exits(0);
                    diverges = true;
                }
            }
        }
        let mut tail_mv = false;
        let v = match &b.tail {
            // A `spawn` in tail position drops its join handle, as a statement does (R-EFF-7: an
            // unjoined riverflow is abandoned at exit), so the block's value is Unit.
            Some(t) if matches!(t.kind, ExprKind::Spawn { .. }) => {
                self.expr(t, mv);
                let mut out = self.mk(Ty::Unit, BTreeSet::new());
                out.tail_spawn = true;
                out
            }
            Some(t) => {
                let mv = self.yield_moves(t, mv, mark);
                tail_mv = mv;
                self.narrow_pos = matches!(t.kind, ExprKind::If { .. });
                let v = self.expr(t, mv);
                self.narrow_pos = false;
                v
            }
            None => self.mk(if diverges { Ty::Never } else { Ty::Unit }, BTreeSet::new()),
        };
        // A borrow whose root is declared in this block would outlive it (R-OWN-3): check before the pop.
        if matches!(self.resolve(&v.ty), Ty::Borrow(_)) {
            if let Some(local) = self.vars[mark..].iter().find(|x| v.roots.contains(&x.id)) {
                let (name, at) = (local.name.clone(), b.tail.as_ref().map_or(0, |t| t.line));
                self.err_help(
                    at,
                    "E0104",
                    format!("a borrow of `{}`, declared in this block, is the block's value (R-OWN-3)", name),
                    "return an owned value, or borrow from a name declared outside the block",
                );
            }
        }
        // Lane 578 (D2, F-A): a tail that does not move its value still leaves the block, so an owning `Option` or `Result` field of
        // a name this block declares that it yields is a take-out (a tail that moves went through `field`'s take-out already).
        let errs_before = self.errs.len();
        if let (false, Some(t)) = (tail_mv, b.tail.as_deref()) {
            let mut reads = Vec::new();
            self.block_value_take_outs(t, mark, &mut Vec::new(), &mut reads);
            for (base, sname, fname, line) in reads {
                self.take_out(base, &sname, &fname, None, line);
            }
        }
        // Lane 894 (B-2072), lane 911 (B-2185): a non-moving read of an owning field (`lent_field`), directly or through an inner block,
        // `if` or `match`, whose root is a name this block declares, is the block's value: a borrow that outlives its owner. The E0110
        // take-out above reports a field of the local owner itself; this reports the rest (a read through a `borrow` of the owner).
        if v.lent_field && self.errs.len() == errs_before && !matches!(self.resolve(&v.ty), Ty::Borrow(_)) && self.holds_unique(&v.ty) {
            if let Some(local) = self.vars[mark..].iter().find(|x| v.lent_roots.contains(&x.id)) {
                let (name, at) = (local.name.clone(), b.tail.as_ref().map_or(0, |t| t.line));
                self.err_help(
                    at,
                    "E0104",
                    format!("a borrow of `{}`, declared in this block, is the block's value (R-OWN-3)", name),
                    "return an owned value, or borrow from a name declared outside the block",
                );
            }
        }
        self.pop_to(mark);
        v
    }

    fn mark_moved(&mut self, id: usize, line: usize) {
        if self.moved.insert(id, line).is_none() {
            self.move_log.push((id, true));
        }
    }

    fn unmark_moved(&mut self, id: usize) {
        if self.moved.remove(&id).is_some() {
            self.move_log.push((id, false));
        }
    }

    fn sync_moved_from(&mut self, log_mark: usize, old: &HashMap<usize, usize>) {
        if self.move_log.len() == log_mark {
            return;
        }
        let mut ids: Vec<usize> = self.move_log[log_mark..].iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            match (old.contains_key(&id), self.moved.contains_key(&id)) {
                (false, true) => self.move_log.push((id, true)),
                (true, false) => self.move_log.push((id, false)),
                _ => {}
            }
        }
    }

    fn moved_since(&self, pre: usize) -> Vec<usize> {
        let slice = &self.move_log[pre..];
        if slice.is_empty() {
            return Vec::new();
        }
        let mut seen: Vec<(usize, bool)> = Vec::with_capacity(slice.len());
        for &(id, added) in slice {
            if !seen.iter().any(|(x, _)| *x == id) {
                seen.push((id, added));
            }
        }
        seen.into_iter().filter(|&(id, added)| added && self.moved.contains_key(&id)).map(|(id, _)| id).collect()
    }

    /// The region of a value is part of its type (R-REG-1, lane 112): every form builds its type from its operands' types, so no
    /// form can drop it, and a rule that does not expect a region sees a different type and rejects it.
    fn expr(&mut self, e: &Expr, mv: bool) -> V {
        if is_place(e) || matches!(e.kind, ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_)) {
            return self.expr_hold(e, mv);
        }
        let pre = self.move_log.len();
        let v = self.expr_hold(e, mv);
        self.promote_open_moves();
        self.note_op_moves(e, pre);
        v
    }

    /// Lane 592 D3 (ruling 118.59): the names in scope that the evaluation of `e` moved (the ids in `moved` that `pre`, the move-log
    /// mark before it, lacks) go to `TempFacts::op_moves`, as `note_temp_base` records a base's. No rule reads this.
    fn note_op_moves(&mut self, e: &Expr, pre: usize) {
        if self.moved.is_empty() || self.move_log.len() == pre {
            return;
        }
        let mut names: Vec<String> =
            self.moved_since(pre).into_iter().filter_map(|id| self.vars.iter().rev().find(|v| v.id == id)).map(|v| v.name.clone()).collect();
        names.sort_unstable();
        names.dedup();
        if !names.is_empty() {
            self.temp_facts.op_moves.insert(crate::tailcall::key(e), names);
        }
    }

    fn expr_hold(&mut self, e: &Expr, mv: bool) -> V {
        let holds = matches!(
            e.kind,
            ExprKind::Call { .. }
                | ExprKind::Spawn { .. }
                | ExprKind::Method { .. }
                | ExprKind::StaticCall { .. }
                | ExprKind::Variant { .. }
                | ExprKind::StructLit { .. }
                | ExprKind::NewIn { .. }
                | ExprKind::Select { .. }
        );
        if !holds {
            let lifts = matches!(e.kind, ExprKind::Binary { .. } | ExprKind::Index { .. });
            let mark = self.temps.len();
            self.lift += usize::from(lifts);
            let v = self.expr_kind(e, mv);
            self.lift -= usize::from(lifts);
            if lifts {
                self.release_lifted(mark);
            }
            self.note_temp(e, &v);
            return v;
        }
        self.hold += 1;
        let mark = self.temps.len();
        let v = self.expr_kind(e, mv);
        // The operands of `e` are consumed by it; a suspension in `e` itself finds only the values of enclosing calls.
        let depth = self.hold;
        // Lane 505 (D1, B-1539): except the unique struct-literal or variant receiver of a `borrow self` method, which the call only lends.
        let lent = self.lent_receiver(e, mark, depth);
        self.temps.retain(|t| t.0 < depth);
        // Lane 441 (D5, B-862) is not applied: an operand lent to a `borrow` parameter of a suspending call stays "consumed" here.
        // The sweep found six tracked files that pass such a temporary (std/httpnet.cm, the kafka broker tests), so D1's reversal
        // trigger fired for this form and the row stays open (DECISIONS 117.441).
        if self.suspends_here(e) {
            for (_, at, bytes) in std::mem::take(&mut self.temps) {
                let (msg, help) = if bytes {
                    (
                        "an owned Bytes (or a Result that holds one) is held across a suspension in the same expression, so a cancel could not free it (R-CAN-1)",
                        "bind the buffer or the Result with `let` or `var` first",
                    )
                } else {
                    (
                        "an owned unique record (or resource) is held across a suspension in the same expression, so a cancel could not free it (R-CAN-1)",
                        "bind the suspending operand with `let` first",
                    )
                };
                // B-1898: deduplicate identical E0119 diagnostics on the same line and temporary kind.
                let full = format!("error[E0119]: {} at line {}\nhelp: {}", msg, at, help);
                if !self.errs.contains(&full) {
                    self.errs.push(full);
                }
            }
        }
        self.hold -= 1;
        // The lent receiver is a frame temporary of the enclosing call-like or lifted position until it ends, also when `e` itself
        // suspends (lane 529, D1): the report of `e`'s own suspension above never sees it (the lent-operand family, B-862, which is
        // not decided here), a later suspension does.
        // It is noted at depth 0, so no enclosing call's `retain` drops it (the record is not an operand that call consumes) and a
        // suspension in any later operand finds it; the outermost position ends it (below and `release_lifted`).
        if let Some(t) = lent.filter(|_| self.hold > 0 || self.lift > 0) {
            self.temps.push((0, t.1, t.2));
        }
        self.release_lifted(mark);
        if self.hold == 0 {
            self.bump_tick();
            for (id, at) in std::mem::take(&mut self.held) {
                self.last_use.entry(id).or_default().push((self.tick, at));
            }
        }
        self.note_temp(e, &v);
        v
    }

    /// Lane 505 (D1, B-1539): the temporary noted for the receiver of the method call `e` (at `depth`, among `temps[mark..]`) when
    /// the receiver is a struct literal or a variant of a `unique` type and the resolved method lends it (`borrow self`, or an
    /// unmarked `self` of a `// modes: new` file). A receiver that the method consumes (`own self`) is not lent, and a receiver
    /// outside E0119's set was never noted (a plain struct).
    fn lent_receiver(&self, e: &Expr, mark: usize, depth: usize) -> Option<(usize, usize, bool)> {
        let ExprKind::Method { recv, site, .. } = &e.kind else { return None };
        let tname = match &recv.kind {
            ExprKind::StructLit { name, .. } => name,
            ExprKind::Variant { ty, .. } => ty,
            _ => return None,
        };
        let sig = self.sigs.get(site.borrow().as_deref()?)?;
        let lends = matches!(sig.params.first(), Some((_, Ty::Borrow(_)))) || sig.reads.first() == Some(&true);
        if !lends || !self.is_unique_name(tname) {
            return None;
        }
        self.temps.get(mark..)?.iter().find(|t| t.0 == depth).filter(|t| t.1 == recv.line).copied()
    }

    /// An owned value in E0119's set (`held_owned`) that is not a named place and is an operand of an enclosing call-like
    /// expression is a frame temporary until that expression consumes it. A moved name is noted in `var_use`.
    fn note_temp(&mut self, e: &Expr, v: &V) {
        if (self.hold > 0 || self.lift > 0) && !is_place(e) && self.held_owned(&v.ty) {
            self.temps.push((self.hold, e.line, self.bytes_form(&v.ty)));
        }
    }

    /// Whether the E0119 message names a buffer (a Bytes, or a Result or Option with an owned part) and not a record.
    fn bytes_form(&self, t: &Ty) -> bool {
        self.is_bytes_owned(t) || self.owning_result(t) || matches!(self.resolve(t), Ty::Result(..) | Ty::Option(_))
    }

    /// The end of a lifted position (lane 441, D2): outside every call and every other lifted position the temporaries it
    /// noted are gone with the statement, so the next statement does not see them. Inside a call they stay (tagged with
    /// its depth) until the call drops its operands.
    fn release_lifted(&mut self, mark: usize) {
        if self.hold == 0 && self.lift == 0 {
            self.temps.truncate(mark);
        }
    }

    /// Whether evaluating the call-like expression `e` can suspend the riverflow (not counting its operands).
    fn suspends_here(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Call { name, .. } => {
                if self.sigs.contains_key(name) {
                    self.suspending.contains(name)
                } else {
                    crate::checker::builtin_effects(name).is_some_and(|fx| fx.contains(&"Suspend")) || name == "race"
                }
            }
            // Lane 441 (D4): a call of a user trait method suspends when the method it resolved to does. `site` holds that name
            // (`Trait::m[Type]`, `Trait::m[P]` for a type parameter, `Trait::m[dyn]`); a builtin method has no site.
            ExprKind::Method { name, site, .. } => name == "join" || site.borrow().as_deref().is_some_and(|full| self.trait_call_suspends(full)),
            ExprKind::StaticCall { site, .. } => site.borrow().as_deref().is_some_and(|full| self.trait_call_suspends(full)),
            ExprKind::Select { arms, .. } => !arms.iter().any(|a| matches!(a.kind, crate::parser::SelectArmKind::Default)),
            _ => false,
        }
    }

    /// Whether the resolved trait call `full` (`Trait::m[X]`) can suspend. An impl method is in `suspending` under that name. A
    /// call through a type parameter or a sealed `dyn` reaches any implementor, so the trait's own declaration of `m` decides
    /// (`with Suspend`), and so does any implementor of `m` that suspends.
    fn trait_call_suspends(&self, full: &str) -> bool {
        if self.suspending.contains(full) {
            return true;
        }
        let Some((tr, rest)) = full.split_once("::") else { return false };
        let Some((method, via)) = rest.split_once('[') else { return false };
        let via = via.trim_end_matches(']');
        let declared = self.trait_fns.get(tr).is_some_and(|ms| ms.iter().any(|m| m.name == method && m.effects.as_ref().is_some_and(|fx| fx.iter().any(|e| e == "Suspend"))));
        let reaches_any = via == "dyn" || self.tbounds.iter().any(|(n, _)| n == via);
        let prefix = format!("{tr}::{method}[");
        reaches_any && (declared || self.suspending.iter().any(|n| n.starts_with(&prefix)))
    }

    fn expr_kind(&mut self, e: &Expr, mv: bool) -> V {
        let line = e.line;
        match &e.kind {
            ExprKind::Int(n, site) => {
                let t = self.fresh_int();
                self.pending.push((*n as i128, t.clone(), line));
                self.widths.push((site.clone(), t.clone()));
                self.mk(t, BTreeSet::new())
            }
            ExprKind::Float(_) => self.mk(Ty::Float, BTreeSet::new()),
            ExprKind::Str(_) => self.mk(Ty::Str, BTreeSet::new()),
            ExprKind::Bool(_) => self.mk(Ty::Bool, BTreeSet::new()),
            ExprKind::Var(name) => {
                if self.vars.iter().rposition(|v| v.name == *name).is_none() && !self.statics.contains_key(name) {
                    if let Some(sig) = self.sigs.get(name).cloned() {
                        let fn_effs = self.fn_effects.get(name).cloned().unwrap_or_default();
                        let fn_ty = if sig.tparams.is_empty() {
                            Ty::Fn {
                                params: sig.params.iter().map(|(_, t)| t.clone()).collect(),
                                param_vars: sig.var_params.clone(),
                                ret: Box::new(sig.ret.clone()),
                                effects: fn_effs,
                            }
                        } else {
                            let vars: Vec<Ty> = sig.tparams.iter().map(|_| self.fresh()).collect();
                            let map: HashMap<String, Ty> = sig.tparams.iter().map(|(n, _)| n.clone()).zip(vars).collect();
                            Ty::Fn {
                                params: sig.params.iter().map(|(_, t)| subst_ty(t, &map)).collect(),
                                param_vars: sig.var_params.clone(),
                                ret: Box::new(subst_ty(&sig.ret, &map)),
                                effects: fn_effs,
                            }
                        };
                        let mut out = self.mk(fn_ty, BTreeSet::new());
                        if self.idempotent.contains(name) {
                            out.fn_is_idemp = true;
                        } else {
                            out.fn_non_idemp = Some((line, format!("function `{}` is not declared `idempotent` (R-SND-8)", name)));
                        }
                        return out;
                    }
                }
                let v = self.var_use(name, mv, line);
                self.note_copy_read(e, name, &v);
                v
            }
            ExprKind::Call { name, args, inst } if name.starts_with("__lam#") => self.check_lambda(name, args, inst, line),
            ExprKind::Call { name, args, inst } if name == "dyn" && args.len() == 1 => self.coerce_dyn(&args[0], inst, line),
            ExprKind::Call { name, args, inst } => {
                self.cur_inst = Some(inst.clone());
                self.call(name, args, line)
            }
            ExprKind::Spawn { name, args } => self.spawn(name, args, line),
            ExprKind::Binary { op, lhs, rhs, ty } => self.binary(e, *op, lhs, rhs, ty, line),
            ExprKind::Neg(inner, site) => {
                let v = self.expr(inner, false);
                if matches!(inner.kind, ExprKind::Int(..)) {
                    // `-128` is one literal: its range is checked as the negation, not as 128 alone.
                    self.pending.pop();
                }
                let t = self.fresh_int();
                self.unify_or_err(&v.ty, &t, line);
                self.widths.push((site.clone(), t.clone()));
                if let Some(c) = self.const_of(e) {
                    self.pending.push((c, t.clone(), line));
                }
                self.mk(t, BTreeSet::new())
            }
            ExprKind::Not(inner) => {
                let v = self.expr(inner, false);
                self.unify_or_err(&v.ty, &Ty::Bool, line);
                self.mk(Ty::Bool, BTreeSet::new())
            }
            ExprKind::BitNot(inner, site) => {
                let v = self.expr(inner, false);
                let t = self.fresh_int();
                self.unify_or_err(&v.ty, &t, line);
                self.widths.push((site.clone(), t.clone()));
                self.int_only.push((t.clone(), line, "`~`"));
                self.mk(t, BTreeSet::new())
            }
            ExprKind::Try(inner, site) => self.try_expr(inner, site, line),
            ExprKind::If { cond, then, els } => {
                // The condition's temporaries stay held while the branches run (lane 441, D2).
                let mark = self.temps.len();
                let v = self.if_expr(cond, then, els.as_ref(), mv, line);
                self.release_lifted(mark);
                v
            }
            ExprKind::Block(b) => self.block(b, mv),
            ExprKind::TryBlock(b) => self.try_block(b, line),
            ExprKind::With { name, value, body, conv } => self.with_block(name, value, body, conv, mv, line),
            ExprKind::StructLit { name, fields } => self.struct_lit(name, fields, line),
            ExprKind::Variant { ty, name, args } => self.variant(ty, name, args, line),
            ExprKind::StaticCall { ty, name, args, site } => self.param_trait_call(ty, None, name, args, line, site),
            ExprKind::Field { base, name } => {
                let v = self.field(base, name, mv, line);
                self.note_field_read(e, mv, &v);
                v
            }
            ExprKind::Index { base, index } => self.index_read(base, index, line),
            ExprKind::VecLit(elems) => self.vec_lit(elems, line),
            ExprKind::Method { recv, name, args, site } => self.method(recv, name, args, line, site),
            ExprKind::Arena { name, budget, block } => self.arena_block(name, budget.as_deref(), block, line),
            ExprKind::NewIn { ty, region, fields } => self.new_in(ty, region, fields, line),
            ExprKind::Decode { target, arg } => self.decode(target, arg, line),
            ExprKind::Match { scrut, arms } => self.match_expr(scrut, arms, mv, line),
            ExprKind::Select { arms, .. } => self.select_expr(arms, mv, line),
            ExprKind::Is { scrut, pat, negated } => self.is_expr(scrut, pat, *negated, line),
        }
    }

    /// `arena a { ... }` (R-REG-1, R-REG-2): `a` is a value of type `arena` in the block. A value of
    /// `a` cannot be the block's result, since it would escape the region.
    fn arena_block(&mut self, name: &str, budget: Option<&Expr>, b: &Block, line: usize) -> V {
        // R-REG-6: the budget is an Int that is a known non-negative constant. No budget is allowed, with a note.
        match budget {
            Some(e) => {
                let v = self.expr(e, false);
                self.unify_or_err(&v.ty, &Ty::Int, e.line);
                if !matches!(self.const_of(e), Some(n) if n >= 0) {
                    self.err(e.line, Some("E0206"), format!("the budget of arena `{}` is not a non-negative constant (R-REG-6)", name));
                }
            }
            None => self.notes.push(format!("note: line {}: arena `{}` has no budget; it is not capped (R-REG-6)", line, name)),
        }
        let mark = self.vars.len();
        let id = self.arenas.len();
        self.arenas.push((name.to_string(), self.regions.last().copied()));
        // The handle is not a value (R-REG-1, E0201): its binding only names the region for `new_in` and `bytes_new_in`.
        self.push_var(name, Ty::Named("arena".to_string(), Vec::new()), BTreeSet::new(), false, line);
        self.vars.last_mut().unwrap().arena_id = Some(id);
        self.regions.push(id);
        let v = self.block(b, true);
        self.regions.pop();
        // R-REG-2: the block's value has a type that does not mention its region (a value of an outer region may leave it).
        if self.regions_in(&v.ty).contains(&id) {
            self.err_help(line, "E0202", format!("a value of arena `{}` escapes its block (R-REG-2)", name), ARENA_REWRITES);
        }
        self.vars.truncate(mark);
        // Lane 578 (D1, B-1910): the value keeps the roots of its block's value, as a plain block does, so a borrow of a block
        // local that leaves through an `arena` is E0104 as its `{ m.buf }` twin is.
        let mut out = self.mk(v.ty.clone(), v.srcs.clone());
        out.roots = v.roots.clone();
        out
    }

    /// `T.new_in(a, f: e, ...)` (R-REG-1, R-REG-4, R-REG-5): a value allocated in arena `a`. A resource
    /// cannot be allocated in an arena (E0205). A holder field (`T@`) takes a value of the same arena
    /// or of an outer one, never of an inner one (E0204).
    fn new_in(&mut self, ty: &str, region: &str, fields: &[(String, Expr)], line: usize) -> V {
        let rid = self.arena_or_closed(region, line);
        let def = self.adts.get(ty).filter(|d| !d.is_enum).map(|d| (d.resource, d.fields.clone(), d.holder.clone()));
        let (resource, decl, _holder) = match def {
            Some(x) => x,
            None => {
                self.err(line, Some("E1402"), format!("no struct `{}` to allocate", ty));
                for (_, e) in fields {
                    self.expr(e, true);
                }
                return self.fresh_v();
            }
        };
        if resource {
            self.err(line, Some("E0205"), format!("a resource (`{}`) cannot be allocated in an arena (R-REG-5)", ty));
        } else if self.is_recursive(ty) {
            self.err(
                line,
                Some("E0205"),
                format!("a recursive type (`{}`) cannot be allocated in an arena yet: it is a counted heap node (R-REG-5, R-OWN-8)", ty),
            );
        }
        // Lane 550 (B-1851): a field given twice has no rule for which value wins (the engines disagree), so it is refused as in `struct_lit`.
        let mut seen: HashSet<&str> = HashSet::new();
        self.type_use(line, ty, "an arena literal", "");
        for (fname, e) in fields {
            let v = self.expr(e, true);
            if self.is_iter_ty(&v.ty) {
                self.err_e1417(e.line);
            }
            match decl.iter().find(|(k, _)| k == fname).map(|(_, t)| t.clone()) {
                None => self.err(e.line, Some("E1402"), format!("struct `{}` has no field `{}`", ty, fname)),
                Some(ft) => {
                    if !seen.insert(fname.as_str()) {
                        self.err_help(e.line, "E1403", format!("field `{}` is given twice", fname), "write each field once");
                    }
                    // R-REG-4: every field takes a value of this region or of an enclosing one; a read of the field types it as
                    // this region (`lift`), which is the shorter lifetime, so the declared field type is checked without regions.
                    let vz = self.zonk(&v.ty);
                    if let Some(sv) = self.regions_in(&vz).into_iter().rev().find(|r| !self.sees(Some(rid), *r)) {
                        let shown = self.arena_name(sv);
                        self.err(e.line, Some("E0204"), format!("field `{}` of `{}` refers to a value of the inner arena `{}` (R-REG-4)", fname, ty, shown));
                    }
                    let mut plain = v.clone();
                    plain.ty = erase(&vz);
                    // A `Cell` field starts with the value given to it, which is of the cell's type (R-REG-5).
                    let target = match ft {
                        Ty::Cell(x) => *x,
                        other => other,
                    };
                    self.coerce_in(&plain, &target, e.line, CoercePos::Field);
                }
            }
        }
        for (k, t) in &decl {
            if !matches!(t, Ty::Cell(_)) && !fields.iter().any(|(f, _)| f == k) {
                self.err(line, Some("E1401"), format!("`{}.new_in` has no value for field `{}`", ty, k));
            }
        }
        // R-REG-1: the value is of type `T@a`. A value of a `unique type` is unique, as a struct literal of it is (R-OWN-2), with the
        // region under the mode (`unique T@a`, as `Bytes@a` is): its moves are tracked (lane 187, B-764).
        let named = Ty::Named(ty.to_string(), Vec::new());
        let named = if self.is_unique_name(ty) { Ty::Unique(Box::new(named)) } else { named };
        let t = self.put_region(&named, rid, true);
        let mut out = self.mk(t, BTreeSet::new());
        out.fresh = true;
        out
    }

    /// `decode[T](raw)` (R-DER-7): the typed value of untyped input, or a DecodeError.
    fn decode(&mut self, target: &Type, arg: &Expr, line: usize) -> V {
        let v = self.expr(arg, false);
        if !self.is_raw(&v.ty) && !matches!(self.resolve(&v.ty), Ty::Var(_)) {
            let shown = self.show(&v.ty);
            self.err(line, Some("E1401"), format!("`decode` takes `Raw[Bytes]`, found `{}` (R-DER-7)", shown));
        }
        self.check_written_regions(target, line);
        let t = self.conv(target, false, line);
        if !matches!(&t, Ty::Named(n, _) if self.adts.get(n).map_or(false, |d| !d.is_enum)) {
            self.err(line, Some("E1402"), format!("`decode` target `{}` is not a struct", self.show(&t)));
        } else if let Ty::Named(n, _) = &t {
            // Lane 539 (D1, F8): the target, and each user type its fields build by value, through the field that reaches it.
            self.type_use(line, n, "a `decode`", "");
            let fields = self.adts.get(n).map(|d| d.fields.clone()).unwrap_or_default();
            let mut seen: HashSet<String> = HashSet::from([n.clone()]);
            for (fname, ft) in fields {
                let mut reached = Vec::new();
                self.decode_reach(&ft, &mut seen, &mut reached);
                for r in reached {
                    self.type_use(line, &r, "a `decode`", &format!("through field `{}`", fname));
                }
                // B-1965: `decode` only fills scalar, `Str`, `Bytes`, and `Classified` fields; any struct, enum, or
                // compound field would be stored as `Str` and read back as the field's type (type confusion).
                if !self.names_raw(&ft) && !self.decode_field_ok(&ft) {
                    let target_shown = self.show(&t);
                    let fty = self.show(&ft);
                    self.err(
                        line,
                        Some("E1401"),
                        format!(
                            "cannot `decode` into `{}`: field `{}` has type `{}` (only scalar, `Str`, `Bytes`, and `Classified` fields can be decoded) (R-DER-7)",
                            target_shown, fname, fty
                        ),
                    );
                }
            }
        }
        self.mk(Ty::Result(Box::new(Ty::Named("DecodeError".to_string(), Vec::new())), Box::new(t)), BTreeSet::new())
    }

    /// Whether `t` is a field type `decode[T]` can fill (`Int`, fixed-width integers, `Float`, `Bool`, `Str`, `Bytes`, or
    /// `Classified[...]` over one of those). Structs, enums, and compound/other types would cause type confusion (B-1965).
    fn decode_field_ok(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Int | Ty::Width(_) | Ty::Float | Ty::Bool | Ty::Str => true,
            Ty::Unique(x) => matches!(self.resolve(&x), Ty::Named(n, args) if n == "Bytes" && args.is_empty()),
            Ty::Named(n, args) if n == "Bytes" && args.is_empty() => true,
            Ty::Named(n, args) if n == "Classified" && args.len() == 1 => self.decode_field_ok(&args[0]),
            Ty::Var(_) | Ty::Never => true,
            _ => false,
        }
    }

    fn is_raw(&self, t: &Ty) -> bool {
        matches!(self.resolve(t), Ty::Named(n, _) if n == "Raw")
    }

    /// Raw input is used only by `decode` (R-DER-7, E1007): any other use reports and returns true.
    fn raw_use(&mut self, v: &V, line: usize, what: &str) -> bool {
        if self.is_raw(&v.ty) {
            self.err(line, Some("E1007"), format!("untyped `Raw` input is {}; it may only be passed to `decode` (R-DER-7)", what));
            return true;
        }
        false
    }

    /// `Name { f: e, ... }`: every field once, each value converted to its field type.
    fn struct_lit(&mut self, name: &str, fields: &[(String, Expr)], line: usize) -> V {
        if self.foreign_types.is_handle(name) {
            // Lane 315 D1: only a `@foreign` function makes a handle (the C pointer is not a Caiman field).
            self.err(line, Some("E1505"), format!("a literal of the handle type `{}`: only a `@foreign` function makes a handle (the C pointer is hidden) (R-CTX-5)", name));
            for (_, e) in fields {
                self.expr(e, true);
            }
            let t = Ty::Unique(Box::new(Ty::Named(name.to_string(), Vec::new())));
            return self.mk(t, BTreeSet::new());
        }
        if self.is_syncx_builtin(name) {
            self.pkg_facts.type_uses.push((line, format!("syncx::{}", name), "a literal", String::new()));
            for (_, e) in fields {
                self.expr(e, true);
            }
            return self.fresh_v();
        }
        if name == "Pair" && !self.adts.contains_key("Pair") {
            let mut vals = Vec::new();
            for (fname, fe) in fields {
                vals.push((fname.clone(), self.expr(fe, true)));
            }
            let first = vals.iter().find(|(k, _)| k == "first").map(|(_, v)| v.ty.clone()).unwrap_or_else(|| self.fresh());
            let second = vals.iter().find(|(k, _)| k == "second").map(|(_, v)| v.ty.clone()).unwrap_or_else(|| self.fresh());
            if vals.len() != 2 || !vals.iter().any(|(k, _)| k == "first") || !vals.iter().any(|(k, _)| k == "second") {
                self.err(line, Some("E1403"), "`Pair` requires fields `first` and `second`".to_string());
            }
            return self.mk(pair_ty(first, second), BTreeSet::new());
        }
        let def = match self.adts.get(name).filter(|d| !d.is_enum).map(|d| d.fields.clone()) {
            Some(f) => f,
            None => {
                self.err(line, Some("E1402"), format!("unknown struct `{}`", name));
                for (_, e) in fields {
                    self.expr(e, true);
                }
                return self.fresh_v();
            }
        };
        self.type_use(line, name, "a literal", "");
        let mut seen: HashSet<String> = HashSet::new();
        let mut not_send: Option<String> = None;
        for (fname, fe) in fields {
            self.at_field(fe, "storing");
            let mut v = self.expr(fe, true);
            if not_send.is_none() {
                not_send = v.fn_not_send.clone();
            }
            if self.is_iter_ty(&v.ty) {
                self.err_e1417(fe.line);
            }
            if let Some(r) = self.arena_in(&v.ty) {
                // R-REG-2: an arena value is not stored in an outer value (a struct literal's fields name no region).
                self.err_help(fe.line, "E0202", format!("a value of arena `{}` is stored in the outer value `{}` (R-REG-2)", self.arena_name(r), name), ARENA_REWRITES);
                v.ty = erase(&self.zonk(&v.ty));
            }
            match def.iter().find(|(n, _)| n == fname) {
                Some((_, ft)) => {
                    if !seen.insert(fname.clone()) {
                        self.err_help(fe.line, "E1403", format!("field `{}` is given twice", fname), "write each field once");
                    }
                    self.coerce_in(&v, ft, fe.line, CoercePos::Field);
                }
                None => self.err(fe.line, Some("E1402"), format!("struct `{}` has no field `{}`", name, fname)),
            }
        }
        for (fname, _) in &def {
            if !seen.contains(fname) {
                self.err_help(line, "E1403", format!("missing field `{}` in `{}`", fname, name), &format!("add `{}: ...` to the fields", fname));
            }
        }
        let ty = Ty::Named(name.to_string(), Vec::new());
        let ty = if self.is_unique_name(name) { Ty::Unique(Box::new(ty)) } else { ty };
        let mut v = self.mk(ty, BTreeSet::new());
        v.fresh = true;
        v.fn_not_send = not_send;
        v
    }

    /// Lane 539 (D1): one use of a user struct or enum, for the package rule R-VIS-6 (`pkg::typed_checks` reads it). A name the checker
    /// has no declaration for (a builtin, a lowered `dyn`) is not a use of a user type.
    fn type_use(&mut self, line: usize, ty: &str, form: &'static str, member: &str) {
        if self.adts.contains_key(ty) {
            self.pkg_facts.type_uses.push((line, ty.to_string(), form, member.to_string()));
        }
    }

    /// Lane 539 (D1, F8): the user structs and enums a `decode` builds by value below `t`, through plain structs, payloads and type
    /// arguments (a visited set), in the order found.
    fn decode_reach(&self, t: &Ty, seen: &mut HashSet<String>, out: &mut Vec<String>) {
        match self.resolve(t) {
            Ty::Unique(x) | Ty::Borrow(x) | Ty::Cell(x) | Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::At(x, _) => {
                self.decode_reach(&x, seen, out)
            }
            Ty::Result(e, x) => {
                self.decode_reach(&e, seen, out);
                self.decode_reach(&x, seen, out);
            }
            Ty::Named(n, args) => {
                for a in &args {
                    self.decode_reach(a, seen, out);
                }
                if self.adts.contains_key(&n) && seen.insert(n.clone()) {
                    out.push(n.clone());
                    if let Some(d) = self.adts.get(&n) {
                        for (_, ft) in &d.fields {
                            self.decode_reach(ft, seen, out);
                        }
                    }
                    for (_, ps) in self.variants.get(&n).into_iter().flatten() {
                        for p in ps {
                            self.decode_reach(p, seen, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether a user `enum` declares a variant `name`: such a variant shadows the builtin `Option` constructor of that
    /// name (lane 116, O7). A `struct` or `type` of that name does not.
    fn variant_named(&self, name: &str) -> bool {
        self.variants.values().any(|vs| vs.iter().any(|(n, _)| n == name))
    }

    /// `Enum::Variant(args)`: the payload count and each payload type are checked.
    fn variant(&mut self, ty: &str, name: &str, args: &[Expr], line: usize) -> V {
        if let Some(sp) = syncx_builtin_spec(ty).filter(|sp| sp.is_enum && self.is_syncx_builtin(ty)) {
            let fresh_args: Vec<Ty> = (0..sp.arity).map(|_| self.fresh()).collect();
            let variants = self.syncx_enum_variants(ty, &fresh_args).unwrap_or_default();
            self.pkg_facts.type_uses.push((line, format!("syncx::{}", ty), "a variant", format!("`{}`", name)));
            let Some((_, payloads)) = variants.into_iter().find(|(v, _)| v == name) else {
                self.err(line, Some("E1402"), format!("unknown variant `{}::{}`", ty, name));
                for a in args {
                    self.expr(a, true);
                }
                return self.fresh_v();
            };
            if payloads.len() != args.len() {
                self.err(line, Some("E1403"), format!("`{}::{}` takes {} argument(s), found {}", ty, name, payloads.len(), args.len()));
            }
            for (i, a) in args.iter().enumerate() {
                let v = self.expr(a, true);
                if let Some(pt) = payloads.get(i) {
                    self.coerce_in(&v, pt, a.line, CoercePos::Param);
                }
            }
            let named = Ty::Named(ty.to_string(), fresh_args);
            let mut v = self.mk(if self.is_unique_name(ty) { Ty::Unique(Box::new(named)) } else { named }, BTreeSet::new());
            v.fresh = true;
            return v;
        }
        let payloads = self
            .variants
            .get(ty)
            .and_then(|vs| vs.iter().find(|(n, _)| n == name))
            .map(|(_, p)| p.clone());
        let payloads = match payloads {
            Some(p) => p,
            None => {
                self.err(line, Some("E1402"), format!("unknown variant `{}::{}`", ty, name));
                for a in args {
                    self.expr(a, true);
                }
                return self.fresh_v();
            }
        };
        self.type_use(line, ty, "a variant", &format!("`{}`", name));
        if payloads.len() != args.len() {
            self.err(
                line,
                Some("E1403"),
                format!("`{}::{}` takes {} argument(s), found {}", ty, name, payloads.len(), args.len()),
            );
        }
        let mut not_send: Option<String> = None;
        for (i, a) in args.iter().enumerate() {
            let v = self.expr(a, true);
            if not_send.is_none() {
                not_send = v.fn_not_send.clone();
            }
            if let Some(pt) = payloads.get(i) {
                self.coerce_in(&v, pt, a.line, CoercePos::Param);
            }
        }
        let named = Ty::Named(ty.to_string(), Vec::new());
        let mut v = self.mk(if self.is_unique_name(ty) { Ty::Unique(Box::new(named)) } else { named }, BTreeSet::new());
        v.fresh = true;
        v.fn_not_send = not_send;
        v
    }

    /// `e.f`: a read of a field of a struct value. The base is read, not moved. A field of a value of an arena lives in that arena.
    /// In a consuming position (`mv`), a field that owns a unique payload in a `Result` or `Option` is taken out (`take_out`).
    fn field(&mut self, base: &Expr, name: &str, mv: bool, line: usize) -> V {
        // The position named by `at_field` is this read's only: a field read inside `base` does not see it.
        let at = self.take_at.take();
        // Lane 587 (B-1928, DECISIONS 117.587 D1): the ids already moved before a base that is not a place is checked; a root that this
        // base's own evaluation moved (an id in `moved` now and not here) does not stop it from being a temporary (`note_temp_base`).
        let pre = if is_place(base) { None } else { Some(self.move_log.len()) };
        let b = self.expr(base, false);
        self.note_temp_base(base, &b, pre);
        let bt = match self.resolve(&b.ty) {
            Ty::Unique(x) | Ty::Borrow(x) => self.resolve(&x),
            other => other,
        };
        // A resource behind a borrow is `Unique` inside `Borrow` (R-OWN-7): read the struct under both.
        let bt = match bt {
            Ty::Unique(x) => self.resolve(&x),
            other => other,
        };
        // A field of a value of region `r` is in `r` (R-REG-5).
        let (bt, breg) = match bt {
            Ty::At(x, r) => (self.resolve(&x), Some(r)),
            other => (other, None),
        };
        if let Ty::Param(p) = &bt {
            self.param_operation(p, line);
            return self.fresh_v();
        }
        if let Ty::Named(n, args) = &bt {
            if n == "Pair" && args.len() == 2 {
                let found = match name {
                    "first" => Some(args[0].clone()),
                    "second" => Some(args[1].clone()),
                    _ => None,
                };
                return match found {
                    Some(Ty::Unique(x)) => {
                        let t = Ty::Borrow(x);
                        let t = breg.map_or(t.clone(), |r| self.put_region(&t, r, true));
                        let mut v = self.mk(t, BTreeSet::new());
                        v.from_field = true;
                        v.roots = b.roots.clone();
                        if matches!(self.resolve(&b.ty), Ty::Borrow(_)) {
                            v.srcs = b.srcs.clone();
                        }
                        v
                    }
                    Some(t) => {
                        let t = breg.map_or(t.clone(), |r| self.put_region(&t, r, false));
                        let mut v = self.mk(t, BTreeSet::new());
                        if !mv && self.holds_unique(&v.ty) {
                            v.roots = b.roots.clone();
                            v.lent_field = self.node_root(base).is_none();
                            if v.lent_field {
                                v.lent_roots = b.roots.clone();
                            }
                        }
                        v
                    }
                    None => {
                        self.err(line, Some("E1402"), format!("struct `Pair` has no field `{}`", name));
                        self.fresh_v()
                    }
                };
            }
            if self.is_syncx_builtin(n) {
                self.pkg_facts.type_uses.push((line, format!("syncx::{}", n), "a read of field", format!("`{}`", name)));
            }
            if let Some(d) = self.adts.get(n).filter(|d| !d.is_enum) {
                let found = d.fields.iter().find(|(f, _)| f == name).map(|(_, t)| t.clone());
                let holder = d.holder.contains(name);
                if found.is_some() {
                    let owner = n.clone();
                    self.type_use(line, &owner, "a read of field", &format!("`{}`", name));
                }
                return match found {
                    // A unique field is read as a borrow: a read does not move out of a field.
                    Some(Ty::Unique(x)) => {
                        let t = Ty::Borrow(x);
                        let t = breg.map_or(t.clone(), |r| self.put_region(&t, r, true));
                        let mut v = self.mk(t, BTreeSet::new());
                        v.from_field = true;
                        // The root of `r.buf` is `r` (R-VAR-4): a borrow made from the field outlives no change to `r`.
                        v.roots = b.roots.clone();
                        // Lane 918 (B-2198): a unique field read through a borrow (`r.buf` of a `borrow` parameter, `getr(r).buf`) derives
                        // from what that borrow derives from, so a function may return it as `borrow[r] F` (R-OWN-4).
                        if matches!(self.resolve(&b.ty), Ty::Borrow(_)) {
                            v.srcs = b.srcs.clone();
                        }
                        v
                    }
                    Some(t) => {
                        if mv && self.owning_result(&t) {
                            self.take_out(base, n, name, at, line);
                        }
                        // A holder field (`T@`) is a value of the region of the value that holds it (R-REG-5).
                        let t = breg.map_or(t.clone(), |r| self.put_region(&t, r, holder));
                        let is_cell = matches!(self.resolve(&t), Ty::Cell(_)) || matches!(self.resolve(&t), Ty::At(x, _) if matches!(self.resolve(&x), Ty::Cell(_)));
                        let mut v = self.mk(t, BTreeSet::new());
                        // lane 325 (B-807): the root of `s.cell` is `s`, so `get` lends from it and `set` checks it (R-VAR-4). Lane 894: a
                        // non-moving read of an owned field keeps its base's roots too, so a block, `if` or `match` that yields it has them.
                        if is_cell || (!mv && self.holds_unique(&v.ty)) {
                            v.roots = b.roots.clone();
                            // A take-out from a node (`node_root`) is a move of the root, not a borrow (DECISIONS 117.293 A1 (a)).
                            v.lent_field = !is_cell && self.node_root(base).is_none();
                            if v.lent_field {
                                v.lent_roots = b.roots.clone();
                            }
                        }
                        v
                    }
                    None => {
                        self.err(line, Some("E1402"), format!("struct `{}` has no field `{}`", n, name));
                        self.fresh_v()
                    }
                };
            }
        }
        let shown = self.show(&bt);
        self.err(line, Some("E1401"), format!("field `.{}` read from `{}`, which is not a struct (R-TYP-1)", name, shown));
        self.fresh_v()
    }

    /// Lane 576 (D1): a trait method call is checked on copies of its receiver and arguments; the temporary facts recorded since
    /// `before` (lengths of `temp_bases`, `temp_aliasing`, `temp_copies`) carry the copies' addresses and move to the originals.
    fn rekey_temp_copies(&mut self, copies: &[Expr], originals: &[&Expr], before: (usize, usize, usize)) {
        let mut map: HashMap<usize, usize> = HashMap::new();
        for (c, o) in copies.iter().zip(originals.iter()) {
            let (mut ck, mut ok) = (Vec::new(), Vec::new());
            pre_keys(c, &mut ck);
            pre_keys(o, &mut ok);
            if ck.len() != ok.len() {
                continue;
            }
            for (c, o) in ck.into_iter().zip(ok) {
                map.insert(c, o);
                if self.temp_facts.temp_bases.remove(&c) {
                    self.temp_facts.temp_bases.insert(o);
                }
                if let Some(a) = self.temp_facts.at.remove(&c) {
                    self.temp_facts.at.insert(o, a);
                }
                if let Some(mv) = self.temp_facts.base_moves.remove(&c) {
                    self.temp_facts.base_moves.insert(o, mv);
                }
                if let Some(mv) = self.temp_facts.op_moves.remove(&c) {
                    self.temp_facts.op_moves.insert(o, mv);
                }
            }
        }
        for k in self.temp_aliasing[before.1..].iter_mut().chain(self.temp_copies[before.2..].iter_mut()) {
            if let Some(o) = map.get(k) {
                *k = *o;
            }
        }
    }

    /// Lane 576 (D1): `base` is the base of a field or index read; when it is an owned value expression (not a place, not a borrow,
    /// no roots) it is a temporary (R-TMP-1) and its key and place are recorded for `templower`. No rule reads this.
    /// Lane 587 (B-1928, DECISIONS 117.587 D1): a base whose roots are all names its own evaluation moved (`pre` is the set of moved ids
    /// before it was checked) is a temporary too: `(if c { mkn(i) } else { m }).buf` moves `m`, the named twin's form.
    /// Fix round 1 (ruling 118.57): the names in scope that a temporary's own evaluation moved (the same `pre` test, any root or none) go
    /// to `base_moves`, so `templower` binds an earlier operand that reads one of them first (`g(m.k, (if c { mkn(i) } else { m }).buf)`).
    fn note_temp_base(&mut self, base: &Expr, b: &V, pre: Option<usize>) {
        let moved_ids = pre.map(|p| self.moved_since(p));
        let moved_here = moved_ids.as_ref().is_some_and(|ids| b.roots.iter().all(|r| ids.contains(r)));
        if !is_place(base) && !matches!(self.resolve(&b.ty), Ty::Borrow(_)) && (b.roots.is_empty() || moved_here) {
            let k = crate::tailcall::key(base);
            self.temp_facts.temp_bases.insert(k);
            self.temp_facts.at.insert(k, (self.cur_fn.clone(), base.line));
            let mut names: Vec<String> = match moved_ids {
                Some(ids) => ids.into_iter().filter_map(|id| self.vars.iter().rev().find(|v| v.id == id)).map(|v| v.name.clone()).collect(),
                None => Vec::new(),
            };
            names.sort_unstable();
            names.dedup();
            if !names.is_empty() {
                self.temp_facts.base_moves.insert(k, names);
            }
        }
    }

    /// Lane 576 (D1): the key of a field read `e` (value `v`) that aliases its base, or of a copy read of a place rooted at a
    /// `var` binding or a `var` parameter.
    fn note_field_read(&mut self, e: &Expr, mv: bool, v: &V) {
        let k = crate::tailcall::key(e);
        if !is_place(e) {
            let ty = self.resolve(&v.ty);
            let is_cell = matches!(ty, Ty::Cell(_)) || matches!(&ty, Ty::At(x, _) if matches!(self.resolve(x), Ty::Cell(_)));
            if v.from_field || (!mv && self.owning_result(&v.ty)) || is_cell {
                self.temp_aliasing.push(k);
            }
        } else {
            if let Some(root) = field_path_root(e) {
                self.note_copy_read(e, root, v);
            }
        }
    }

    /// Lane 576 (D1): a read, by value or lent, of a place whose root `root` is a `var` binding or a `var` parameter and whose type
    /// holds no unique part is a copy read: a later write to the `var` is visible to it, so `templower` binds it before a later
    /// operand. `templower` leaves a `var` argument in place by the callee's signature (R-VAR-3: the callee writes through it).
    /// T65 fix round 2 (pre-merge review F1): a place whose type holds a `Cell` is a copy read whatever its binding (a `let`, a
    /// `borrow` parameter, a unique holder): a `set` written in a later operand changes what it reads, and E0118 does not see a
    /// direct `set` (B-1831), so the consumer binds it before the temporary and every engine reads it first, as written.
    fn note_copy_read(&mut self, e: &Expr, root: &str, v: &V) {
        let is_var = self.vars.iter().rev().find(|b| b.name == root).map_or(false, |b| b.is_var || b.is_varparam);
        let copy = is_var && !matches!(self.resolve(&v.ty), Ty::Borrow(_) | Ty::Unique(_)) && !self.holds_unique(&v.ty);
        if copy || self.holds_cell_in(&v.ty, &mut HashSet::new()) {
            self.temp_copies.push(crate::tailcall::key(e));
        }
    }

    /// Lane 293 (B-684, DECISIONS 117.293 A1): a take-out, the field `fname` of the struct `sname` read from `base` in a consuming
    /// position while it owns a unique payload in a `Result` or `Option`. C empties such a field only in a lane 120 node, and not
    /// at a bare `discard` operand (DECISIONS 107.3), so (a) a take-out whose chain of field reads starts at a name that owns its
    /// value and goes through a node moves that name as a whole, as destructuring does (R-OWN-11): a later use is E0102, or
    /// E0114 in a loop; (b) any other take-out would free the payload twice (114.133) and is E0110.
    fn take_out(&mut self, base: &Expr, sname: &str, fname: &str, at: Option<&'static str>, line: usize) {
        let root = if at == Some(DISCARD_AT) { None } else { self.node_root(base) };
        if let Some(i) = root {
            // A root moved before was reported (E0102) when `base` was read.
            if !self.moved.contains_key(&self.vars[i].id) {
                let name = self.vars[i].name.clone();
                self.var_use(&name, true, line);
            }
            return;
        }
        let at = at.unwrap_or("taking");
        let rules = if at == MATCH_AT || at == IS_AT { "R-OWN-11, R-MAT-3" } else { "R-OWN-11" };
        self.err_help(
            line,
            "E0110",
            format!("{} a field that holds a unique payload would move it out of its owner; a field read is a borrow ({})", at, rules),
            &format!("destructure the owner to take the field out: `let {} {{ {}, .. }} = ...;`", sname, fname),
        );
    }

    /// Lane 293 (A1 (a)): the binding a take-out from `base` moves: the name at the start of the chain of field reads, when it owns
    /// its value (a `let`, a pattern binding, a by-value parameter or `unique self`; not a borrow, a `var` parameter or a
    /// resource) and a lane 120 node (`is_recursive`) is among the structs on the chain, the type of the name included.
    fn node_root(&self, base: &Expr) -> Option<usize> {
        let (root, path) = crate::parser::field_path(base)?;
        let i = self.vars.iter().rposition(|v| v.name == root)?;
        let v = &self.vars[i];
        if v.is_varparam || !matches!(self.resolve(&v.ty), Ty::Unique(_)) || self.linear(&v.ty) {
            return None;
        }
        let mut s = self.struct_of(&v.ty)?;
        let mut node = self.is_recursive(&s);
        for f in &path {
            let ft = self.adts.get(&s)?.fields.iter().find(|(n, _)| n == f)?.1.clone();
            s = self.struct_of(&ft)?;
            node = node || self.is_recursive(&s);
        }
        node.then_some(i)
    }

    /// Lane 578 (D2, F-A; DECISIONS 117.293 A1, 117.578): the reads of an owning `Option` or `Result` field of a name declared at
    /// or after `mark` (so by the block that ends now) that the value of `e` yields: `e` itself, or the tails of the blocks, `if`
    /// branches, `match` arms and `with` bodies it yields, nothing else (a call, an operator, `?`, an `arena` or a `try` body does
    /// not hand a field read out; an arena and a `try` body already move their tail). A name that a nested construct declares or
    /// binds (`yielded_names`' scoping) is another variable by now, so it is in `shadow` and a read of it is that construct's own
    /// block-end walk. An `if` condition's `is` binders are scoped as `cond` scopes them (fix round 1, 578x-1): the non-negated `is`
    /// conjuncts of its `&&` chain bind in the then-branch only; a whole-condition `is not` binds in the else branch, or after the
    /// `if` in the enclosing block when there is no `else` (the then-block diverges), so `declared` counts it; a negated `is` inside
    /// an `&&` chain binds nothing. Each read is `(base, struct, field, line)`, for `take_out` with no position.
    fn block_value_take_outs<'e>(&self, e: &'e Expr, mark: usize, shadow: &mut Vec<String>, out: &mut Vec<(&'e Expr, String, String, usize)>) {
        fn declared(b: &Block) -> Vec<String> {
            let mut names = Vec::new();
            for s in &b.stmts {
                match s {
                    Stmt::Let { name, .. } | Stmt::Var { name, .. } => names.push(name.clone()),
                    Stmt::LetPair { tx, rx, .. } => names.extend([tx.clone(), rx.clone()]),
                    Stmt::LetFields { fields, .. } => names.extend(fields.iter().cloned()),
                    // `if x is not p { diverges }` with no `else` binds `p`'s names after the `if`, in this block.
                    Stmt::Expr(Expr { kind: ExprKind::If { cond, els: None, .. }, .. }) => {
                        if let ExprKind::Is { negated: true, pat, .. } = &cond.kind {
                            binders(pat, &mut names);
                        }
                    }
                    _ => {}
                }
            }
            names
        }
        fn binders(p: &Pat, names: &mut Vec<String>) {
            match p {
                Pat::Bind(b) => names.push(b.clone()),
                Pat::Variant { binds, .. } => names.extend(binds.iter().cloned()),
                Pat::Or(ps) | Pat::Nest { subs: ps, .. } => ps.iter().for_each(|q| binders(q, names)),
                Pat::Wild | Pat::Lit(..) => {}
            }
        }
        // The binders an `if` condition puts in scope in its then-block: the non-negated `is` conjuncts of its `&&` chain.
        fn is_binders(c: &Expr, names: &mut Vec<String>) {
            match &c.kind {
                ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
                    is_binders(lhs, names);
                    is_binders(rhs, names);
                }
                ExprKind::Is { negated: false, pat, .. } => binders(pat, names),
                _ => {}
            }
        }
        let tail_of = |this: &Self, b: &'e Block, shadow: &mut Vec<String>, out: &mut Vec<(&'e Expr, String, String, usize)>| {
            if b.stmts.iter().any(stmt_diverges) {
                return;
            }
            let n = shadow.len();
            shadow.extend(declared(b));
            if let Some(t) = b.tail.as_deref() {
                this.block_value_take_outs(t, mark, shadow, out);
            }
            shadow.truncate(n);
        };
        match &e.kind {
            ExprKind::Field { base, name } => {
                let Some((root, path)) = crate::parser::field_path(e) else { return };
                if shadow.contains(&root) {
                    return;
                }
                let Some(i) = self.vars.iter().rposition(|v| v.name == root).filter(|i| *i >= mark) else { return };
                let v = &self.vars[i];
                if v.is_varparam || !matches!(self.resolve(&v.ty), Ty::Unique(_)) || self.linear(&v.ty) {
                    return;
                }
                let Some(mut s) = self.struct_of(&v.ty) else { return };
                for f in &path[..path.len() - 1] {
                    let Some(ft) = self.adts.get(&s).and_then(|d| d.fields.iter().find(|(n, _)| n == f)).map(|(_, t)| t.clone()) else { return };
                    let Some(next) = self.struct_of(&ft) else { return };
                    s = next;
                }
                let Some(last) = self.adts.get(&s).and_then(|d| d.fields.iter().find(|(n, _)| n == name)).map(|(_, t)| t.clone()) else { return };
                if self.owning_result(&last) {
                    out.push((base, s, name.clone(), e.line));
                }
            }
            ExprKind::Block(b) => tail_of(self, b, shadow, out),
            ExprKind::If { cond, then, els: Some(els) } => {
                let n = shadow.len();
                is_binders(cond, shadow);
                tail_of(self, then, shadow, out);
                shadow.truncate(n);
                // A whole-condition `x is not p` binds `p`'s names in the else block only.
                if let ExprKind::Is { negated: true, pat, .. } = &cond.kind {
                    binders(pat, shadow);
                }
                tail_of(self, els, shadow, out);
                shadow.truncate(n);
            }
            ExprKind::Match { arms, .. } => {
                for a in arms {
                    let n = shadow.len();
                    binders(&a.pat, shadow);
                    self.block_value_take_outs(&a.body, mark, shadow, out);
                    shadow.truncate(n);
                }
            }
            ExprKind::With { name, body, .. } => {
                shadow.push(name.clone());
                tail_of(self, body, shadow, out);
                shadow.pop();
            }
            ExprKind::Select { arms, .. } => {
                for a in arms {
                    let n = shadow.len();
                    if let Some(b) = a.kind.bind() {
                        if b != "_" {
                            shadow.push(b.to_string());
                        }
                    }
                    self.block_value_take_outs(&a.body, mark, shadow, out);
                    shadow.truncate(n);
                }
            }
            _ => {}
        }
    }

    /// The struct a type names, under its mode and region (`unique T`, `borrow T`, `T@r`).
    fn struct_of(&self, t: &Ty) -> Option<String> {
        match self.resolve(t) {
            Ty::Unique(x) | Ty::Borrow(x) | Ty::At(x, _) => self.struct_of(&x),
            Ty::Named(n, _) if self.adts.get(&n).map_or(false, |d| !d.is_enum) => Some(n),
            _ => None,
        }
    }

    /// Lane 293: names the consuming position of `e` for E0110 when `e` is a field read (`field` takes it).
    fn at_field(&mut self, e: &Expr, at: &'static str) {
        if matches!(e.kind, ExprKind::Field { .. }) {
            self.take_at = Some(at);
        }
    }

    /// Methods in the subset: `close()` on a resource (R-OWN-7), `clone()` on a channel end
    /// (R-CHN-3), `join()` on a handle (R-SCP-1). `recv_where`, `is_closed` are rejected by name
    /// (R-CHN-2, R-CHN-5).
    fn method(&mut self, recv: &Expr, name: &str, args: &[Expr], line: usize, site: &TraitSite) -> V {
        match (name, args.is_empty()) {
            ("close", true) => self.close_method(recv, line),
            ("clone", true) => self.clone_end(recv, line),
            ("join", true) => self.join_method(recv, line),
            ("set", false) if args.len() == 1 => self.set_method(recv, &args[0], line),
            ("get", true) => self.get_method(recv, line),
            ("recv_where", _) | ("select", _) => {
                // R-CHN-2: a channel is FIFO; no operation selects or reorders items.
                self.expr(recv, false);
                for a in args {
                    self.expr(a, false);
                }
                self.err(line, Some("E1202"), format!("`{}` receives out of order; a channel is FIFO (R-CHN-2)", name));
                self.fresh_v()
            }
            ("is_closed", _) => {
                // R-CHN-5: the closed state is observed only through the Err(Closed) of send or recv.
                self.expr(recv, false);
                self.err(line, Some("E1205"), "the closed state of a channel is not queryable (R-CHN-5)".to_string());
                self.fresh_v()
            }
            _ => {
                if Self::is_iter_or_map_method_name(name, args.len()) && !self.peek_trait_recv(recv, name) {
                    if let Some(v) = self.iter_method(recv, name, args, line) {
                        return v;
                    }
                }
                if let Some(v) = self.trait_method(recv, name, args, line, site) {
                    return v;
                }
                self.err(line, Some("E1402"), format!("no method `{}` in this subset", name));
                self.expr(recv, false);
                for a in args {
                    self.expr(a, false);
                }
                self.fresh_v()
            }
        }
    }

    fn is_iter_ty(&self, t: &Ty) -> bool {
        let mut cur = self.resolve(t);
        if let Ty::At(x, _) = cur {
            cur = self.resolve(&x);
        }
        matches!(cur, Ty::Named(n, _) if n == "Iter" || n == "Iter2")
    }

    fn err_e1417(&mut self, line: usize) {
        self.err(
            line,
            Some("E1417"),
            "iterator pipeline is never consumed (add .to_vec(), .collect_in(a), .fold(...), or a for loop)".to_string(),
        );
    }

    fn is_iter_or_map_method_name(name: &str, nargs: usize) -> bool {
        match name {
            "iter" | "into_iter" | "flatten" | "enumerate" | "count" | "sum" | "product" | "min" | "max"
            | "to_vec" | "keys" | "values" | "entries" | "len" => nargs == 0,
            "to_map" => nargs <= 1,
            "map" | "filter" | "filter_map" | "flat_map" | "take" | "take_while" | "skip" | "skip_while"
            | "step_by" | "zip" | "chain" | "chunks" | "windows" | "inspect" | "reduce" | "for_each"
            | "try_reduce" | "try_for_each" | "min_by_key" | "max_by_key" | "find" | "find_map" | "any"
            | "all" | "position" | "partition" | "group_by" | "count_by" | "index_by"
            | "sort_by" | "sort_by_key" | "collect_in" | "get" | "has" => nargs == 1,
            "scan" | "fold" | "try_fold" | "get_or" => nargs == 2,
            "try_fold_ctx" => nargs == 3,
            _ => false,
        }
    }

    fn seq_elem_of(&self, tname: &str) -> Option<Ty> {
        for (tr, tn) in &self.trait_impls {
            if tn != tname {
                continue;
            }
            let len_fn = format!("{}::len[{}]", tr, tname);
            let at_fn = format!("{}::at[{}]", tr, tname);
            if let (Some(lsig), Some(asig)) = (self.sigs.get(&len_fn), self.sigs.get(&at_fn)) {
                if lsig.params.len() == 1
                    && matches!(self.resolve(&lsig.ret), Ty::Int)
                    && asig.params.len() == 2
                    && matches!(self.resolve(&asig.params[1].1), Ty::Int)
                {
                    return Some(asig.ret.clone());
                }
            }
        }
        None
    }

    fn peek_trait_recv(&self, recv: &Expr, name: &str) -> bool {
        let known = match &recv.kind {
            ExprKind::Var(n) => {
                let t = self.vars.iter().rposition(|v| &v.name == n).map(|i| self.vars[i].ty.clone()).map(|t| self.base(&t));
                match t {
                    Some(Ty::Borrow(inner)) => Some(self.base(&inner)),
                    other => other,
                }
            }
            ExprKind::Field { .. } => self.field_chain_type(recv),
            ExprKind::Variant { ty, .. } | ExprKind::StructLit { name: ty, .. } => Some(Ty::Named(ty.clone(), Vec::new())),
            _ => None,
        };
        let Some(t) = known else { return false };
        let t = match t {
            Ty::Unique(x) => self.base(&x),
            other => other,
        };
        if matches!(t, Ty::Dyn(_) | Ty::Param(_)) {
            return true;
        }
        if let Ty::Named(n, _) = &t {
            if matches!(n.as_str(), "Iter" | "Iter2" | "Map" | "Bytes") || (n == "Pair" && !self.adts.contains_key("Pair")) {
                return false;
            }
            return self.trait_impls.iter().any(|(tr, tn)| {
                tn == n && self.trait_decls.get(tr).is_some_and(|ms| ms.iter().any(|m| m == name))
            });
        }
        false
    }

    fn iter_yields_of(&self, t: &Ty, line: usize, allow_map: bool) -> Option<(Ty, Option<Ty>, bool)> {
        let mut cur = self.resolve(t);
        if let Ty::Borrow(x) = cur {
            cur = self.resolve(&x);
        }
        if let Ty::Unique(x) = cur {
            cur = self.resolve(&x);
        }
        if let Ty::At(x, _) = cur {
            cur = self.resolve(&x);
        }
        match cur {
            Ty::Named(n, args) if n == "Iter" && args.len() == 1 => Some((args[0].clone(), None, true)),
            Ty::Named(n, args) if n == "Iter2" && args.len() == 2 => Some((args[1].clone(), Some(args[0].clone()), true)),
            Ty::Vec(el) | Ty::Slice(el) => Some((*el, None, false)),
            Ty::Named(n, args) if n == "Bytes" && args.is_empty() => Some((Ty::Int, None, false)),
            Ty::Option(el) => Some((*el, None, false)),
            Ty::Result(_, ok) => Some((*ok, None, false)),
            Ty::Named(n, args) if n == "Map" && args.len() == 2 => {
                if allow_map {
                    Some((pair_ty(args[0].clone(), args[1].clone()), None, false))
                } else {
                    None
                }
            }
            Ty::Named(n, args) if args.is_empty() => self.seq_elem_of(&n).map(|el| (el, None, false)),
            _ => {
                let _ = line;
                None
            }
        }
    }

    fn for_src_prepare(&mut self, value: &Expr, v: &V, line: usize) -> (Ty, Option<Ty>, Vec<usize>, BTreeSet<String>) {
        if let Some((el, idx2, _)) = self.iter_yields_of(&v.ty, line, true) {
            return (el, idx2, v.roots.iter().copied().collect(), v.srcs.clone());
        }
        let shown = self.show(&v.ty);
        self.err(line, Some("E1401"), format!("`for` cannot iterate over `{}` (expected Vec, Slice, Bytes, a..b, Map, Option, Result, Seq, or Iter)", shown));
        let _ = value;
        (self.fresh(), None, Vec::new(), BTreeSet::new())
    }

    fn eval_iter_cb(
        &mut self,
        arg: &Expr,
        params: Vec<Ty>,
        param_vars: Vec<bool>,
        ret: Ty,
        lent: &mut Vec<(usize, String)>,
        reported: &mut Vec<usize>,
        from: usize,
        op_name: &str,
        in_flat_map: bool,
    ) -> V {
        let prev_non_esc = self.in_non_escaping_arg;
        let prev_exp = self.expected_fn.take();
        let prev_fm = self.in_flat_map_cb;
        self.in_non_escaping_arg = true;
        self.in_flat_map_cb = in_flat_map;
        self.expected_fn = Some((params.clone(), param_vars.clone(), ret.clone(), Vec::new()));
        let fv = self.expr(arg, false);
        self.in_non_escaping_arg = prev_non_esc;
        self.expected_fn = prev_exp;
        self.in_flat_map_cb = prev_fm;
        let var_caps = std::mem::take(&mut self.last_lambda_var_caps);
        for (vid, _) in &var_caps {
            self.root_check(*vid, "changed", arg.line);
            self.changes.push((*vid, "changed"));
        }
        if let ExprKind::Var(vn) = &arg.kind {
            if let Some(caps) = self.tmp_lam_caps.get(vn).cloned() {
                for (vid, _) in caps {
                    self.root_check(vid, "changed", arg.line);
                    self.changes.push((vid, "changed"));
                }
            }
        }
        self.lent_check(lent, reported, from, op_name, arg.line);
        let want_fn = Ty::Fn { params, param_vars, ret: Box::new(ret), effects: Vec::new() };
        self.coerce_in(&fv, &want_fn, arg.line, CoercePos::Param);
        fv
    }

    fn iter_method(&mut self, recv: &Expr, name: &str, args: &[Expr], line: usize) -> Option<V> {
        let pre_lends = self.lent_roots(recv);
        let r = self.expr(recv, false);
        let view = self.view_lends(recv, &r);
        let mut lent = pre_lends.clone();
        for vr in view {
            if !lent.iter().any(|(id, _)| *id == vr.0) {
                lent.push(vr);
            }
        }
        let mut out_roots = r.roots.clone();
        for (id, _) in &lent {
            out_roots.insert(*id);
        }
        let out_srcs = r.srcs.clone();

        let mut base = self.resolve(&r.ty);
        if let Ty::Borrow(x) = base {
            base = self.resolve(&x);
        }
        if let Ty::Unique(x) = base {
            base = self.resolve(&x);
        }
        if let Ty::At(x, _) = base {
            base = self.resolve(&x);
        }

        // Map methods: len, has, get, get_or, keys, values, entries
        if let Ty::Named(mn, margs) = &base {
            if mn == "Map" && margs.len() == 2 {
                let kty = margs[0].clone();
                let vty = margs[1].clone();
                let mut reported = Vec::new();
                match (name, args.len()) {
                    ("len", 0) => return Some(self.mk(Ty::Int, BTreeSet::new())),
                    ("has", 1) => {
                        let from = self.changes.len();
                        let kv = self.expr(&args[0], false);
                        let kt = self.strip_borrow(&kv.ty);
                        self.unify_or_err(&kt, &kty, args[0].line);
                        self.lent_check(&mut lent, &mut reported, from, "has", args[0].line);
                        return Some(self.mk(Ty::Bool, BTreeSet::new()));
                    }
                    ("get", 1) => {
                        let from = self.changes.len();
                        let kv = self.expr(&args[0], false);
                        let kt = self.strip_borrow(&kv.ty);
                        self.unify_or_err(&kt, &kty, args[0].line);
                        self.lent_check(&mut lent, &mut reported, from, "get", args[0].line);
                        return Some(self.mk(Ty::Option(Box::new(vty)), BTreeSet::new()));
                    }
                    ("get_or", 2) => {
                        let from0 = self.changes.len();
                        let kv = self.expr(&args[0], false);
                        let kt = self.strip_borrow(&kv.ty);
                        self.unify_or_err(&kt, &kty, args[0].line);
                        self.lent_check(&mut lent, &mut reported, from0, "get_or", args[0].line);
                        let from1 = self.changes.len();
                        let dv = self.expr(&args[1], true);
                        self.coerce_v(&dv, &vty, args[1].line);
                        self.lent_check(&mut lent, &mut reported, from1, "get_or", args[1].line);
                        return Some(self.mk(vty, BTreeSet::new()));
                    }
                    ("keys", 0) => {
                        let mut out = self.mk(iter_ty(kty), out_srcs);
                        out.roots = out_roots;
                        return Some(out);
                    }
                    ("values", 0) => {
                        let mut out = self.mk(iter_ty(vty), out_srcs);
                        out.roots = out_roots;
                        return Some(out);
                    }
                    ("entries", 0) => {
                        let mut out = self.mk(iter_ty(pair_ty(kty, vty)), out_srcs);
                        out.roots = out_roots;
                        return Some(out);
                    }
                    _ => {}
                }
            }
        }

        // Container `.len()` on Vec, Slice, Bytes
        if name == "len" && args.is_empty() {
            match &base {
                Ty::Vec(_) | Ty::Slice(_) => return Some(self.mk(Ty::Int, BTreeSet::new())),
                Ty::Named(n, a) if n == "Bytes" && a.is_empty() => return Some(self.mk(Ty::Int, BTreeSet::new())),
                _ => {}
            }
        }

        // Identify iter source element(s)
        let Some((elem_ty, idx2_ty, _)) = self.iter_yields_of(&r.ty, line, false) else {
            // Better diagnostic if someone tries .map() directly on Map without .entries()/.keys()/.values()
            if matches!(&base, Ty::Named(mn, _) if mn == "Map") {
                self.err_help(
                    line,
                    "E1402",
                    format!("`Map` has no method `{}`", name),
                    "iterate a Map with `.keys()`, `.values()`, or `.entries()`",
                );
                for a in args {
                    self.expr(a, false);
                }
                return Some(self.fresh_v());
            }
            let shown = self.show(&r.ty);
            self.err(line, Some("E1402"), format!("`{}` has no method `{}`", shown, name));
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        };

        let mut reported = Vec::new();
        let make_iter = |ck: &Self, ty: Ty, roots: BTreeSet<usize>| -> V {
            let mut v = ck.mk(ty, out_srcs.clone());
            v.roots = roots;
            v
        };

        // Handle Iter2[A, B] vs Iter[A]
        if let Some(a_ty) = idx2_ty {
            let b_ty = elem_ty;
            match name {
                "iter" | "into_iter" => return Some(make_iter(self, iter2_ty(a_ty, b_ty), out_roots)),
                "map" => {
                    let rty = self.fresh();
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], rty.clone(), &mut lent, &mut reported, from, name, false);
                    return Some(make_iter(self, iter_ty(rty), out_roots));
                }
                "filter" | "take_while" | "skip_while" => {
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty.clone(), b_ty.clone()], vec![false, false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                    return Some(make_iter(self, iter2_ty(a_ty, b_ty), out_roots));
                }
                "filter_map" => {
                    let rty = self.fresh();
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], Ty::Option(Box::new(rty.clone())), &mut lent, &mut reported, from, name, false);
                    return Some(make_iter(self, iter_ty(rty), out_roots));
                }
                "flat_map" => {
                    let inner_ret = self.fresh();
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], inner_ret.clone(), &mut lent, &mut reported, from, name, true);
                    let zret = self.zonk(&inner_ret);
                    let out_el = if let Some((el, _, _)) = self.iter_yields_of(&zret, args[0].line, false) {
                        el
                    } else {
                        let out_el = self.fresh();
                        self.unify_or_err(&inner_ret, &iter_ty(out_el.clone()), args[0].line);
                        out_el
                    };
                    return Some(make_iter(self, iter_ty(out_el), out_roots));
                }
                "take" | "skip" | "step_by" => {
                    let from = self.changes.len();
                    let nv = self.expr(&args[0], false);
                    self.unify_or_err(&nv.ty, &Ty::Int, args[0].line);
                    self.lent_check(&mut lent, &mut reported, from, name, args[0].line);
                    return Some(make_iter(self, iter2_ty(a_ty, b_ty), out_roots));
                }
                "inspect" => {
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty.clone(), b_ty.clone()], vec![false, false], Ty::Unit, &mut lent, &mut reported, from, name, false);
                    return Some(make_iter(self, iter2_ty(a_ty, b_ty), out_roots));
                }
                "for_each" => {
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], Ty::Unit, &mut lent, &mut reported, from, name, false);
                    return Some(self.mk(Ty::Unit, BTreeSet::new()));
                }
                "fold" => {
                    let from0 = self.changes.len();
                    let init_v = self.expr(&args[0], true);
                    self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                    let acc = init_v.ty;
                    let from1 = self.changes.len();
                    self.eval_iter_cb(&args[1], vec![acc.clone(), a_ty, b_ty], vec![false, false, false], acc.clone(), &mut lent, &mut reported, from1, name, false);
                    return Some(self.mk(acc, BTreeSet::new()));
                }
                "try_fold" => {
                    let from0 = self.changes.len();
                    let init_v = self.expr(&args[0], true);
                    self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                    let acc = init_v.ty;
                    let err_ty = self.fresh();
                    let res_ty = Ty::Result(Box::new(err_ty.clone()), Box::new(acc.clone()));
                    self.iter_err_sites.push((err_ty, line));
                    let from1 = self.changes.len();
                    self.eval_iter_cb(&args[1], vec![acc.clone(), a_ty, b_ty], vec![false, false, false], res_ty.clone(), &mut lent, &mut reported, from1, name, false);
                    return Some(self.mk(res_ty, BTreeSet::new()));
                }
                "try_fold_ctx" => {
                    let from0 = self.changes.len();
                    let init_v = self.expr(&args[0], true);
                    self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                    let from1 = self.changes.len();
                    let ctx_v = self.expr(&args[1], false);
                    let ct = self.strip_borrow(&ctx_v.ty);
                    self.unify_or_err(&ct, &Ty::Named("Context".to_string(), Vec::new()), args[1].line);
                    self.lent_check(&mut lent, &mut reported, from1, name, args[1].line);
                    let acc = init_v.ty;
                    let err_ty = self.fresh();
                    let res_ty = Ty::Result(Box::new(err_ty.clone()), Box::new(acc.clone()));
                    self.iter_err_sites.push((err_ty.clone(), line));
                    self.iter_ctx_err_sites.push((err_ty, line));
                    let from2 = self.changes.len();
                    self.eval_iter_cb(&args[2], vec![ctx_v.ty, acc.clone(), a_ty, b_ty], vec![false, false, false, false], res_ty.clone(), &mut lent, &mut reported, from2, name, false);
                    return Some(self.mk(res_ty, BTreeSet::new()));
                }
                "try_for_each" => {
                    let err_ty = self.fresh();
                    let res_ty = Ty::Result(Box::new(err_ty.clone()), Box::new(Ty::Unit));
                    self.iter_err_sites.push((err_ty, line));
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], res_ty.clone(), &mut lent, &mut reported, from, name, false);
                    return Some(self.mk(res_ty, BTreeSet::new()));
                }
                "find" => {
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty.clone(), b_ty.clone()], vec![false, false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                    return Some(self.mk(Ty::Option(Box::new(pair_ty(a_ty, b_ty))), BTreeSet::new()));
                }
                "find_map" => {
                    let rty = self.fresh();
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], Ty::Option(Box::new(rty.clone())), &mut lent, &mut reported, from, name, false);
                    return Some(self.mk(Ty::Option(Box::new(rty)), BTreeSet::new()));
                }
                "any" | "all" => {
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                    return Some(self.mk(Ty::Bool, BTreeSet::new()));
                }
                "position" => {
                    let from = self.changes.len();
                    self.eval_iter_cb(&args[0], vec![a_ty, b_ty], vec![false, false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                    return Some(self.mk(Ty::Option(Box::new(Ty::Int)), BTreeSet::new()));
                }
                "count" => return Some(self.mk(Ty::Int, BTreeSet::new())),
                "to_vec" => {
                    let pty = pair_ty(a_ty, b_ty);
                    self.iter_vec_elem_sites.push((pty.clone(), line));
                    return Some(self.mk(vec_ty(pty), BTreeSet::new()));
                }
                "collect_in" => {
                    let pty = pair_ty(a_ty, b_ty);
                    let region = match &args[0].kind {
                        ExprKind::Var(rn) => rn.clone(),
                        _ => {
                            self.err(args[0].line, Some("E0201"), "`collect_in` takes an arena name as its argument (R-REG-1)".to_string());
                            return Some(self.fresh_v());
                        }
                    };
                    let rid = self.arena_or_closed(&region, line);
                    if self.is_resource(&pty) || self.linear(&pty) {
                        self.err(line, Some("E0205"), "a resource cannot be collected in an arena (R-REG-5)".to_string());
                    }
                    self.iter_vec_elem_sites.push((pty.clone(), line));
                    return Some(self.mk(Ty::Unique(Box::new(Ty::At(Box::new(Ty::Vec(Box::new(pty))), rid))), BTreeSet::new()));
                }
                "to_map" if args.is_empty() => {
                    self.iter_bound_sites.push((a_ty.clone(), "Hash+Eq+Encode", line, "to_map"));
                    return Some(self.mk(map_ty(a_ty, b_ty), BTreeSet::new()));
                }
                _ => {
                    self.err(line, Some("E1402"), format!("method `{}` is not supported on paired iterator `Iter2`", name));
                    for a in args {
                        self.expr(a, false);
                    }
                    return Some(self.fresh_v());
                }
            }
        }

        // Single-element Iter[A] / Vec / Slice / Bytes / Option / Result / Seq
        match name {
            "iter" | "into_iter" => Some(make_iter(self, iter_ty(elem_ty), out_roots)),
            "map" => {
                let rty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], rty.clone(), &mut lent, &mut reported, from, name, false);
                Some(make_iter(self, iter_ty(rty), out_roots))
            }
            "filter" | "take_while" | "skip_while" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                Some(make_iter(self, iter_ty(elem_ty), out_roots))
            }
            "filter_map" => {
                let rty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], Ty::Option(Box::new(rty.clone())), &mut lent, &mut reported, from, name, false);
                Some(make_iter(self, iter_ty(rty), out_roots))
            }
            "flat_map" => {
                let inner_ret = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], inner_ret.clone(), &mut lent, &mut reported, from, name, true);
                let zret = self.zonk(&inner_ret);
                let out_el = if let Some((el, _, _)) = self.iter_yields_of(&zret, args[0].line, false) {
                    el
                } else {
                    let out_el = self.fresh();
                    self.unify_or_err(&inner_ret, &iter_ty(out_el.clone()), args[0].line);
                    out_el
                };
                Some(make_iter(self, iter_ty(out_el), out_roots))
            }
            "flatten" => {
                let z = self.zonk(&elem_ty);
                if let Some((el, _, _)) = self.iter_yields_of(&z, line, false) {
                    Some(make_iter(self, iter_ty(el), out_roots))
                } else {
                    let el = self.fresh();
                    self.unify_or_err(&elem_ty, &iter_ty(el.clone()), line);
                    Some(make_iter(self, iter_ty(el), out_roots))
                }
            }
            "scan" => {
                let from0 = self.changes.len();
                let init_v = self.expr(&args[0], true);
                self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                let st = init_v.ty;
                let bty = self.fresh();
                let from1 = self.changes.len();
                self.eval_iter_cb(&args[1], vec![st, elem_ty], vec![true, false], Ty::Option(Box::new(bty.clone())), &mut lent, &mut reported, from1, name, false);
                Some(make_iter(self, iter_ty(bty), out_roots))
            }
            "take" | "skip" | "step_by" => {
                let from = self.changes.len();
                let nv = self.expr(&args[0], false);
                self.unify_or_err(&nv.ty, &Ty::Int, args[0].line);
                self.lent_check(&mut lent, &mut reported, from, name, args[0].line);
                Some(make_iter(self, iter_ty(elem_ty), out_roots))
            }
            "enumerate" => Some(make_iter(self, iter2_ty(Ty::Int, elem_ty), out_roots)),
            "zip" => {
                let from = self.changes.len();
                let ov = self.expr(&args[0], false);
                let oview = self.view_lends(&args[0], &ov);
                for vr in oview {
                    if !lent.iter().any(|(id, _)| *id == vr.0) {
                        lent.push(vr);
                    }
                }
                for vr in self.lent_roots(&args[0]) {
                    out_roots.insert(vr.0);
                }
                for id in &ov.roots {
                    out_roots.insert(*id);
                }
                self.lent_check(&mut lent, &mut reported, from, name, args[0].line);
                let b_ty = if let Some((el, None, _)) = self.iter_yields_of(&ov.ty, args[0].line, false) {
                    el
                } else {
                    let b = self.fresh();
                    self.unify_or_err(&ov.ty, &iter_ty(b.clone()), args[0].line);
                    b
                };
                Some(make_iter(self, iter2_ty(elem_ty, b_ty), out_roots))
            }
            "chain" => {
                let from = self.changes.len();
                let ov = self.expr(&args[0], false);
                let oview = self.view_lends(&args[0], &ov);
                for vr in oview {
                    if !lent.iter().any(|(id, _)| *id == vr.0) {
                        lent.push(vr);
                    }
                }
                for vr in self.lent_roots(&args[0]) {
                    out_roots.insert(vr.0);
                }
                for id in &ov.roots {
                    out_roots.insert(*id);
                }
                self.lent_check(&mut lent, &mut reported, from, name, args[0].line);
                if let Some((el, None, _)) = self.iter_yields_of(&ov.ty, args[0].line, false) {
                    self.unify_or_err(&el, &elem_ty, args[0].line);
                } else {
                    self.unify_or_err(&ov.ty, &iter_ty(elem_ty.clone()), args[0].line);
                }
                Some(make_iter(self, iter_ty(elem_ty), out_roots))
            }
            "chunks" | "windows" => {
                let from = self.changes.len();
                let sv = self.expr(&args[0], false);
                self.unify_or_err(&sv.ty, &Ty::Int, args[0].line);
                self.lent_check(&mut lent, &mut reported, from, name, args[0].line);
                let el = match &base {
                    Ty::Named(n, a) if n == "Bytes" && a.is_empty() => Ty::Borrow(Box::new(bytes_ty())),
                    _ => Ty::Borrow(Box::new(slice_ty(elem_ty))),
                };
                Some(make_iter(self, iter_ty(el), out_roots))
            }
            "inspect" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], Ty::Unit, &mut lent, &mut reported, from, name, false);
                Some(make_iter(self, iter_ty(elem_ty), out_roots))
            }
            "fold" => {
                let from0 = self.changes.len();
                let init_v = self.expr(&args[0], true);
                self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                let acc = init_v.ty;
                let from1 = self.changes.len();
                self.eval_iter_cb(&args[1], vec![acc.clone(), elem_ty], vec![false, false], acc.clone(), &mut lent, &mut reported, from1, name, false);
                Some(self.mk(acc, BTreeSet::new()))
            }
            "reduce" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone(), elem_ty.clone()], vec![false, false], elem_ty.clone(), &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Option(Box::new(elem_ty)), BTreeSet::new()))
            }
            "for_each" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], Ty::Unit, &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Unit, BTreeSet::new()))
            }
            "try_fold" => {
                let from0 = self.changes.len();
                let init_v = self.expr(&args[0], true);
                self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                let acc = init_v.ty;
                let err_ty = self.fresh();
                let res_ty = Ty::Result(Box::new(err_ty.clone()), Box::new(acc.clone()));
                self.iter_err_sites.push((err_ty, line));
                let from1 = self.changes.len();
                self.eval_iter_cb(&args[1], vec![acc.clone(), elem_ty], vec![false, false], res_ty.clone(), &mut lent, &mut reported, from1, name, false);
                Some(self.mk(res_ty, BTreeSet::new()))
            }
            "try_fold_ctx" => {
                let from0 = self.changes.len();
                let init_v = self.expr(&args[0], true);
                self.lent_check(&mut lent, &mut reported, from0, name, args[0].line);
                let from1 = self.changes.len();
                let ctx_v = self.expr(&args[1], false);
                let ct = self.strip_borrow(&ctx_v.ty);
                self.unify_or_err(&ct, &Ty::Named("Context".to_string(), Vec::new()), args[1].line);
                self.lent_check(&mut lent, &mut reported, from1, name, args[1].line);
                let acc = init_v.ty;
                let err_ty = self.fresh();
                let res_ty = Ty::Result(Box::new(err_ty.clone()), Box::new(acc.clone()));
                self.iter_err_sites.push((err_ty.clone(), line));
                self.iter_ctx_err_sites.push((err_ty, line));
                let from2 = self.changes.len();
                self.eval_iter_cb(&args[2], vec![ctx_v.ty, acc.clone(), elem_ty], vec![false, false, false], res_ty.clone(), &mut lent, &mut reported, from2, name, false);
                Some(self.mk(res_ty, BTreeSet::new()))
            }
            "try_reduce" => {
                let err_ty = self.fresh();
                self.iter_err_sites.push((err_ty.clone(), line));
                let cb_res = Ty::Result(Box::new(err_ty.clone()), Box::new(elem_ty.clone()));
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone(), elem_ty.clone()], vec![false, false], cb_res, &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Result(Box::new(err_ty), Box::new(Ty::Option(Box::new(elem_ty)))), BTreeSet::new()))
            }
            "try_for_each" => {
                let err_ty = self.fresh();
                let res_ty = Ty::Result(Box::new(err_ty.clone()), Box::new(Ty::Unit));
                self.iter_err_sites.push((err_ty, line));
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], res_ty.clone(), &mut lent, &mut reported, from, name, false);
                Some(self.mk(res_ty, BTreeSet::new()))
            }
            "count" => Some(self.mk(Ty::Int, BTreeSet::new())),
            "sum" => {
                self.iter_bound_sites.push((elem_ty.clone(), "Numeric", line, "sum"));
                Some(self.mk(elem_ty, BTreeSet::new()))
            }
            "product" => {
                self.iter_bound_sites.push((elem_ty.clone(), "Numeric", line, "product"));
                Some(self.mk(elem_ty, BTreeSet::new()))
            }
            "min" | "max" => {
                self.iter_bound_sites.push((elem_ty.clone(), "Ord", line, if name == "min" { "min" } else { "max" }));
                Some(self.mk(Ty::Option(Box::new(elem_ty)), BTreeSet::new()))
            }
            "min_by_key" | "max_by_key" => {
                let kty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], kty.clone(), &mut lent, &mut reported, from, name, false);
                self.iter_bound_sites.push((kty, "Ord", line, if name == "min_by_key" { "min_by_key" } else { "max_by_key" }));
                Some(self.mk(Ty::Option(Box::new(elem_ty)), BTreeSet::new()))
            }
            "find" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Option(Box::new(elem_ty)), BTreeSet::new()))
            }
            "find_map" => {
                let rty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], Ty::Option(Box::new(rty.clone())), &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Option(Box::new(rty)), BTreeSet::new()))
            }
            "any" | "all" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Bool, BTreeSet::new()))
            }
            "position" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                Some(self.mk(Ty::Option(Box::new(Ty::Int)), BTreeSet::new()))
            }
            "partition" => {
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], Ty::Bool, &mut lent, &mut reported, from, name, false);
                self.iter_vec_elem_sites.push((elem_ty.clone(), line));
                Some(self.mk(pair_ty(vec_ty(elem_ty.clone()), vec_ty(elem_ty)), BTreeSet::new()))
            }
            "group_by" => {
                let kty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], kty.clone(), &mut lent, &mut reported, from, name, false);
                self.iter_bound_sites.push((kty.clone(), "Hash+Eq+Encode", line, "group_by"));
                self.iter_vec_elem_sites.push((elem_ty.clone(), line));
                Some(self.mk(map_ty(kty, vec_ty(elem_ty)), BTreeSet::new()))
            }
            "count_by" => {
                let kty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], kty.clone(), &mut lent, &mut reported, from, name, false);
                self.iter_bound_sites.push((kty.clone(), "Hash+Eq+Encode", line, "count_by"));
                Some(self.mk(map_ty(kty, Ty::Int), BTreeSet::new()))
            }
            "index_by" => {
                let kty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], kty.clone(), &mut lent, &mut reported, from, name, false);
                self.iter_bound_sites.push((kty.clone(), "Hash+Eq+Encode", line, "index_by"));
                Some(self.mk(map_ty(kty, elem_ty), BTreeSet::new()))
            }
            "to_map" if args.is_empty() => {
                let kty = self.fresh();
                let vty = self.fresh();
                self.unify_or_err(&elem_ty, &pair_ty(kty.clone(), vty.clone()), line);
                self.iter_bound_sites.push((kty.clone(), "Hash+Eq+Encode", line, "to_map"));
                Some(self.mk(map_ty(kty, vty), BTreeSet::new()))
            }
            "to_map" => {
                let kty = self.fresh();
                let vty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty], vec![false], pair_ty(kty.clone(), vty.clone()), &mut lent, &mut reported, from, name, false);
                self.iter_bound_sites.push((kty.clone(), "Hash+Eq+Encode", line, "to_map"));
                Some(self.mk(map_ty(kty, vty), BTreeSet::new()))
            }
            "sort_by" => {
                let from = self.changes.len();
                let ord_ty = Ty::Named("Ordering".to_string(), Vec::new());
                self.eval_iter_cb(&args[0], vec![elem_ty.clone(), elem_ty.clone()], vec![false, false], ord_ty, &mut lent, &mut reported, from, name, false);
                self.iter_vec_elem_sites.push((elem_ty.clone(), line));
                Some(self.mk(vec_ty(elem_ty), BTreeSet::new()))
            }
            "sort_by_key" => {
                let kty = self.fresh();
                let from = self.changes.len();
                self.eval_iter_cb(&args[0], vec![elem_ty.clone()], vec![false], kty.clone(), &mut lent, &mut reported, from, name, false);
                self.iter_bound_sites.push((kty, "Ord", line, "sort_by_key"));
                self.iter_vec_elem_sites.push((elem_ty.clone(), line));
                Some(self.mk(vec_ty(elem_ty), BTreeSet::new()))
            }
            "to_vec" => {
                self.iter_vec_elem_sites.push((elem_ty.clone(), line));
                Some(self.mk(vec_ty(elem_ty), BTreeSet::new()))
            }
            "collect_in" => {
                let region = match &args[0].kind {
                    ExprKind::Var(rn) => rn.clone(),
                    _ => {
                        self.err(args[0].line, Some("E0201"), "`collect_in` takes an arena name as its argument (R-REG-1)".to_string());
                        return Some(self.fresh_v());
                    }
                };
                let rid = self.arena_or_closed(&region, line);
                if self.is_resource(&elem_ty) || self.linear(&elem_ty) {
                    self.err(line, Some("E0205"), "a resource cannot be collected in an arena (R-REG-5)".to_string());
                }
                self.iter_vec_elem_sites.push((elem_ty.clone(), line));
                Some(self.mk(Ty::Unique(Box::new(Ty::At(Box::new(Ty::Vec(Box::new(elem_ty))), rid))), BTreeSet::new()))
            }
            _ => None,
        }
    }

    fn check_iter_pending(&mut self) {
        for (err_ty, line) in std::mem::take(&mut self.iter_ctx_err_sites) {
            let ez = erase(&self.zonk(&err_ty));
            if matches!(&ez, Ty::Var(_)) {
                self.unify(&err_ty, &Ty::Named("CtxErr".to_string(), Vec::new()));
            } else if !matches!(&ez, Ty::Named(n, a) if n == "CtxErr" && a.is_empty()) {
                self.pending_converts.push(PendingConvert {
                    arg_ty: Ty::Named("CtxErr".to_string(), Vec::new()),
                    ret_ty: ez,
                    arena: None,
                    read_src: None,
                    from_field: false,
                    line,
                    site: crate::parser::inst_site(),
                });
            }
        }
        for (err_ty, line) in std::mem::take(&mut self.iter_err_sites) {
            let ez = self.zonk(&err_ty);
            if !matches!(&ez, Ty::Var(_)) && !self.is_error(&ez) {
                let shown = self.show(&ez);
                self.err(line, Some("E0501"), format!("error type `{}` of `Result` does not implement `Error` (R-RES-1)", shown));
            }
        }
        for (el_ty, line) in std::mem::take(&mut self.iter_vec_elem_sites) {
            let z = self.zonk(&el_ty);
            if !matches!(&z, Ty::Var(_)) {
                self.vec_elem_check(&z, line);
            }
        }
        for (ty, req, line, op) in std::mem::take(&mut self.iter_bound_sites) {
            let mut z = erase(&self.zonk(&ty));
            if let Ty::Borrow(x) = z {
                z = self.resolve(&x);
            }
            if matches!(&z, Ty::Var(_) | Ty::Never) {
                continue;
            }
            if matches!(&z, Ty::Named(n, _) if n == "Classified") {
                let shown = self.show(&z);
                self.err(line, Some("E0601"), format!("`{}` does not implement `{}` required by `.{}()` (R-TRT-1)", shown, req, op));
                continue;
            }
            let ok = match req {
                "Numeric" => {
                    matches!(&z, Ty::Int | Ty::Float | Ty::Width(_))
                        || impl_key(&z).is_some_and(|k| self.trait_impls.contains(&("Numeric".to_string(), k)))
                }
                "Ord" => {
                    matches!(&z, Ty::Int | Ty::Width(_) | Ty::Bool | Ty::Str)
                        || impl_key(&z).is_some_and(|k| self.trait_impls.contains(&("Ord".to_string(), k)))
                }
                "Hash+Eq+Encode" => {
                    matches!(&z, Ty::Int | Ty::Width(_) | Ty::Bool | Ty::Str)
                        || impl_key(&z).is_some_and(|k| {
                            self.trait_impls.contains(&("Hash".to_string(), k.clone()))
                                && self.trait_impls.contains(&("Eq".to_string(), k.clone()))
                                && self.trait_impls.contains(&("Encode".to_string(), k))
                        })
                }
                _ => false,
            };
            if !ok {
                let shown = self.show(&z);
                if req == "Ord" && z == Ty::Float {
                    self.err(
                        line,
                        Some("E0601"),
                        format!("`Float` does not implement `Ord` required by `.{}()` (NaN has no total order; use `.sort_by(...)` with `Ordering`)", op),
                    );
                } else {
                    self.err(line, Some("E0601"), format!("`{}` does not implement `{}` required by `.{}()` (R-TRT-1)", shown, req, op));
                }
            }
        }
    }

    /// A call of a method of a bound of the type parameter `p`: `recv.m(args)` (`recv` is `Some`, lane 035 S1, R-TRT-5) or
    /// `P::m(args)` with no receiver (`None`, lane 283). Both are a call of `Trait::m[P]`, whose signature `check_fn` made
    /// from the trait's declaration; `site` records that name for `mono.rs`.
    fn param_trait_call(&mut self, p: &str, recv: Option<&Expr>, name: &str, args: &[Expr], line: usize, site: &TraitSite) -> V {
        let bounds = self.tbounds.iter().find(|(n, _)| n == p).map(|(_, b)| b.clone()).unwrap_or_default();
        let found = bounds.iter().find(|b| self.trait_decls.get(*b).map_or(false, |ms| ms.iter().any(|m| m == name))).cloned();
        let declaring = bounds.iter().filter(|b| self.trait_decls.get(*b).map_or(false, |ms| ms.iter().any(|m| m == name))).count();
        let shown = if recv.is_some() { format!(".{}()", name) } else { format!("{}::{}()", p, name) };
        if declaring > 1 {
            self.err(line, Some("E0605"), format!("`{}` is ambiguous for `{}`: two of its bounds declare it (R-TRT-5)", shown, p));
            for a in recv.into_iter().chain(args) {
                self.expr(a, false);
            }
            return self.fresh_v();
        }
        let Some(t) = found else {
            self.err(line, Some("E0605"), format!("`{}` is not a method of a bound of `{}` (R-TRT-5)", shown, p));
            for a in recv.into_iter().chain(args) {
                self.expr(a, false);
            }
            return self.fresh_v();
        };
        let fname = format!("{}::{}[{}]", t, name, p);
        // The trait's own declaration decides here (the impl for a type parameter does not exist yet).
        let declared_generic = self.trait_fns.get(&t).is_some_and(|ms| ms.iter().any(|m| m.name == name && !m.tparams.is_empty()));
        if declared_generic {
            self.err(line, Some("E0601"), format!("`{}` is a generic trait method, and a generic method cannot be called in this subset (lane 035 S1)", name));
            for a in recv.into_iter().chain(args) {
                self.expr(a, false);
            }
            return self.fresh_v();
        }
        *site.borrow_mut() = Some(fname.clone());
        self.pkg_facts.trait_calls.push((line, t.clone()));
        let all: Vec<Expr> = recv.into_iter().chain(args).cloned().collect();
        // Lane 576 (D1): the call is checked on copies; the temporary facts found in them move to the original nodes, which templower rewrites.
        let before = (self.temp_facts.temp_bases.len(), self.temp_aliasing.len(), self.temp_copies.len());
        let v = self.call(&fname, &all, line);
        if self.temp_facts.temp_bases.len() > before.0 {
            let orig: Vec<&Expr> = recv.into_iter().chain(args.iter()).collect();
            self.rekey_temp_copies(&all, &orig, before);
        }
        v
    }

    /// A call of a user trait method `recv.m(args)` (R-TRT-1). The receiver's type picks the impl, and the call is
    /// checked as a call of `Trait::m[Type]` with the receiver as its first argument; `site` records that name for
    /// `mono.rs`. `None` when no user trait declares `m`.
    fn trait_method(&mut self, recv: &Expr, name: &str, args: &[Expr], line: usize, site: &TraitSite) -> Option<V> {
        let mut traits: Vec<String> = self.trait_decls.iter().filter(|(_, ms)| ms.iter().any(|m| m == name)).map(|(t, _)| t.clone()).collect();
        if traits.is_empty() {
            return None;
        }
        traits.sort();
        // The receiver's type is read without evaluating it, so the call evaluates it once (in `call` below): a name
        // (its type, a `borrow` receiver being the value it borrows), a variant or a struct literal (its type's name).
        let known = match &recv.kind {
            ExprKind::Var(n) => {
                // The shape of the receiver picks the impl; its region stays in the argument's type (an arena value is no argument
                // of a trait call, E0202 in `call`).
                let t = self.vars.iter().rposition(|v| &v.name == n).map(|i| self.vars[i].ty.clone()).map(|t| self.base(&t));
                match t {
                    Some(Ty::Borrow(inner)) => Some(self.base(&inner)),
                    other => other,
                }
            }
            // Lane 458 (B-1045): a chain of field reads rooted at a name takes its type from the declared field types, so the
            // receiver is still evaluated once (in `call` below). A `dyn` or type-parameter field stays refused (E1401 below).
            ExprKind::Field { .. } => self.field_chain_type(recv).filter(|t| {
                !matches!(t, Ty::Dyn(_) | Ty::Param(_)) && !matches!(t, Ty::Unique(x) if matches!(self.base(x), Ty::Dyn(_) | Ty::Param(_)))
            }),
            _ => None,
        };
        // A receiver of a sealed `dyn` type (lane 035 S3): the trait's declared signature with the receiver's mode, and
        // the site `Trait::m[dyn]`, which `mono.rs` makes a match over the implementors.
        let dyn_recv = match &known {
            Some(Ty::Dyn(s)) => Some((s.clone(), true)),
            Some(Ty::Unique(x)) => match self.base(x) {
                Ty::Dyn(s) => Some((s, false)),
                _ => None,
            },
            _ => None,
        };
        if let Some((tr, counted)) = dyn_recv {
            return Some(self.dyn_method(recv, &tr, counted, name, args, line, site));
        }
        // A receiver of a type parameter takes a method of one of its bounds (lane 035 S1, R-TRT-5): `Trait::m[T]`.
        if let Some(Ty::Param(p)) = &known {
            return Some(self.param_trait_call(p, Some(recv), name, args, line, site));
        }
        let tname = match (&recv.kind, known) {
            (ExprKind::Var(_) | ExprKind::Field { .. }, Some(t)) => {
                let t = match t {
                    Ty::Unique(x) => self.base(&x),
                    other => other,
                };
                match t {
                    Ty::Named(n, _) => Some(n),
                    other => impl_key(&other),
                }
            }
            (ExprKind::Variant { ty, .. } | ExprKind::StructLit { name: ty, .. }, _) => Some(ty.clone()),
            _ => None,
        };
        let tname = match tname {
            Some(t) => t,
            None => {
                let msg = match &recv.kind {
                    ExprKind::Var(n) => format!("`{}` has no struct or enum type, so `.{}()` cannot pick its impl (R-TRT-1)", n, name),
                    _ => format!("`.{}()` needs a name, a variant or a struct literal as its receiver in this subset (R-TRT-1)", name),
                };
                if matches!(recv.kind, ExprKind::Var(_)) {
                    self.err(line, Some("E1401"), msg);
                } else {
                    self.err_help(line, "E1401", msg, "bind the field to a name first: `let f = r.f;` then `f.m()`");
                }
                for a in args {
                    self.expr(a, false);
                }
                return Some(self.fresh_v());
            }
        };
        // Two traits that the type implements and that both declare `name` make the call ambiguous (lane 035 review, B5).
        let implementing: Vec<String> = traits.iter().filter(|t| self.trait_impls.contains(&((*t).clone(), tname.clone()))).cloned().collect();
        if implementing.len() > 1 {
            self.err(line, Some("E0601"), format!("`.{}()` is ambiguous for `{}`: traits {} all declare it (R-TRT-1)", name, tname, implementing.join(" and ")));
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        }
        let impl_trait = implementing.first().cloned();
        let Some(t) = impl_trait else {
            self.err(line, Some("E0601"), format!("trait `{}` is not implemented for `{}` (R-TRT-1)", traits[0], tname));
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        };
        let fname = format!("{}::{}[{}]", t, name, tname);
        if self.generic_trait_method(&fname, name, line) {
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        }
        *site.borrow_mut() = Some(fname.clone());
        self.pkg_facts.trait_calls.push((line, t.clone()));
        let mut all: Vec<Expr> = Vec::with_capacity(args.len() + 1);
        all.push(recv.clone());
        all.extend(args.iter().cloned());
        // Lane 576 (D1): the call is checked on copies; the temporary facts found in them move to the original nodes, which templower rewrites.
        let before = (self.temp_facts.temp_bases.len(), self.temp_aliasing.len(), self.temp_copies.len());
        let v = self.call(&fname, &all, line);
        if self.temp_facts.temp_bases.len() > before.0 {
            let orig: Vec<&Expr> = std::iter::once(recv).chain(args.iter()).collect();
            self.rekey_temp_copies(&all, &orig, before);
        }
        Some(v)
    }

    /// Lane 458 (B-1045): the declared type of a chain of field reads `r.f.g` rooted at a name, read without evaluating it: the struct
    /// each step names is found by the declaration, a `unique` wrapper and a region are removed as they are for a name. `None` when
    /// the root is no variable, a step is not a struct field, or the chain is no chain of fields.
    fn field_chain_type(&self, e: &Expr) -> Option<Ty> {
        let (root, path) = crate::parser::field_path(e)?;
        if path.is_empty() {
            return None;
        }
        let i = self.vars.iter().rposition(|v| v.name == root)?;
        let mut ty = self.vars[i].ty.clone();
        for f in &path {
            let s = self.struct_of(&ty)?;
            ty = self.adts.get(&s)?.fields.iter().find(|(n, _)| n == f)?.1.clone();
        }
        let t = match self.base(&ty) {
            Ty::Borrow(x) => self.base(&x),
            other => other,
        };
        Some(t)
    }

    /// The implicit coercion of a value to `dyn Trait` (lane 035 S3, R-TRT-9). The wrapper's site holds the declared
    /// type; the implementor is written after it, for `mono.rs` (an empty name is the identity: the value is already a
    /// `dyn` of this trait). The mode is kept: `unique T` becomes `unique dyn` by a move, counted `T` stays counted,
    /// and a mode change is E0601 (`own(x)` converts a unique value first). A resource, a `Cell` or an arena value
    /// cannot become a `dyn` (E0601). A borrow `dyn` takes only a `dyn` already (no borrowed coercion in this slice).
    fn check_read_unique_dyn_arg(&mut self, actual: &Ty, expected: &Ty, line: usize) -> bool {
        let exp_inner = match self.resolve(expected) {
            Ty::Borrow(b) => match self.resolve(&b) {
                Ty::Unique(u) => self.resolve(&u),
                _ => return true,
            },
            _ => return true,
        };
        let tr = match exp_inner {
            Ty::Dyn(tr) => tr,
            Ty::Named(n, a) if a.is_empty() && n.ends_with("$dyn") => n.trim_end_matches("$dyn").to_string(),
            _ => return true,
        };
        let mut a = self.resolve(actual);
        if let Ty::Borrow(inner) = a {
            a = self.resolve(&inner);
        }
        if matches!(&a, Ty::Var(_) | Ty::Never) {
            return true;
        }
        match a {
            Ty::Unique(u) => match self.resolve(&u) {
                Ty::Dyn(s) if s == tr => true,
                Ty::Named(n, args) if args.is_empty() && n == format!("{tr}$dyn") => true,
                other => {
                    let shown = self.show(&other);
                    self.err(
                        line,
                        Some("E0601"),
                        format!("`{}` cannot become a `unique dyn {}`: pass a `unique dyn {}` value (R-TRT-9, R-OWN-6)", shown, tr, tr),
                    );
                    false
                }
            },
            Ty::Dyn(s) if s == tr => {
                self.err(
                    line,
                    Some("E0601"),
                    format!("a counted `dyn {}` cannot become a `unique dyn {}`; the mode of a value is kept (R-TRT-9, R-OWN-6)", tr, tr),
                );
                false
            }
            other => {
                let shown = self.show(&other);
                self.err(
                    line,
                    Some("E0601"),
                    format!("a counted `{}` cannot become a `unique dyn {}`; the mode of a value is kept (R-TRT-9, R-OWN-6)", shown, tr),
                );
                false
            }
        }
    }

    fn coerce_dyn(&mut self, arg: &Expr, site: &InstSite, line: usize) -> V {
        let lend = std::mem::take(&mut self.lend_arg);
        let declared = site.borrow().as_ref().and_then(|v| v.first().cloned());
        let Some(declared) = declared else {
            return self.expr(arg, true);
        };
        let target = self.conv(&declared, true, line);
        let read_unique_dyn = declared.name == "borrow"
            && declared.args.first().is_some_and(|a| a.source.as_deref() == Some(READ_UNIQUE_DYN));
        let (unique, borrowed, tr) = match target.clone() {
            Ty::Dyn(s) => (false, false, s),
            Ty::Unique(b) => match *b {
                Ty::Dyn(s) => (true, false, s),
                _ => return self.expr(arg, true),
            },
            Ty::Borrow(b) => match *b {
                Ty::Dyn(s) => (false, true, s),
                Ty::Unique(inner) if read_unique_dyn => match *inner {
                    Ty::Dyn(s) => (true, true, s),
                    _ => return self.expr(arg, true),
                },
                _ => return self.expr(arg, true),
            },
            _ => return self.expr(arg, true),
        };
        // A `dyn` source is read as a move, as a plain value is (a `let` of a `borrow` moves its source, E0102, E0118).
        // lane 129 (U1, B-651): as the argument of a `borrow dyn` parameter it is read as a borrow, so a unique `dyn` can be
        // lent again (R-OWN-2). A `let b: borrow dyn T = d;` still moves `d`: the C backend and the MIR move it into `b`.
        let v = self.expr(arg, !(borrowed && lend));
        let src = self.resolve(&v.ty);
        // lane 325 (B-773, fix round 325b): a `borrow dyn T` PARAMETER, a bare name, passed as the argument of a `borrow dyn T`
        // parameter carries one `Ty::Borrow`; strip it before the comparison. The caller's borrow outlives the call and the C
        // backend moves nothing. Every other site keeps E0601: a `let` of a `borrow dyn` local moves it in C (the source stays
        // usable here), and a field path carries no roots (B-906, lane 319).
        let forwards_param = borrowed
            && lend
            && matches!(&arg.kind, ExprKind::Var(n) if self.vars.iter().rev().find(|v| &v.name == n).is_some_and(|v| v.is_param));
        let peeled = match (&src, forwards_param) {
            (Ty::Borrow(x), true) => self.resolve(x),
            _ => src.clone(),
        };
        let (src_unique, base) = match peeled {
            Ty::Unique(x) => (true, self.resolve(&x)),
            other => (false, other),
        };
        let in_arena = self.arena_in(&v.ty);
        let base = match base {
            Ty::At(x, _) => self.resolve(&x),
            other => other,
        };
        // G1 (DECISIONS 117.38): a read `dyn` parameter (a `// modes: new` file) used where an owned `dyn` is wanted is a borrow
        // that escapes, so the return, field and argument checks name it (E0103, E0106) instead of "not a `dyn`".
        if let Ty::Borrow(x) = &src {
            let inner = self.resolve(x);
            let src_inner_unique = matches!(&inner, Ty::Unique(_));
            let inner = if let Ty::Unique(y) = inner { self.resolve(&y) } else { inner };
            if inner == Ty::Dyn(tr.clone()) {
                let marked = self.read_src(&v).is_some() || self.cur_fn.strip_suffix("$call").is_some_and(|r| self.read_registries.contains(r));
                if !borrowed && marked {
                    return v;
                }
                // Only as the argument of a call (`lend`, so a `dyn` cannot be returned or bound as a borrow) and only in a `// modes: new`
                // file (a read `dyn` parameter, or the call a marked registry generates): an old
                // `borrow dyn` parameter passed on stays E0601, so an unmarked file keeps its verdict.
                if borrowed && marked && lend {
                    if unique && !src_inner_unique {
                        self.err(
                            line,
                            Some("E0601"),
                            format!("a counted `dyn {}` cannot become a `unique dyn {}`; the mode of a value is kept (R-TRT-9, R-OWN-6)", tr, tr),
                        );
                        return self.fresh_v();
                    }
                    // A lent `dyn` is lent again (a read `dyn` parameter passed on, or a registry's generated call): the same
                    // `dyn` to `dyn` coercion that keeps the mode, and the borrow keeps its sources.
                    if let Some(s) = site.borrow_mut().as_mut() {
                        s.truncate(1);
                        s.push(Type { name: String::new(), args: Vec::new(), source: None, region: None });
                    }
                    let mut out = self.mk(target, v.srcs.clone());
                    out.roots = v.roots.clone();
                    return out;
                }
            }
        }
        if base == Ty::Dyn(tr.clone()) {
            // lane 035 review (batch A): a `dyn` to `dyn` keeps the mode, as the table above does for a value (R-TRT-9, R-OWN-6).
            // A `read` `unique dyn` parameter also refuses a counted `dyn` (B-1479).
            if (!borrowed && src_unique != unique) || (borrowed && unique && !src_unique) {
                let msg = if unique {
                    format!("a counted `dyn {}` cannot become a `unique dyn {}`; the mode of a value is kept (R-TRT-9, R-OWN-6)", tr, tr)
                } else {
                    format!("a unique `dyn {}` cannot become a counted `dyn {}`; keep it `unique dyn` (R-TRT-9, R-OWN-6)", tr, tr)
                };
                self.err(line, Some("E0601"), msg);
                return self.fresh_v();
            }
            if let Some(s) = site.borrow_mut().as_mut() {
                s.truncate(1);
                s.push(Type { name: String::new(), args: Vec::new(), source: None, region: None });
            }
            // A `dyn` of a region stays in it, lent or moved (R-REG-2; lane 112 fix round 1: the move kept no region).
            let target = in_arena.map_or(target.clone(), |r| self.put_region(&target, r, true));
            if borrowed {
                // A borrow keeps the roots and sources of its source, so E0118 and E0102 see the `let` as they do for a plain type.
                let mut out = self.mk(target, v.srcs.clone());
                out.roots = v.roots.clone();
                return out;
            }
            return self.mk(target, BTreeSet::new());
        }
        // Lane 507 (B-1475, D4): a counted implementor value (a name, which is not moved, or a literal) given to a `borrow dyn T` parameter,
        // as the argument of a call (`lend`), is lent for the call as a temporary `dyn`, as its copy was. A `unique` implementor, a
        // resource, an arena value, a `Cell`, a value of no implementor and a value that is not an implementor keep E0601 below.
        let lent_value = borrowed
            && lend
            && !unique
            && !src_unique
            && in_arena.is_none()
            && !self.is_resource(&src)
            && matches!(&base, Ty::Named(n, _) if !self.is_unique_name(n) && self.trait_impls.contains(&(tr.clone(), n.clone())) && self.plain(&base) && !self.holds_arena_memory(&base) && !self.holds_shared_cell(&base, &mut HashSet::new()));
        if borrowed && !lent_value {
            self.err_help(line, "E0601", "a value is borrowed as a `dyn` in this slice; only a `dyn` value of the same trait can be passed (R-TRT-9)".to_string(), "pass a `dyn` value, or move the value into a `dyn`");
            return self.fresh_v();
        }
        let implementor = match &base {
            Ty::Named(t, _) => t.clone(),
            _ => {
                let shown = self.show(&src);
                self.err(line, Some("E0601"), format!("`{}` is not a `{}`: only an implementor of the sealed trait `{}` becomes a `dyn` (R-TRT-1, R-TRT-9)", shown, tr, tr));
                return self.fresh_v();
            }
        };
        // lane 035 review (B6): the `Cell` part is defensive. A sealed trait has only nominal implementors (E0608), so a `Cell`
        // value never reaches here with an implementor; the arena part and the resource part are reached (tests trt_9).
        if self.is_resource(&src) || matches!(base, Ty::Cell(_)) || in_arena.is_some() {
            self.err_help(
                line,
                "E0601",
                format!("`{}` is a resource, a `Cell` or an arena value, and cannot become a `dyn` (R-TRT-9, R-OWN-7, R-REG-2)", implementor),
                "a `dyn` may hold only a plain value; keep the resource or arena value out of it",
            );
            return self.fresh_v();
        }
        if src_unique != unique {
            let msg = if unique {
                format!("a counted `{}` cannot become a `unique dyn {}`; the mode of a value is kept (R-TRT-9, R-OWN-6)", implementor, tr)
            } else {
                format!("a unique `{}` cannot become a counted `dyn {}`; keep it `unique dyn` (R-TRT-9, R-OWN-6)", implementor, tr)
            };
            self.err(line, Some("E0601"), msg);
            return self.fresh_v();
        }
        if !self.trait_impls.contains(&(tr.clone(), implementor.clone())) {
            self.err(line, Some("E0601"), format!("trait `{}` is not implemented for `{}` (R-TRT-1)", tr, implementor));
            return self.fresh_v();
        }
        if let Some(s) = site.borrow_mut().as_mut() {
            s.truncate(1);
            s.push(Type { name: implementor, args: Vec::new(), source: None, region: None });
        }
        self.mk(target, BTreeSet::new())
    }

    /// `recv.m(args)` on a `dyn Trait` value (lane 035 S3): the method's signature in the trait, with `Self` the `dyn`.
    /// A `unique self` method needs a unique `dyn` (E0101, R-OWN-1). The call is checked as `Trait::m[dyn]`.
    #[allow(clippy::too_many_arguments)]
    fn dyn_method(&mut self, recv: &Expr, tr: &str, counted: bool, name: &str, args: &[Expr], line: usize, site: &TraitSite) -> V {
        let decl = self.trait_fns.get(tr).and_then(|ms| ms.iter().find(|m| m.name == name)).cloned();
        let Some(decl) = decl.filter(|m| m.params.first().map_or(false, |p| p.name == "self")) else {
            self.err(line, Some("E0601"), format!("`dyn {}` has no method `{}` (R-TRT-1)", tr, name));
            for a in args {
                self.expr(a, false);
            }
            return self.fresh_v();
        };
        let mode = trait_recv_mode(&decl, counted).to_string();
        if mode == "unique" && counted {
            self.err(
                line,
                Some("E0101"),
                format!("`.{}()` takes `unique self`, and the receiver is a counted `dyn {}`; only a unique `dyn` can be changed (R-OWN-1, R-TRT-9)", name, tr),
            );
            for a in args {
                self.expr(a, false);
            }
            return self.fresh_v();
        }
        let dynty = Ty::Dyn(tr.to_string());
        // G6 (DECISIONS 117.38): the other parameters and their read flags come from the declaration normalised, `Self` read as
        // the `dyn`, as in a direct call and a bound call. As written in an unmarked trait, or when it does not normalise.
        let dyn_ast = crate::parser::Type { name: "dyn".to_string(), args: vec![crate::parser::Type { name: tr.to_string(), args: Vec::new(), source: None, region: None }], source: None, region: None };
        let norm = if decl.read_default { self.normalised_decl_as(&decl, &dyn_ast, &[]) } else { None };
        let mut params = Vec::new();
        for (i, p) in decl.params.iter().enumerate() {
            let t = if i > 0 {
                let q = norm.as_ref().and_then(|nd| nd.params.get(i)).unwrap_or(p);
                let inner = q.ty.args.first().filter(|_| q.ty.name == "var").unwrap_or(&q.ty);
                if q.ty.name == "var" && inner.name == "Slice" && !inner.args.is_empty() {
                    self.conv_typed_slice(inner, line, true)
                } else {
                    self.conv(inner, true, line)
                }
            } else {
                match mode.as_str() {
                    "borrow" => Ty::Borrow(Box::new(dynty.clone())),
                    "unique" => Ty::Unique(Box::new(dynty.clone())),
                    _ => dynty.clone(),
                }
            };
            params.push((p.name.clone(), t));
        }
        let ret = match &decl.ret {
            Some(t) => self.conv(t, true, line),
            None => Ty::Unit,
        };
        let fname = format!("{}::{}[dyn]", tr, name);
        let var_params: Vec<bool> = decl.params.iter().map(|p| p.ty.name == "var").collect();
        let reads: Vec<bool> = match &norm {
            Some(nd) => nd.params.iter().enumerate().map(|(i, p)| i > 0 && p.read).collect(),
            None => vec![false; var_params.len()],
        };
        let read_unique_dyn: Vec<bool> = match &norm {
            Some(nd) => nd.params.iter().enumerate().map(|(i, p)| i > 0 && is_read_unique_dyn_ast(&p.ty)).collect(),
            None => vec![false; var_params.len()],
        };
        // lane 035 review (batch A): the trait's declared `borrow[p]` result source, as a concrete call has (E0118).
        let ret_src = decl_ret_src(&decl.ret);
        self.sigs.insert(
            fname.clone(),
            Sig {
                params,
                reads,
                read_unique_dyn,
                var_params,
                ret,
                ret_src,
                tparams: Vec::new(),
                idempotent_fn_params: Vec::new(),
                needs_converts: Vec::new(),
            },
        );
        *site.borrow_mut() = Some(fname.clone());
        self.pkg_facts.trait_calls.push((line, tr.to_string()));
        let mut all: Vec<Expr> = vec![recv.clone()];
        all.extend(args.iter().cloned());
        // Lane 576 (D1): the call is checked on copies; the temporary facts found in them move to the original nodes, which templower rewrites.
        let before = (self.temp_facts.temp_bases.len(), self.temp_aliasing.len(), self.temp_copies.len());
        let v = self.call(&fname, &all, line);
        if self.temp_facts.temp_bases.len() > before.0 {
            let orig: Vec<&Expr> = std::iter::once(recv).chain(args.iter()).collect();
            self.rekey_temp_copies(&all, &orig, before);
        }
        v
    }

    /// R-REG-3 (lane 111): a parameter or result type that is an `arena` or carries a region is E0203.
    fn check_sig_names_no_arena(&mut self, f: &FnDef) {
        let help = ARENA_REWRITES;
        for p in f.params.iter().filter(|p| names_arena(&p.ty)) {
            self.err_help(f.line, "E0203", format!("parameter `{}` of `{}` names an arena; no signature names an arena (R-REG-3)", p.name, f.name), help);
        }
        if f.ret.as_ref().is_some_and(names_arena) {
            self.err_help(f.line, "E0203", format!("the result of `{}` names an arena; no signature names an arena (R-REG-3)", f.name), help);
        }
    }

    /// Lane 315 (DECISIONS 117.315 D1, D4; docs/design/FFI_DESIGN.md section 18): the attributes before a `struct`, a
    /// `resource type` match their schema (E0707, R-META-1): `@foreign(lib:, reason:, closes:)` on a `resource type`
    /// (a foreign handle: no field, no `on_unwind` written) and `@repr(c)` or `@repr(c, ctype: "name")` on a counted `struct`
    /// of scalar fields. Another place for either, or a `@repr(c)` struct whose layout is not scalar, is E1505 (R-CTX-5).
    fn check_type_attrs(&mut self, prog: &Program) {
        // Lane 315 fix B2: a foreign handle lives in a local, an `Option` or a `Result` only. A holder's `close()` and a `with`
        // block drop the inner resources without calling their closers, so a handle in a field or a variant payload would leak.
        for s in prog.structs.iter().filter(|s| !s.is_handle() && !s.is_repr_c()) {
            let what = if s.resource { "resource type" } else if s.unique { "unique type" } else { "struct" };
            for (fname, fty) in &s.fields {
                if let Some(h) = self.foreign_types.handle_named_in(fty) {
                    self.err(
                        s.line,
                        Some("E1505"),
                        format!(
                            "field `{}` of the {} `{}` holds the foreign handle `{}`: a handle lives in a local, an `Option` or a `Result` only, because closing the holder does not call the handle's C closer (R-CTX-5)",
                            fname, what, s.name, h
                        ),
                    );
                }
            }
        }
        for e in &prog.enums {
            for (vname, tys) in &e.variants {
                if let Some(h) = tys.iter().find_map(|t| self.foreign_types.handle_named_in(t)) {
                    self.err(
                        e.line,
                        Some("E1505"),
                        format!(
                            "variant `{}` of the enum `{}` holds the foreign handle `{}` in its payload: a handle lives in a local, an `Option` or a `Result` only (R-CTX-5)",
                            vname, e.name, h
                        ),
                    );
                }
            }
        }
        for s in &prog.structs {
            for a in s.attrs.iter().filter(|a| a.name != "foreign" && a.name != "repr") {
                self.err(a.line, Some("E0707"), format!("unregistered attribute `@{}` on `{}` (a type takes `@foreign` on a resource type and `@repr`)", a.name, s.name));
            }
            if let Some(second) = s.attrs.iter().filter(|a| a.name == "foreign").nth(1) {
                self.err(second.line, Some("E0707"), format!("`@foreign` is written twice on `{}`", s.name));
            }
            if let Some(second) = s.attrs.iter().filter(|a| a.name == "repr").nth(1) {
                self.err(second.line, Some("E0707"), format!("`@repr` is written twice on `{}`", s.name));
            }
            if let Some(a) = s.attr("foreign") {
                if !s.resource {
                    self.err(a.line, Some("E0707"), format!("`@foreign` on `{}`: a type takes it only on a `resource type` (a foreign handle closed by a C function)", s.name));
                } else {
                    self.check_handle_attr(s, a);
                }
            }
            if let Some(a) = s.attr("repr") {
                self.check_repr_attr(&s.name, a);
                if s.unique || s.resource {
                    let what = if s.resource { "the resource" } else { "the unique type" };
                    self.err(a.line, Some("E1505"), format!("`@repr(c)` on {} `{}`: only a counted `struct` of scalar fields has a C layout (R-CTX-5)", what, s.name));
                } else if s.is_repr_c() {
                    if s.fields.is_empty() {
                        self.err(a.line, Some("E1505"), format!("`@repr(c)` struct `{}` has no fields; a C struct needs at least one (R-CTX-5)", s.name));
                    }
                    for (fname, fty) in &s.fields {
                        let scalar = fty.args.is_empty() && fty.region.is_none() && C_SCALARS.contains(&fty.name.as_str());
                        if !scalar {
                            let kind = if fty.region.as_ref().is_some_and(|r| !r.is_empty()) {
                                "a value of an arena"
                            } else if self.foreign_types.handle_in(fty).is_some() {
                                "a foreign handle"
                            } else if fty.name == "Bytes" || fty.name == "Str" {
                                "a buffer or string"
                            } else if prog.structs.iter().any(|o| o.name == fty.name) {
                                "a struct"
                            } else {
                                "not a C scalar"
                            };
                            self.err(
                                a.line,
                                Some("E1505"),
                                format!(
                                    "field `{}` of `@repr(c)` struct `{}` has type `{}`, which is {}: a `@repr(c)` field is `Int`, `Int8`..`Int64`, `UInt8`..`UInt64`, `Float` or `Bool` (R-CTX-5)",
                                    fname,
                                    s.name,
                                    written(fty),
                                    kind
                                ),
                            );
                        }
                    }
                }
            }
        }
    }

    /// The schema of `@foreign(lib: X, reason: "..", closes: c_name)` on the `resource type` `s` (D1).
    fn check_handle_attr(&mut self, s: &crate::parser::StructDef, attr: &crate::parser::Attr) {
        let n = &s.name;
        let mut seen: Vec<&str> = Vec::new();
        for arg in &attr.args {
            let Some(key) = arg.key.as_deref() else {
                self.err(attr.line, Some("E0707"), format!("`@foreign` on the handle `{}` takes named arguments only (`lib:`, `reason:`, `closes:`)", n));
                continue;
            };
            if seen.contains(&key) {
                self.err(attr.line, Some("E0707"), format!("`@foreign` on the handle `{}` has `{}:` twice", n, key));
            }
            seen.push(key);
            let problem = match (key, &arg.value) {
                ("lib", AttrVal::Path(p)) if p.len() == 1 => None,
                ("lib", _) => Some(format!("`lib:` of `@foreign` on the handle `{}` must be one name, a `[foreign.X]` section of the package manifest", n)),
                ("reason", AttrVal::Lit(Lit::Str(_))) => None,
                ("reason", _) => Some(format!("`reason:` of `@foreign` on the handle `{}` must be a string", n)),
                ("closes", AttrVal::Path(p)) if p.len() == 1 && is_c_identifier(&p[0]) => None,
                ("closes", _) => Some(format!("`closes:` of `@foreign` on the handle `{}` must be one name, the C function `void name(void *)` that closes it", n)),
                _ => Some(format!("`@foreign` on the handle `{}` has no argument `{}:` (it takes `lib:`, `reason:` and `closes:`)", n, key)),
            };
            if let Some(msg) = problem {
                self.err(attr.line, Some("E0707"), msg);
            }
        }
        for (key, what) in [
            ("lib", "naming a `[foreign.X]` section of the package manifest"),
            ("reason", "a string stating how long the C object lives, that C never returns NULL for a plain handle, and that the closer cannot fail"),
            ("closes", "the C function `void name(void *)` that closes the handle"),
        ] {
            if !attr.args.iter().any(|a| a.key.as_deref() == Some(key)) {
                self.err(attr.line, Some("E0707"), format!("`@foreign` on the handle `{}` needs `{}:`, {}", n, key, what));
            }
        }
        if !s.fields.is_empty() {
            self.err(s.line, Some("E0707"), format!("a foreign handle `{}` has no field written: the C pointer is hidden, so write `{{ }}` (R-OWN-7)", n));
        }
        if s.unwind.is_some() && !s.synth_unwind {
            self.err(s.line, Some("E0707"), format!("a foreign handle `{}` has no `on_unwind` written: the compiler writes it, and it calls the C closer once (R-OWN-9)", n));
        }
    }

    /// The schema of `@repr(c)` and `@repr(c, ctype: "name")` (D4): the layout `c`, and the library's own type as a C identifier.
    fn check_repr_attr(&mut self, name: &str, attr: &crate::parser::Attr) {
        match attr.args.first() {
            Some(a) if a.key.is_none() && matches!(&a.value, AttrVal::Path(p) if p.len() == 1 && p[0] == "c") => {}
            _ => self.err(attr.line, Some("E0707"), format!("`@repr` on `{}` takes the layout `c` first: `@repr(c)` or `@repr(c, ctype: \"name\")`", name)),
        }
        let mut seen: Vec<&str> = Vec::new();
        for arg in attr.args.iter().skip(1) {
            let Some(key) = arg.key.as_deref() else {
                self.err(attr.line, Some("E0707"), format!("`@repr` on `{}` takes `c` first, then named arguments (`ctype:`)", name));
                continue;
            };
            if seen.contains(&key) {
                self.err(attr.line, Some("E0707"), format!("`@repr` on `{}` has `{}:` twice", name, key));
            }
            seen.push(key);
            match (key, &arg.value) {
                ("ctype", AttrVal::Lit(Lit::Str(s))) if is_c_identifier(s) => {}
                ("ctype", _) => self.err(attr.line, Some("E0707"), format!("`ctype:` of `@repr` on `{}` must be a string holding a C identifier", name)),
                _ => self.err(attr.line, Some("E0707"), format!("`@repr` on `{}` has no argument `{}:` (it takes `ctype:`)", name, key)),
            }
        }
    }

    /// Lane 221 (DECISIONS 116.183 D1 to D4; docs/design/FFI_DESIGN.md sections 4 to 6): a function's attributes match their
    /// schema (E0707, R-META-1; registered attributes are `@foreign` and `@export`),
    /// and a `@foreign` signature uses only types that are stable across the C ABI (E1505, R-CTX-5; an arena in it is E0203,
    /// reported by `check_sig_names_no_arena`).
    fn check_foreign(&mut self, f: &FnDef) {
        for a in f.attrs.iter().filter(|a| a.name != "foreign" && a.name != "export") {
            self.err(
                a.line,
                Some("E0707"),
                format!("unregistered attribute `@{}` on `{}` (registered function attributes are `@foreign` and `@export`)", a.name, f.name),
            );
        }
        if let Some(second) = f.attrs.iter().filter(|a| a.name == "foreign").nth(1) {
            self.err(second.line, Some("E0707"), format!("`@foreign` is written twice on `{}`", f.name));
        }
        let Some(attr) = f.foreign_attr() else {
            return;
        };
        let mut seen: Vec<&str> = Vec::new();
        for arg in &attr.args {
            let Some(key) = arg.key.as_deref() else {
                self.err(attr.line, Some("E0707"), format!("`@foreign` on `{}` takes named arguments only (`lib:`, `reason:`, `symbol:`, `blocking:`, `deadline:`)", f.name));
                continue;
            };
            if seen.contains(&key) {
                self.err(attr.line, Some("E0707"), format!("`@foreign` on `{}` has `{}:` twice", f.name, key));
            }
            seen.push(key);
            let problem = match (key, &arg.value) {
                ("lib", AttrVal::Path(p)) if p.len() == 1 => None,
                ("lib", _) => Some(format!("`lib:` of `@foreign` on `{}` must be one name, a `[foreign.X]` section of the package manifest", f.name)),
                ("reason", AttrVal::Lit(Lit::Str(_))) => None,
                ("reason", _) => Some(format!("`reason:` of `@foreign` on `{}` must be a string", f.name)),
                ("symbol", AttrVal::Lit(Lit::Str(s))) if is_c_identifier(s) => None,
                ("symbol", _) => Some(format!("`symbol:` of `@foreign` on `{}` must be a string holding a C identifier", f.name)),
                ("blocking", AttrVal::Lit(Lit::Bool(true))) => None,
                ("blocking", _) => Some(format!("`blocking:` of `@foreign` on `{}` must be `true`", f.name)),
                ("deadline", AttrVal::Lit(Lit::Int(n))) if (1..=600_000).contains(n) => None,
                ("deadline", _) => Some(format!("`deadline:` of `@foreign` on `{}` must be an integer number of milliseconds from 1 to 600000", f.name)),
                _ => Some(format!("`@foreign` on `{}` has no argument `{}:` (takes `lib:`, `reason:`, `symbol:`, `blocking:` and `deadline:`)", f.name, key)),
            };
            if let Some(msg) = problem {
                self.err(attr.line, Some("E0707"), msg);
            }
        }
        if !attr.args.iter().any(|a| a.key.as_deref() == Some("lib")) {
            self.err(attr.line, Some("E0707"), format!("`@foreign` on `{}` needs `lib:` naming a `[foreign.X]` section of the package manifest", f.name));
        }
        if !attr.args.iter().any(|a| a.key.as_deref() == Some("reason")) {
            self.err(
                attr.line,
                Some("E0707"),
                format!("`@foreign` on `{}` needs `reason:`, a string stating the caller-side contract (what C reads or writes, and that it keeps nothing)", f.name),
            );
        }
        let has_blocking = attr.args.iter().any(|a| a.key.as_deref() == Some("blocking"));
        let has_deadline = attr.args.iter().any(|a| a.key.as_deref() == Some("deadline"));
        let blocking = is_foreign_blocking(f);
        if blocking && !has_deadline {
            self.err(
                attr.line,
                Some("E0803"),
                format!("blocking `@foreign` function `{}` needs `deadline: <ms>` (R-CAN-3)", f.name),
            );
        }
        if has_deadline && !has_blocking {
            self.err(
                attr.line,
                Some("E0707"),
                format!("`deadline:` on `@foreign` function `{}` requires `blocking: true`", f.name),
            );
        }
        // Lane 315 fix P1: only a handle's own close consumes it. A `@foreign` function that is the C closer of a handle would let
        // Caiman call it and then close the handle a second time.
        if let Some(sym) = f.foreign_symbol() {
            if self.foreign_types.closers().iter().any(|c| *c == sym) {
                self.err(
                    f.line,
                    Some("E1505"),
                    format!(
                        "`@foreign` function `{}` has the C symbol `{}`, which is the closer of a foreign handle: only the handle's own `close()` (or a `with` block or an unwind) consumes it, so a second declaration would close it twice (R-CTX-5)",
                        f.name, sym
                    ),
                );
            }
        }
        // One C signature with a written result (R-CTX-5).
        if !f.tparams.is_empty() {
            self.err(f.line, Some("E1505"), format!("`@foreign` function `{}` has type parameters; a C function has one signature (R-CTX-5)", f.name));
        }
        if f.infer_ret {
            self.err(f.line, Some("E1505"), format!("write the result type of `@foreign` function `{}` (R-CTX-5)", f.name));
        }
        let mut unique_bytes_count = 0usize;
        for p in f.params.iter().filter(|p| !names_arena(&p.ty)) {
            match foreign_param_abi_for(&p.ty, &self.foreign_types, blocking) {
                Ok(CAbi::UniqueBytes) => {
                    unique_bytes_count += 1;
                    if unique_bytes_count > 1 {
                        self.err(
                            f.line,
                            Some("E1505"),
                            format!(
                                "parameter `{}` of blocking `@foreign` function `{}` is a second `unique Bytes`: at most one `unique Bytes` parameter may cross a blocking call, because the moved buffer comes back in the result (R-CTX-5)",
                                p.name, f.name
                            ),
                        );
                    }
                }
                Ok(_) => {}
                Err(why) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!("parameter `{}` of `@foreign` function `{}` has type `{}`, which is not stable across the C ABI: {} (R-CTX-5)", p.name, f.name, written(&p.ty), why),
                    );
                }
            }
        }
        if let Some(r) = f.ret.as_ref().filter(|r| !names_arena(r)) {
            if let Err(why) = foreign_result_abi_for(r, &self.foreign_types, blocking, unique_bytes_count > 0) {
                self.err(
                    f.line,
                    Some("E1505"),
                    format!("the result `{}` of `@foreign` function `{}` is not stable across the C ABI: {} (R-CTX-5)", written(r), f.name, why),
                );
            }
        }
    }

    /// `B-2389` (lane 184; docs/design/FFI_DESIGN.md section 10): `@export(symbol: "...")` on a `pub fn`
    /// with an explicit result type, no type parameters, empty effects, and F1 export-stable parameter/result types.
    fn check_export(
        &mut self,
        f: &FnDef,
        inferred: &BTreeMap<String, Vec<String>>,
        seen_export_symbols: &mut HashMap<String, String>,
    ) {
        if let Some(second) = f.attrs.iter().filter(|a| a.name == "export").nth(1) {
            self.err(second.line, Some("E0707"), format!("`@export` is written twice on `{}`", f.name));
        }
        let Some(attr) = f.export_attr() else {
            return;
        };
        if f.foreign_attr().is_some() {
            self.err(
                attr.line,
                Some("E0707"),
                format!("`@export` and `@foreign` cannot both be written on `{}`", f.name),
            );
        }
        let mut seen_keys: Vec<&str> = Vec::new();
        let mut sym_val: Option<&str> = None;
        for arg in &attr.args {
            let Some(key) = arg.key.as_deref() else {
                self.err(
                    attr.line,
                    Some("E0707"),
                    format!("`@export` on `{}` takes named arguments only (`symbol:`)", f.name),
                );
                continue;
            };
            if seen_keys.contains(&key) {
                self.err(attr.line, Some("E0707"), format!("`@export` on `{}` has `{}:` twice", f.name, key));
            }
            seen_keys.push(key);
            match (key, &arg.value) {
                ("symbol", AttrVal::Lit(Lit::Str(s))) if is_c_identifier(s) => {
                    if sym_val.is_none() {
                        sym_val = Some(s.as_str());
                    }
                }
                ("symbol", _) => {
                    self.err(
                        attr.line,
                        Some("E0707"),
                        format!("`symbol:` of `@export` on `{}` must be a string holding a C identifier", f.name),
                    );
                }
                _ => {
                    self.err(
                        attr.line,
                        Some("E0707"),
                        format!("`@export` on `{}` has no argument `{}:` (it takes `symbol:`)", f.name, key),
                    );
                }
            }
        }
        if !attr.args.iter().any(|a| a.key.as_deref() == Some("symbol")) {
            self.err(
                attr.line,
                Some("E0707"),
                format!("`@export` on `{}` needs `symbol:`, a string holding a C identifier", f.name),
            );
        }
        if let Some(sym) = sym_val {
            if sym.starts_with("rt_") || sym.starts_with("cm_runtime") || sym == "main" {
                self.err(
                    attr.line,
                    Some("E0707"),
                    format!("`symbol:` of `@export` on `{}` cannot be `{}` (reserved runtime or entry symbol)", f.name, sym),
                );
            } else if let Some(prev) = seen_export_symbols.get(sym) {
                self.err(
                    attr.line,
                    Some("E0707"),
                    format!("duplicate `@export` symbol `{}` on `{}` (already exported by `{}`)", sym, f.name, prev),
                );
            } else {
                seen_export_symbols.insert(sym.to_string(), f.name.clone());
            }
        }

        if !f.is_pub {
            self.err(
                f.line,
                Some("E1505"),
                format!("`@export` function `{}` must be `pub fn` (R-CTX-5)", f.name),
            );
        }
        if !f.tparams.is_empty() {
            self.err(
                f.line,
                Some("E1505"),
                format!("`@export` function `{}` has type parameters; a C export has one signature (R-CTX-5)", f.name),
            );
        }
        if f.infer_ret {
            self.err(
                f.line,
                Some("E1505"),
                format!("write the result type of `@export` function `{}` (R-CTX-5)", f.name),
            );
        }
        let effs: Vec<String> = if let Some(declared) = &f.effects {
            declared.clone()
        } else if !f.is_pub {
            inferred.get(&f.name).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        for eff in effs {
            self.err(
                f.line,
                Some("E1505"),
                format!(
                    "`@export` function `{}` cannot have effect `{}` (exports run synchronously with empty effects) (R-CTX-5)",
                    f.name, eff
                ),
            );
        }
        for p in f.params.iter().filter(|p| !names_arena(&p.ty)) {
            match export_param_abi(&p.ty, &self.foreign_types) {
                Ok(
                    CAbi::Scalar
                    | CAbi::BorrowBytes
                    | CAbi::BorrowStr
                    | CAbi::VarBytes
                    | CAbi::BorrowSliceFloat
                    | CAbi::VarSliceFloat
                    | CAbi::BorrowSliceInt
                    | CAbi::VarSliceInt,
                ) => {}
                Ok(CAbi::UniqueBytes) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "parameter `{}` of `@export` function `{}` has type `{}`, which cannot cross `@export` (R-CTX-5)",
                            p.name, f.name, written(&p.ty)
                        ),
                    );
                }
                Ok(CAbi::BorrowHandle(h)) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "parameter `{}` of `@export` function `{}` has type `{}`, which is not in the F1 export-stable set: foreign handle `{}` cannot cross `@export` (R-CTX-5)",
                            p.name, f.name, written(&p.ty), h
                        ),
                    );
                }
                Ok(CAbi::Repr(s)) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "parameter `{}` of `@export` function `{}` has type `{}`, which is not in the F1 export-stable set: `@repr(c)` struct `{}` cannot cross `@export` (R-CTX-5)",
                            p.name, f.name, written(&p.ty), s
                        ),
                    );
                }
                Err(why) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "parameter `{}` of `@export` function `{}` has type `{}`, which is not stable across the C ABI: {} (R-CTX-5)",
                            p.name, f.name, written(&p.ty), why
                        ),
                    );
                }
            }
        }
        if let Some(r) = f.ret.as_ref().filter(|r| !names_arena(r)) {
            match foreign_result_abi(r, &self.foreign_types) {
                Ok(CResult::Scalar | CResult::Unit) => {}
                Ok(CResult::Str) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "the result `{}` of `@export` function `{}` is not in the F1 export-stable set: `Str` cannot be returned across `@export` (R-CTX-5)",
                            written(r), f.name
                        ),
                    );
                }
                Ok(CResult::OptStr) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "the result `{}` of `@export` function `{}` is not in the F1 export-stable set: `Option[Str]` cannot be returned across `@export` (R-CTX-5)",
                            written(r), f.name
                        ),
                    );
                }
                Ok(CResult::Handle(h) | CResult::OptHandle(h)) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "the result `{}` of `@export` function `{}` is not in the F1 export-stable set: foreign handle `{}` cannot be returned across `@export` (R-CTX-5)",
                            written(r), f.name, h
                        ),
                    );
                }
                Ok(CResult::Repr(s)) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "the result `{}` of `@export` function `{}` is not in the F1 export-stable set: `@repr(c)` struct `{}` cannot be returned across `@export` (R-CTX-5)",
                            written(r), f.name, s
                        ),
                    );
                }
                Ok(CResult::Blocking { .. }) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "the result `{}` of `@export` function `{}` is not in the F1 export-stable set (R-CTX-5)",
                            written(r), f.name
                        ),
                    );
                }
                Err(why) => {
                    self.err(
                        f.line,
                        Some("E1505"),
                        format!(
                            "the result `{}` of `@export` function `{}` is not stable across the C ABI: {} (R-CTX-5)",
                            written(r), f.name, why
                        ),
                    );
                }
            }
        }
    }

    /// The user traits (R-TRT-1): declarations, the impls (one per trait and type, R-TRT-3), and the conformance of
    /// each impl to its trait's method signatures (R-TRT-8, E0608).
    fn check_traits(&mut self, prog: &Program) {
        for t in &prog.traits {
            if self.trait_decls.contains_key(&t.name) {
                self.err(t.line, Some("E1402"), format!("trait `{}` is declared twice", t.name));
                continue;
            }
            self.trait_decls.insert(t.name.clone(), t.methods.iter().map(|m| m.name.clone()).collect());
            self.trait_fns.insert(t.name.clone(), t.methods.clone());
            for m in &t.methods {
                self.check_sig_names_no_arena(m);
            }
        }
        // A sealed trait with no implementor has no value of its `dyn`, and no enum to lower it to (R-TRT-10).
        for t in prog.traits.iter().filter(|t| t.sealed) {
            if !prog.trait_impls.iter().any(|ti| ti.trait_name == t.name) {
                self.err(t.line, Some("E0601"), format!("sealed trait `{}` has no implementor, so no value is a `dyn {}` (R-TRT-10)", t.name, t.name));
            }
        }
        for ti in &prog.trait_impls {
            let Some(decl) = prog.traits.iter().find(|t| t.name == ti.trait_name) else {
                self.err(ti.line, Some("E1402"), format!("unknown trait `{}`", ti.trait_name));
                continue;
            };
            if !self.adts.contains_key(&ti.type_name) && !builtin_impl_type(&ti.type_name) {
                self.err(ti.line, Some("E1402"), format!("unknown type `{}` in `impl {} for {}`", ti.type_name, ti.trait_name, ti.type_name));
                continue;
            }
            if self.sealed.contains(&ti.trait_name) && !self.adts.contains_key(&ti.type_name) {
                self.err(
                    ti.line,
                    Some("E0608"),
                    format!("`impl {} for {}`: a sealed trait takes only a nominal type of its own package (R-TRT-10)", ti.trait_name, ti.type_name),
                );
                continue;
            }
            if !self.trait_impls.insert((ti.trait_name.clone(), ti.type_name.clone())) {
                self.err(ti.line, Some("E0603"), format!("`{}` is implemented for `{}` twice (R-TRT-3)", ti.trait_name, ti.type_name));
                continue;
            }
            for m in &decl.methods {
                if !ti.methods.contains(&m.name) {
                    self.err(ti.line, Some("E0608"), format!("`impl {} for {}` is missing `{}` (R-TRT-8)", ti.trait_name, ti.type_name, m.name));
                }
            }
            for name in &ti.methods {
                let Some(sig) = decl.methods.iter().find(|m| &m.name == name) else {
                    self.err(ti.line, Some("E0608"), format!("`impl {} for {}` has `{}`, which the trait does not declare (R-TRT-8)", ti.trait_name, ti.type_name, name));
                    continue;
                };
                let full = format!("{}::{}[{}]", ti.trait_name, name, ti.type_name);
                if let Some(f) = prog.fns.iter().find(|f| f.name == full) {
                    // R-TRT-8 compares the normalised modes (D3), so `self` matches whatever spelling the trait and impl use.
                    if let Some(want) = self.normalised_decl(sig, &ti.type_name) {
                        if let Some(why) = signature_mismatch(&want, f, &ti.type_name) {
                            self.err(f.line, Some("E0608"), format!("`{}` in `impl {} for {}` {} (R-TRT-8)", name, ti.trait_name, ti.type_name, why));
                        }
                    }
                }
            }
        }
    }

    /// A trait method signature with `Self` read as the implementing type and its parameters in the internal modes (D3).
    /// `None` when a parameter does not convert (its error is reported by the trait, not here).
    fn normalised_decl(&mut self, decl: &FnDef, me: &str) -> Option<FnDef> {
        self.normalised_decl_as(decl, &crate::parser::Type { name: me.to_string(), args: Vec::new(), source: None, region: None }, &[])
    }

    /// `normalised_decl` with `Self` read as the type `me` and the type parameters `outer` in scope besides the method's own:
    /// the implementing type (R-TRT-8), the type parameter of a bound call (G3, `outer` holds the caller's parameters) or
    /// `dyn Trait` (G6).
    fn normalised_decl_as(&mut self, decl: &FnDef, me: &crate::parser::Type, outer: &[String]) -> Option<FnDef> {
        let n = self.errs.len();
        let mut tparams: Vec<String> = decl.tparams.iter().map(|t| t.name.clone()).collect();
        tparams.extend(outer.iter().cloned());
        let mut params = Vec::with_capacity(decl.params.len());
        for p in &decl.params {
            let surface = Param { name: p.name.clone(), ty: subst_self_with(&p.ty, me), read: false };
            match norm_param(self, &surface, decl.read_default, &tparams, &decl.name, decl.line, decl_ret_src(&decl.ret).as_deref()) {
                Ok(q) => params.push(q),
                Err(_) => {
                    self.errs.truncate(n);
                    return None;
                }
            }
        }
        self.errs.truncate(n);
        Some(FnDef { params, ..decl.clone() })
    }

    /// `o.items.get()` (R-REG-5): the value a `Cell` holds, of the cell's element type (in the holder's region when the field read put it there).
    fn get_method(&mut self, recv: &Expr, line: usize) -> V {
        let target = self.expr(recv, false);
        match self.resolve(&target.ty) {
            Ty::Cell(x) => {
                // An owned payload (unique, resource or holding one) is lent, never copied out: a second owner of
                // the buffer would free it twice (B-694). It is read as a unique field is (R-OWN-11, E0110).
                let owned = self.holds_unique(&x);
                let mut v = if owned && !matches!(self.resolve(&x), Ty::Borrow(_)) { self.mk(Ty::Borrow(x), BTreeSet::new()) } else { self.mk(*x, BTreeSet::new()) };
                if owned {
                    v.from_field = true;
                    v.from_cell = true;
                    v.roots = target.roots.clone();
                }
                v
            }
            other => {
                let shown = self.show(&other);
                self.err(line, Some("E1401"), format!("`get` needs a `Cell`, found `{}` (R-REG-5)", shown));
                self.fresh_v()
            }
        }
    }

    /// A name bound to `c.get()` of an owned payload would own the buffer the cell still owns (R-REG-5, B-694, E0110).
    fn cell_get_owner_check(&mut self, v: &V, line: usize) {
        if v.from_cell {
            self.err_help(
                line,
                "E0110",
                "`get` of a `Cell` that holds an owned value lends it; a name cannot keep it as an owner, it would free the buffer twice (R-REG-5)".to_string(),
                "use the call where a borrow is wanted, as `bytes_len(c.get())`, or `set` a new value instead",
            );
        }
    }

    /// `o.items.set(v)` (R-REG-5): stores into a `Cell`. The value has the cell's type and is in the
    /// cell's arena; a counted cell takes only counted values, and an arena value may not be stored in one (R-REG-2).
    fn set_method(&mut self, recv: &Expr, value: &Expr, line: usize) -> V {
        let target = self.expr(recv, false);
        let v = self.expr(value, true);
        let inner = match self.resolve(&target.ty) {
            Ty::Cell(x) => *x,
            other => {
                let shown = self.show(&other);
                self.err(line, Some("E1401"), format!("`set` needs a `Cell`, found `{}` (R-REG-5)", shown));
                return self.mk(Ty::Unit, BTreeSet::new());
            }
        };
        if !matches!(recv.kind, ExprKind::Field { .. }) {
            self.err(line, Some("E1401"), "`set` is written on a field of a value, as `o.items.set(v)` (R-REG-5)".to_string());
        } else if crate::parser::field_path(recv).is_none() {
            // Lane 515 (D3): a field of a call result, a block, an `if` or a cell's `get` is no place a `set` can store into: the
            // interpreter dropped the write and `--run-mir` and C refused the program.
            self.err(
                line,
                Some("E1401"),
                "`set` is written on a field path of a name (`s.c.set(v)`), not on a field of a call result, a block or a `get`; that write would be lost (R-REG-5)".to_string(),
            );
        }
        // Lane 912 (B-2044): a field path rooted at a `let` borrow of a holder (`let u = t;` of a `borrow` parameter, `let u = lend(s);`)
        // is a copy for the interpreter and `--run-mir` (the write is lost) and an alias for C (the write frees the buffer the
        // holder still names), so the `set` is refused, as lane 515 (D3) refuses a field of a call result.
        if let Some((n, _)) = crate::parser::field_path(recv) {
            let head = self.vars.iter().rev().find(|v| v.name == n).map(|x| (x.is_param, matches!(self.resolve(&x.ty), Ty::Borrow(_))));
            if head == Some((false, true)) {
                self.err_help(
                    line,
                    "E1401",
                    format!("`set` is written through `{}`, a `let` borrow of a holder, not through the holder's own name or a `borrow` parameter; that write would be lost (R-REG-5)", n),
                    "write the `set` through the holder's own name, or through the `borrow` parameter itself",
                );
            } else if head == Some((true, true)) && self.cur_is_method {
                self.err_help(
                    line,
                    "E1401",
                    format!("`set` is written through `{}`, a `borrow` parameter of a trait method; the engines do not pass it as an in/out holder, so that write would be lost (R-REG-5)", n),
                    "write the `set` in a plain function that takes the holder as a `borrow` parameter",
                );
            }
        }
        // lane 325 (B-807): `set` replaces what an earlier `get` lent, so a live borrow of a root of the receiver is E0118 (R-VAR-4).
        if let ExprKind::Field { name: cell, .. } = &recv.kind {
            let verb = format!("set through its cell `{}`", cell);
            // The name the `set` is written through (`i` in `i.c.set(v)`) is not a borrow that the `set` outlives.
            let head = crate::parser::field_path(recv).and_then(|(n, _)| self.vars.iter().rposition(|v| v.name == n)).map(|i| self.vars[i].id);
            for root in target.roots.clone() {
                let n_before = self.errs.len();
                self.root_check_but(root, &verb, line, head);
                let idx = self.changes.len();
                if self.errs.len() > n_before {
                    self.cell_set_reported.insert(idx);
                }
                self.changes.push((root, "set through its cell"));
            }
        }
        // A `Cell` is invariant in its element (R-REG-4): a cell of region `r` takes a value of `r` or of no region, never one of
        // another region, inner or outer, so no value of a shorter-lived region is written through it.
        let tr = self.arena_in(&inner);
        let vz = self.zonk(&v.ty);
        let vregs = self.regions_in(&vz);
        match (tr, vregs.iter().rev().find(|x| Some(**x) != tr)) {
            (Some(r), Some(sv)) => {
                let (rn, sn) = (self.arena_name(r), self.arena_name(*sv));
                self.err(line, Some("E0204"), format!("a cell of arena `{}` is set to a value of arena `{}` (R-REG-4)", rn, sn));
            }
            (None, Some(sv)) => {
                let sn = self.arena_name(*sv);
                self.err_help(line, "E0202", format!("a value of arena `{}` is stored in a counted cell (R-REG-2)", sn), ARENA_REWRITES);
            }
            _ => {}
        }
        let mut plain = v.clone();
        plain.ty = erase(&vz);
        let elem = erase(&self.zonk(&inner));
        self.coerce_v(&plain, &elem, line);
        self.mk(Ty::Unit, BTreeSet::new())
    }

    /// `e.close()`: consumes a unique resource and returns `Result[E, Unit]`, where `E` is the close
    /// error type the resource type names (R-OWN-7). A resource with resource fields closes them in
    /// its `on_unwind` (checked there, with the declared order), so `close` itself needs no check.
    /// The result falls under R-RES-4.
    fn close_method(&mut self, recv: &Expr, line: usize) -> V {
        let vid = self.var_id_of(recv);
        let r = self.expr(recv, true);
        if self.is_resource(&r.ty) {
            // R-OWN-7 with R-OWN-10: a field closed out of declared order is E0107.
            if let Some(id) = vid {
                self.check_close_order(id, line);
            }
            let owner = match self.resolve(&r.ty) {
                Ty::Unique(x) => self.struct_name(&x).unwrap_or_default(),
                _ => String::new(),
            };
            let closes = self.adts.get(&owner).and_then(|d| d.closes.clone()).unwrap_or(Ty::Unit);
            return self.mk(Ty::Result(Box::new(closes), Box::new(Ty::Unit)), BTreeSet::new());
        }
        if matches!(self.resolve(&r.ty), Ty::Borrow(_)) {
            self.err(line, Some("E0106"), "`close` needs the unique resource, but a borrow was given (R-OWN-7)".to_string());
        } else {
            let shown = self.show(&r.ty);
            self.err(line, Some("E1401"), format!("`close` needs a resource, found `{}` (R-TYP-1)", shown));
        }
        self.fresh_v()
    }

    /// The binding id of a plain variable receiver, before the receiver is consumed.
    fn var_id_of(&self, e: &Expr) -> Option<usize> {
        match &e.kind {
            ExprKind::Var(n) => self.vars.iter().rev().find(|v| v.name == *n).map(|v| v.id),
            _ => None,
        }
    }

    /// Closing binding `id` while an earlier-declared field of the same destructuring is still open is
    /// E0107 (R-OWN-7: resource fields close in declared order).
    fn check_close_order(&mut self, id: usize, line: usize) {
        let (group, idx) = match self.field_group.get(&id) {
            Some(g) => *g,
            None => return,
        };
        let mut earlier: Vec<(usize, String)> = Vec::new();
        for (other, (g2, i2)) in self.field_group.clone() {
            if g2 == group && i2 < idx && !self.moved.contains_key(&other) {
                if let Some(v) = self.vars.iter().find(|v| v.id == other) {
                    earlier.push((other, v.name.clone()));
                }
            }
        }
        if let Some((_, name)) = earlier.into_iter().min() {
            let me = self.vars.iter().find(|v| v.id == id).map(|v| v.name.clone()).unwrap_or_default();
            self.err(
                line,
                Some("E0107"),
                format!("resource field `{}` is closed before `{}`, which is declared earlier; close them in declared order (R-OWN-7)", me, name),
            );
        }
    }

    /// `e.clone()` on a channel end (R-CHN-3): a sender or a channel is cloneable, a receiver is not.
    fn clone_end(&mut self, recv: &Expr, line: usize) -> V {
        let r = self.expr(recv, false);
        match self.chan_kind(&r.ty) {
            Some((2, _)) => {
                self.err(line, Some("E1203"), "a receiver end is not cloneable (R-CHN-3)".to_string());
                self.fresh_v()
            }
            Some((0, el)) => self.mk(Ty::Channel(Box::new(el)), BTreeSet::new()),
            Some((_, el)) => self.mk(Ty::Sender(Box::new(el)), BTreeSet::new()),
            None => {
                let shown = self.show(&r.ty);
                self.err(line, Some("E1401"), format!("`clone` needs a channel end, found `{}` (R-TYP-1)", shown));
                self.fresh_v()
            }
        }
    }

    /// `h.join()`: consumes the handle and returns the riverflow's result (R-SCP-1).
    fn join_method(&mut self, recv: &Expr, line: usize) -> V {
        let h = self.expr(recv, true);
        match self.resolve(&h.ty) {
            Ty::Handle(x) => {
                // Lane 506 (B-1030, R-SND-3): the value comes back from another shard, so it is Send-checked where it is received.
                self.send_check(&x, line, "returned through join");
                self.mk(*x, BTreeSet::new())
            }
            Ty::Var(_) => {
                // Lane 550 (B-1853): the handle is still an open variable (a channel whose element a later `send` fixes, an inferred
                // return checked later): it is tied to `Handle[el]`, so a later unification fixes `el` and a non-handle is E1401.
                let el = self.fresh();
                self.unify_or_err(&h.ty, &Ty::Handle(Box::new(el.clone())), line);
                if self.ty_open(&el) {
                    self.join_sites.push((el.clone(), line));
                } else {
                    self.send_check(&el, line, "returned through join");
                }
                self.mk(el, BTreeSet::new())
            }
            other => {
                let shown = self.show(&other);
                self.err(line, Some("E1401"), format!("`join` needs a riverflow handle, found `{}` (R-TYP-1)", shown));
                self.fresh_v()
            }
        }
    }

    /// The element type of a channel end used for `send` (`send = true`) or `recv`. A channel value
    /// is both ends; a sender end only sends and a receiver end only receives (R-CHN-3).
    fn chan_elem(&mut self, t: &Ty, send: bool, line: usize) -> Option<Ty> {
        match self.chan_kind(t) {
            Some((k, el)) => {
                let ok = k == 0 || (send && k == 1) || (!send && k == 2);
                if ok {
                    Some(el)
                } else {
                    let shown = self.show(t);
                    let what = if send { "send" } else { "recv" };
                    self.err(line, Some("E1401"), format!("`{}` on `{}`, which is the wrong end of the channel (R-CHN-3)", what, shown));
                    None
                }
            }
            None => {
                if let Ty::Var(_) = self.resolve(t) {
                    let el = self.fresh();
                    self.unify_or_err(t, &Ty::Channel(Box::new(el.clone())), line);
                    Some(el)
                } else {
                    let shown = self.show(t);
                    self.err(line, Some("E1401"), format!("expected a channel, found `{}` (R-TYP-1)", shown));
                    None
                }
            }
        }
    }

    /// Kind and element type of a channel-like type: 0 channel, 1 sender end, 2 receiver end.
    fn chan_kind(&self, t: &Ty) -> Option<(u8, Ty)> {
        match self.resolve(t) {
            Ty::Channel(x) => Some((0, *x)),
            Ty::Sender(x) => Some((1, *x)),
            Ty::Receiver(x) => Some((2, *x)),
            Ty::Unique(x) | Ty::Borrow(x) | Ty::At(x, _) => self.chan_kind(&x),
            _ => None,
        }
    }

    /// Whether a type is a channel end that a channel value may be used as.
    fn is_end_type(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Sender(_) | Ty::Receiver(_) => true,
            Ty::Unique(x) => matches!(self.base(&x), Ty::Receiver(_)),
            _ => false,
        }
    }

    /// The names of a `let T { .. } = x;` pattern with each repeated name reported once (E1403, R-TYP-4) and kept once.
    fn distinct_destructured_fields(&mut self, tname: &str, fields: &[String], line: usize) -> Vec<String> {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut reported: BTreeSet<&str> = BTreeSet::new();
        let mut kept = Vec::with_capacity(fields.len());
        for f in fields {
            if seen.insert(f.as_str()) {
                kept.push(f.clone());
            } else if reported.insert(f.as_str()) {
                self.err_help(
                    line,
                    "E1403",
                    format!("field `{}` is named twice in the destructuring of `{}` (R-TYP-4)", f, tname),
                    "name each field once, or write `..` for the rest",
                );
            }
        }
        kept
    }

    /// `let T { a, b, .. } = x;` (R-OWN-11): destructuring consumes the owner `x`. Each listed field
    /// is bound with its type. Without `..` every field is listed; with `..` a resource field left
    /// out is open and is E0107 (R-OWN-7). Resource fields are tracked for the close order.
    fn let_fields(&mut self, tname: &str, fields: &[String], rest: bool, value: &Expr, line: usize) {
        let v = self.expr(value, true);
        // Lane 513 (finding 497v-1, R-TYP-4) + B-1841: check repeated fields before the borrow/handle refusal
        // so `let R { buf, buf, k } = borrow_r` and `let H { a, a } = handle` report E1403 alongside E0106/E1505.
        let fields = self.distinct_destructured_fields(tname, fields, line);
        let fields = &fields[..];
        if self.foreign_types.is_handle(tname) {
            // Lane 315 D1: destructuring consumes the owner without closing it; a handle is consumed only by its closer.
            self.err(
                line,
                Some("E1505"),
                format!("destructuring of the handle `{}` would consume it without closing it; a handle is consumed only by its closer (R-CTX-5)", tname),
            );
            return;
        }
        if self.is_syncx_builtin(tname) {
            self.pkg_facts.type_uses.push((line, format!("syncx::{}", tname), "a destructuring", String::new()));
            return;
        }
        let base = match self.resolve(&v.ty) {
            Ty::Borrow(_) => {
                self.err(line, Some("E0106"), format!("a borrow of `{}` cannot be destructured; destructuring consumes its owner (R-OWN-11)", tname));
                return;
            }
            Ty::Unique(x) => self.resolve(&x),
            other => other,
        };
        // The fields of a value of region `r` are in `r` (R-REG-5).
        let (base, breg) = match base {
            Ty::At(x, r) => (self.resolve(&x), Some(r)),
            other => (other, None),
        };
        let def = match &base {
            Ty::Named(n, args) if n == "Pair" && tname == "Pair" && args.len() == 2 => {
                Some(vec![("first".to_string(), args[0].clone()), ("second".to_string(), args[1].clone())])
            }
            Ty::Named(n, _) if n == tname => self.adts.get(n).filter(|d| !d.is_enum).map(|d| d.fields.clone()),
            _ => None,
        };
        let def = match def {
            Some(d) => d,
            None => {
                let shown = self.show(&base);
                self.err(line, Some("E1401"), format!("`let {} {{ .. }}` destructures a `{}` (R-TYP-1)", tname, shown));
                return;
            }
        };
        self.type_use(line, tname, "a destructuring", "");
        let gid = self.next_group;
        self.next_group += 1;
        for (fname, fty) in &def {
            if fields.contains(fname) {
                continue;
            }
            if !rest {
                self.err(line, Some("E1403"), format!("missing field `{}` in the destructuring of `{}`", fname, tname));
            } else if self.is_resource(fty) {
                self.err(
                    line,
                    Some("E0107"),
                    format!("resource field `{}` of `{}` is left open by `..` (R-OWN-7)", fname, tname),
                );
            }
        }
        let rhs_e0109 = self.mentions_e0109(&v.ty);
        for f in fields {
            match def.iter().enumerate().find(|(_, (n, _))| n == f) {
                Some((i, (_, fty))) => {
                    let res = self.is_resource(fty);
                    let ft = self.lift(fty, breg);
                    self.push_var(f, ft, BTreeSet::new(), true, line);
                    let id = self.vars.last().expect("just pushed").id;
                    if rhs_e0109 {
                        self.poisoned_e0118_vars.insert(id);
                    }
                    if res {
                        self.field_group.insert(id, (gid, i));
                    }
                }
                None => self.err(line, Some("E1402"), format!("struct `{}` has no field `{}`", tname, f)),
            }
        }
    }

    /// `try { ... }`: a Result expression. `?` inside it exits the block (R-RES-2).
    fn try_block(&mut self, b: &Block, line: usize) -> V {
        let e = self.fresh();
        let x = self.fresh();
        let rt = Ty::Result(Box::new(e), Box::new(x));
        let base = self.vars.len();
        self.try_stack.push((rt.clone(), base));
        self.try_scope.push(self.regions.last().copied());
        self.try_moves.push(Vec::new());
        self.try_open_moves.push(Vec::new());
        let log_mark = self.move_log.len();
        let v = self.block(b, true);
        self.try_stack.pop();
        self.try_scope.pop();
        self.promote_open_moves();
        // The block is left by its normal end and by each `?`: its move state is the union of those (R-LOP-3).
        let exits = self.try_moves.pop().unwrap_or_default();
        let open_exits = self.try_open_moves.pop().unwrap_or_default();
        let mut joined: Option<HashMap<usize, usize>> = (self.resolve(&v.ty) != Ty::Never).then(|| self.moved.clone());
        let mut open_joined: Option<HashMap<usize, usize>> = (self.resolve(&v.ty) != Ty::Never).then(|| self.open_moved.clone());
        // A resource declared before the block that some exits close or move and others leave open is E0107 (D1 of lane 319,
        // B-847): the union below would count it as closed. The block's own variables are gone, so only outer ones are found.
        if let Some(first) = joined.clone().or_else(|| exits.first().cloned()) {
            for m in &exits {
                self.one_path_closes(&first, m, line, "path of this `try`");
            }
        }
        for m in exits {
            let acc = joined.get_or_insert_with(HashMap::new);
            for (k, val) in m {
                acc.entry(k).or_insert(val);
            }
        }
        for m in open_exits {
            let acc = open_joined.get_or_insert_with(HashMap::new);
            for (k, val) in m {
                acc.entry(k).or_insert(val);
            }
        }
        if let Some(j) = joined {
            let prev = std::mem::replace(&mut self.moved, j);
            self.sync_moved_from(log_mark, &prev);
        }
        if let Some(j) = open_joined {
            self.open_moved = j;
        }
        self.coerce_v(&v, &rt, line);
        // The value of a `try` block has the type its tail and every `?` that exits into it unify to: their regions are in it.
        self.mk(rt, BTreeSet::new())
    }

    /// `with x = e { b }` (R-OWN-12). `e` yields a resource (else E1401), bound to `x` inside `b` only (a use after the
    /// block is an unknown name, E1402, in checker.rs). Each exit of `b` where `x` is still open closes it, as if `x.close()`
    /// were written there: an exit that carries an `Err` (`?`) drops the close result; at the others a close error leaves as
    /// a `?` written at the `with` does. So the `with` stands only where `?` may (E0502), the close error type converts to
    /// that `?`'s error type (E0503, the `convert` recorded in `conv`), and the resources that `?` would drop must be closed
    /// at those exits (E0107). Other resources in `b` keep their own exit checks (R-OWN-7).
    fn with_block(&mut self, name: &str, value: &Expr, body: &Block, conv: &ConvSite, mv: bool, line: usize) -> V {
        let v = self.expr(value, true);
        let closes = if self.is_resource(&v.ty) {
            let owner = match self.resolve(&v.ty) {
                Ty::Unique(x) => match self.base(&x) {
                    Ty::Named(n, _) => n,
                    _ => String::new(),
                },
                _ => String::new(),
            };
            if self.is_syncx_builtin(&owner) && syncx_builtin_spec(&owner).is_some_and(|s| s.closes_syncx) {
                Some(Ty::Named("SyncxErr".to_string(), Vec::new()))
            } else {
                Some(self.adts.get(&owner).and_then(|d| d.closes.clone()).unwrap_or(Ty::Unit))
            }
        } else {
            let shown = self.show(&v.ty);
            self.err(line, Some("E1401"), format!("`with` needs a resource to close, found `{}` (R-OWN-12)", shown));
            None
        };
        // Where a close error goes: the target of a `?` written at the `with`.
        let (in_result, target, base) = match self.try_stack.last().cloned() {
            Some((rt, base)) => (true, rt, base),
            None => (self.cur_is_result, self.cur_ret.clone(), 0),
        };
        if !in_result {
            self.err_help(
                line,
                "E0502",
                format!("`with` closes `{}` when the block ends, and a close error leaves as `?` does: it needs a function that returns Result or a `try` block (R-OWN-12)", name),
                "return a Result from this function, or put the `with` inside `try { }`",
            );
        } else if let (Some(ce), Ty::Result(te, _)) = (&closes, self.resolve(&target)) {
            let key = match (conv_key(&erase(&self.zonk(ce))), conv_key(&self.resolve(&te))) {
                (Some(a), Some(b)) => self.converts.get(&(a, b)).cloned(),
                _ => None,
            };
            if let Some(c) = key {
                // A close error goes through the `convert` method at run time, as for `?` (R-RES-3).
                *conv.borrow_mut() = Some(c);
            } else if !self.unify(ce, &te) {
                let msg = format!("no Convert[{}, {}] for the close error of `with` (R-OWN-12, R-RES-3)", self.show(ce), self.show(&te));
                self.err(line, Some("E0503"), msg);
            }
        }
        let mark = self.vars.len();
        self.push_var(name, v.ty.clone(), BTreeSet::new(), true, line);
        let id = self.vars[mark].id;
        self.vars[mark].used = true;
        self.withs.push((id, mark, base, self.try_stack.len()));
        let bv = self.block(body, mv);
        self.withs.pop();
        let end = body.tail.as_ref().map_or(line, |t| t.line);
        if matches!(self.resolve(&bv.ty), Ty::Borrow(_)) && bv.roots.contains(&id) {
            self.err_help(end, "E0104", format!("a borrow of `{}`, which the `with` closes, is the block's value (R-OWN-3)", name), "return an owned value");
        }
        if !self.moved.contains_key(&id) {
            // The close at the end of `b`: `x` is consumed, and a close error leaves as a `?` here would, dropping the
            // block's value and the resources in scope.
            self.mark_moved(id, end);
            if self.resolve(&bv.ty) != Ty::Never {
                self.check_leaks(end, base);
                // B-1356 (319 FINDING 3): when `with` is inside a `try` block and closes its resource at normal end,
                // a close error exits `try` as a `?` at `end` would, so record the move state for `try_block`.
                if !self.try_stack.is_empty() {
                    self.promote_open_moves();
                    if let Some(exits) = self.try_moves.last_mut() {
                        exits.push(self.moved.clone());
                    }
                    if let Some(exits) = self.try_open_moves.last_mut() {
                        exits.push(self.open_moved.clone());
                    }
                }
                if self.linear(&bv.ty) {
                    self.err_help(
                        end,
                        "E0107",
                        format!("the value of this `with` block holds a resource, which a close error of `{}` would drop (R-OWN-12, R-OWN-7)", name),
                        &format!("close `{}` by hand before the block ends (`discard {}.close();`), or move the resource out after the block", name, name),
                    );
                }
            }
        }
        self.pop_to(mark);
        bv
    }

    /// A `break` or `continue` that leaves `with` blocks inside its loop closes their open resources there, and a close error
    /// leaves as a `?` written at that `with` does, so the resources such a `?` would drop must be closed too (R-OWN-12).
    fn with_exits(&mut self, line: usize, from: usize) {
        let base = self.withs.iter().filter(|w| w.1 >= from && !self.moved.contains_key(&w.0)).map(|w| w.2).min();
        if let Some(b) = base {
            self.check_leaks(line, b);
        }
        self.with_try_exits(from);
    }

    /// A close error of an open `with` (its binding at `vars` index `from` or above) that a `return`, `break` or `continue`
    /// leaves ends the `try` block around that `with`, if there is one, as a `?` written at the `with` would: that block is
    /// then left with the move state of this exit (R-OWN-12, R-LOP-3).
    fn with_try_exits(&mut self, from: usize) {
        let ends: Vec<usize> = self.withs.iter().filter(|w| w.1 >= from && w.3 > 0 && !self.moved.contains_key(&w.0)).map(|w| w.3).collect();
        if ends.is_empty() {
            return;
        }
        let mut state = self.moved.clone();
        for w in self.withs.iter().filter(|w| w.1 >= from) {
            state.entry(w.0).or_insert(0);
        }
        for d in ends {
            if let Some(exits) = self.try_moves.get_mut(d - 1) {
                exits.push(state.clone());
            }
        }
    }

    /// `x.a.b = v;` (R-OWN-1). The variable must be `unique`, and every field before the last must
    /// be `unique` too; otherwise the write goes through a shared (counted) value.
    fn assign(&mut self, base: &str, path: &[String], value: &Expr, line: usize) {
        let target = self.var_use(base, false, line);
        let mut v = self.expr(value, true);
        // R-REG-2, R-REG-4: a value of region `r` is stored only into a value of `r` or of a region opened inside it.
        let holder = match self.resolve(&target.ty) {
            Ty::Unique(x) | Ty::Borrow(x) => self.leaf(&x).1,
            other => self.leaf(&other).1,
        };
        let vz = self.zonk(&v.ty);
        if let Some(r) = self.regions_in(&vz).into_iter().rev().find(|r| !self.sees(holder, *r)) {
            let name = self.arena_name(r);
            self.err_help(line, "E0202", format!("a value of arena `{}` is stored in `{}`, which outlives the arena (R-REG-2)", name, base), ARENA_REWRITES);
        }
        v.ty = erase(&vz);
        // A field assignment replaces part of the base: the root of `r.buf` is `r`.
        if let Some(id) = self.vars.iter().rposition(|b| b.name == base).map(|i| self.vars[i].id) {
            self.root_check(id, "assigned", line);
            self.changes.push((id, "assigned"));
            self.note_outer_mutation(id, line);
        }
        let shown = format!("{}.{}", base, path.join("."));
        let mut why = if matches!(self.resolve(&target.ty), Ty::Borrow(_)) {
            "a borrow is read-only".to_string()
        } else {
            "the value is counted (shared) or not a struct".to_string()
        };
        let mut dest: Option<Ty> = None;
        // R-OWN-1: a `var` root owns its whole value, so a write replaces part of that value and nothing shared (CD2).
        let var_root = self.vars.iter().rev().find(|b| b.name == base).map_or(false, |b| b.is_var || b.is_varparam);
        // R-REG-5: a plain field write of an arena value is E0101; only a `var` root is written (CD2). A unique `new_in` value is
        // `unique T@a` (lane 187), so its region is read under the mode, as `holder` is.
        let arena_root = match self.resolve(&target.ty) {
            Ty::Unique(x) if !var_root && self.struct_name(&x).is_some() => holder,
            _ => None,
        };
        if let Some(r) = arena_root {
            why = format!("`{}` is a value of arena `{}`; a field of an arena value changes only through a `Cell` (R-REG-5)", base, self.arena_name(r));
        }
        let start = match self.resolve(&target.ty) {
            _ if arena_root.is_some() => None,
            Ty::Unique(x) => self.struct_name(&x),
            t if var_root => self.struct_name(&t),
            _ => None,
        };
        if let Some(mut owner) = start {
            for (i, f) in path.iter().enumerate() {
                let found = self.adts[&owner].fields.iter().find(|(k, _)| k == f).map(|(_, t)| t.clone());
                let ft = match found {
                    Some(t) => {
                        self.type_use(line, &owner, "a write of field", &format!("`{}`", f));
                        t
                    }
                    None => {
                        self.err(line, Some("E1402"), format!("struct `{}` has no field `{}`", owner, f));
                        return;
                    }
                };
                if i + 1 == path.len() {
                    dest = Some(ft);
                    break;
                }
                // An intermediate field on the path must be unique (R-OWN-1).
                let next = match self.resolve(&ft) {
                    Ty::Unique(x) => self.struct_name(&x),
                    t if var_root => self.struct_name(&t).filter(|m| !self.struct_reaches(m, m)),
                    _ => None,
                };
                match next {
                    Some(m) => owner = m,
                    None => {
                        why = format!("field `{}` is counted (shared) or not a struct, so a write through it changes every sharer", f);
                        break;
                    }
                }
            }
        }
        match dest {
            Some(t) => self.coerce_v(&v, &t, line),
            None => self.err(
                line,
                Some("E0101"),
                format!("assignment to `{}` through an immutable value: {} (R-OWN-1)", shown, why),
            ),
        }
    }

    /// Whether a field of struct `from` reaches struct `to` through struct, enum or `unique` fields: a recursive heap node.
    fn struct_reaches(&self, from: &str, to: &str) -> bool {
        let mut seen: HashSet<String> = HashSet::new();
        let mut todo = vec![from.to_string()];
        while let Some(n) = todo.pop() {
            let Some(d) = self.adts.get(&n) else { continue };
            for t in d.fields.iter().map(|(_, t)| t.clone()) {
                let mut t = self.resolve(&t);
                if let Ty::Unique(x) = t {
                    t = self.resolve(&x);
                }
                if let Ty::Named(m, _) = t {
                    if m == to {
                        return true;
                    }
                    if seen.insert(m.clone()) {
                        todo.push(m);
                    }
                }
            }
        }
        false
    }

    /// `plain`: a value that a `var` may hold and a `match` may take apart (R-VAR-1, R-MAT-3). Resources,
    /// unique and borrowed values, channel ends and join handles are not plain; a `Result` is plain when both
    /// of its types are.
    fn plain(&self, t: &Ty) -> bool {
        let t = self.base(t);
        if self.is_resource(&t) {
            return false;
        }
        match &t {
            Ty::Unique(_) | Ty::Borrow(_) | Ty::Handle(_) | Ty::Channel(_) | Ty::Cell(_) | Ty::Sender(_) | Ty::Receiver(_) | Ty::Fn { .. } => false,
            Ty::Named(n, _) if n == "Iter" || n == "Iter2" => false,
            Ty::Named(n, args) if n == "Pair" && args.len() == 2 && !self.adts.contains_key("Pair") => args.iter().all(|a| self.plain(a)),
            Ty::Named(n, _) if self.is_syncx_builtin(n) && syncx_builtin_spec(n).is_some_and(|s| s.is_enum) => false,
            Ty::Result(e, x) => self.plain(e) && self.plain(x),
            Ty::Option(x) => self.plain(x),
            _ => true,
        }
    }

    /// E0120 on an inferred nested holder (B-1982, B-1610, B-2190): the value `ty` is about to become the payload of a
    /// `Result` or `Option` (`Some`, `Ok`, `Err`, `try_recv`). The written type gets the same refusal in `conv`. While
    /// `ty` still has an open type variable the test waits for the end of the function (`recheck_nested_sites`).
    fn nested_holder_error(&mut self, line: usize, ty: &Ty) {
        if self.ty_open(ty) {
            self.nested_sites.push((ty.clone(), line));
        } else if self.nested_holder_refused(ty) {
            self.nested_holder_report(line);
        }
    }

    /// The inferred nested holders that E0120 refuses: an owning `Result` or `Option` that holds a resource (R-OWN-9: the C
    /// unwind registers one level only, DECISIONS 117.533 D3) or a channel end (DECISIONS 117.442 D4), at any depth.
    fn nested_holder_refused(&self, ty: &Ty) -> bool {
        self.owning_result(ty) && (self.holds_resource(ty) || self.holds_chan_end(ty))
    }

    /// Whether a `Result` or `Option` holds a channel end in a payload, at any depth through them.
    fn holds_chan_end(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Result(e, x) => self.chan_end(&e) || self.chan_end(&x) || self.holds_chan_end(&e) || self.holds_chan_end(&x),
            Ty::Option(x) => self.chan_end(&x) || self.holds_chan_end(&x),
            _ => false,
        }
    }

    fn nested_holder_report(&mut self, line: usize) {
        self.err(
            line,
            Some("E0120"),
            "a `Result` or `Option` that holds a unique payload is the type argument of another `Result` or `Option`; a match could not move the inner payload out (R-MAT-3)".to_string(),
        );
    }

    fn recheck_nested_sites(&mut self) {
        for (t, line) in std::mem::take(&mut self.nested_sites) {
            if self.ty_open(&t) {
                self.late_nested_sites.push((t, line));
            } else if self.nested_holder_refused(&t) {
                self.nested_holder_report(line);
            }
        }
    }

    fn recheck_late_nested_sites(&mut self) {
        for (t, line) in std::mem::take(&mut self.late_nested_sites) {
            if self.nested_holder_refused(&t) {
                self.nested_holder_report(line);
            }
        }
    }

    /// Whether a value of this type owns a unique payload and can be matched by moving it (R-MAT-3, DECISIONS 26.2): a
    /// `Result` whose error or success type is `unique` (a `Bytes`, a unique record, a resource such as `File`), at any
    /// depth. Every payload of such a value is plain or movable; a handle, channel end, `Cell` or borrow inside it
    /// keeps the value unmatched (E0115).
    fn owning_result(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Result(e, x) => {
                let part = |p: &Ty| matches!(self.resolve(p), Ty::Unique(_)) || self.owning_result(p) || self.owning_enum(p) || self.chan_end(p);
                (part(&e) || part(&x)) && self.result_payload(&e) && self.result_payload(&x)
            }
            Ty::Option(x) => {
                let part = matches!(self.resolve(&x), Ty::Unique(_)) || self.owning_result(&x) || self.owning_enum(&x) || self.chan_end(&x);
                part && self.result_payload(&x)
            }
            _ => false,
        }
    }

    /// Whether the tail of a block, an `if` branch or a `match` arm moves the owned name it yields (D3 of lane 319, B-925): a
    /// name declared before the block (`vars` index below `mark`) is moved by the yield even when the block value goes to a
    /// `borrow` parameter, because the interpreter, the MIR executor and C all move it there. A `var` parameter is a borrow
    /// of the caller's buffer and is left as it was.
    fn yield_moves(&self, tail: &Expr, mv: bool, mark: usize) -> bool {
        if mv {
            return true;
        }
        let ExprKind::Var(n) = &tail.kind else { return false };
        let Some(i) = self.vars.iter().rposition(|v| &v.name == n).filter(|i| *i < mark) else { return false };
        let ty = self.resolve(&self.vars[i].ty);
        !self.vars[i].is_varparam && (matches!(ty, Ty::Unique(_) | Ty::Handle(_)) || self.owning_result(&ty) || self.handle_result(&ty))
    }

    /// A `Result` whose error or success type is a join handle (`Ty::Handle`): the one way to copy a handle is to copy the
    /// `Result` that holds it, so a by-value use moves the name and a join happens once (D2 of lane 319, B-818, R-SCP-1).
    fn handle_result(&self, t: &Ty) -> bool {
        matches!(self.resolve(t), Ty::Result(e, x) if self.holds_join_handle(&e) || self.holds_join_handle(&x))
    }

    /// Whether a join handle (`Ty::Handle`) is named anywhere inside a type.
    fn names_join_handle(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Handle(_) => true,
            Ty::Result(e, x) => self.names_join_handle(&e) || self.names_join_handle(&x),
            Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Cell(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::At(x, _) => self.names_join_handle(&x),
            Ty::Named(_, args) => args.iter().any(|a| self.names_join_handle(a)),
            _ => false,
        }
    }

    /// B-859 (lane 460 D4, reversal trigger): a struct or an enum is copied as a whole, so a join handle in a field or a payload
    /// could be joined once through each copy (R-SCP-1). The handle `spawn` gives cannot be stored there, so a written one is
    /// refused at the declaration, as the type was before the form existed.
    fn check_handle_field(&mut self, place: &str, t: &Ty, line: usize) {
        if self.names_join_handle(t) {
            self.err_help(
                line,
                "E1401",
                format!("{} holds a join handle, `{}`; a struct or an enum is copied as a whole, and a handle is joined once (R-SCP-1)", place, self.show(t)),
                "keep the handle in a local and join it there, then store the result",
            );
        }
    }

    /// Whether untyped input (`Raw`, R-DER-7) is named anywhere inside a type. A field whose type is another record is not walked:
    /// that record is checked at its own declaration.
    fn names_raw(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Named(n, _) if n == "Raw" => true,
            Ty::Result(e, x) => self.names_raw(&e) || self.names_raw(&x),
            Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Cell(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::At(x, _) => self.names_raw(&x),
            Ty::Named(_, args) => args.iter().any(|a| self.names_raw(a)),
            _ => false,
        }
    }

    /// Lane 520 (B-1844, R-DER-7): untyped input may be passed only to `decode`, so a struct field or an enum payload that holds
    /// `Raw` is refused at the declaration, as a join handle is (`check_handle_field`). No value can then carry it past `decode`
    /// into a log, a print, the disk, a channel or another shard, and no store (a literal, `new_in`, a Cell `set`, a field assignment,
    /// a variant, `decode` into the record) is left to report.
    fn check_raw_field(&mut self, place: &str, t: &Ty, line: usize) {
        if self.names_raw(t) {
            self.err_help(
                line,
                "E1007",
                format!("untyped `Raw` input is held by {} (`{}`); it may only be passed to `decode` (R-DER-7)", place, self.show(t)),
                "keep the Raw input in a local, decode it there and store the typed value",
            );
        }
    }

    /// A join handle, or a `Result` or `Option` that holds one at any depth (`Ok(Ok(spawn ..))`, copied by `r??`).
    fn holds_join_handle(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Handle(_) => true,
            Ty::Result(e, x) => self.holds_join_handle(&e) || self.holds_join_handle(&x),
            Ty::Option(x) => self.holds_join_handle(&x),
            _ => false,
        }
    }

    /// A channel end (`Sender`, `Receiver` or `Channel`, bare or under `unique`): the one kind of payload a `Result` or
    /// `Option` match moves that a `unique enum` match does not (lane 248, L2, DECISIONS 26.2). A handle, `Cell` or borrow
    /// is not one: it keeps the value unmatched (E0115).
    fn chan_end(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(x) => matches!(self.base(&x), Ty::Sender(_) | Ty::Receiver(_) | Ty::Channel(_)),
            other => matches!(other, Ty::Sender(_) | Ty::Receiver(_) | Ty::Channel(_)),
        }
    }

    /// A payload type that a `Result` or `Option` match can move: what `movable_payload` takes, or a channel end.
    fn result_payload(&self, t: &Ty) -> bool {
        self.movable_payload(t) || self.chan_end(t)
    }

    /// Lane 299 (A3): a `unique enum` value, matched by moving its payload as an owning `Result` is. A payload that no match
    /// can move (a channel end, a handle, a `Cell`) keeps the value unmatched (E0115).
    fn owning_enum(&self, t: &Ty) -> bool {
        let r = self.resolve(t);
        if let Ty::Named(n, _) = &r {
            if self.is_syncx_builtin(n) && syncx_builtin_spec(n).is_some_and(|s| s.is_enum) {
                return true;
            }
        }
        let Ty::Unique(x) = r else { return false };
        let Ty::Named(n, _) = self.resolve(&x) else { return false };
        self.adts.get(&n).is_some_and(|d| d.unique && d.is_enum)
            && (n.starts_with("Fn$")
                || self.variants.get(&n).is_some_and(|vs| vs.iter().all(|(_, ps)| ps.iter().all(|p| self.movable_payload(p)))))
    }

    /// The name of a read parameter (D3) that is matched, when its type is a borrowed `Result` or `Option` that `own` would
    /// make matchable (lane 300, A3, B-779): the E0115 text then names `own` instead of the internal `borrow` spelling.
    fn read_holder(&self, scrut: &Expr, ty: &Ty) -> Option<String> {
        let ExprKind::Var(n) = &scrut.kind else { return None };
        if !self.vars.iter().rev().find(|v| &v.name == n).is_some_and(|v| v.read) {
            return None;
        }
        match self.resolve(ty) {
            Ty::Borrow(x) if self.owning_result(&x) => Some(n.clone()),
            _ => None,
        }
    }

    /// Lane 507 (B-1474, DECISIONS 117.507 D1): the type under a `borrow` when a read of it is a copy, so that a `match`, an
    /// `is` binder or an operator takes it as the value. That is a plain type that holds no unique data and no arena value
    /// and cannot hold one (`holds_arena_memory`: a `Bytes`, a `Vec`, a `unique` part, an `arena`, a `dyn`, a type parameter
    /// or an open type anywhere inside make it `None`). A `unique` value, a resource, a handle, a channel end, a `Cell` and
    /// a `Result` or `Option` (matched in place only by its owner, lane 457 g2) are not taken, so a borrow of one keeps its old rules.
    fn borrow_copy(&self, t: &Ty) -> Option<Ty> {
        let Ty::Borrow(x) = self.resolve(t) else { return None };
        let inner = self.resolve(&x);
        if matches!(inner, Ty::Unique(_) | Ty::Borrow(_) | Ty::Dyn(_) | Ty::Var(_) | Ty::Param(_)) || matches!(self.base(&inner), Ty::Result(..) | Ty::Option(_)) {
            return None;
        }
        (self.plain(&inner) && !self.holds_arena_memory(&inner) && !self.holds_shared_cell(&inner, &mut HashSet::new())).then_some(inner)
    }

    /// Whether a value of this type holds a `Cell`, a join handle or a channel end anywhere inside (lane 507, D1: what can hold
    /// one keeps its borrow unread; `holds_unique` does not see a `Cell[Int]`).
    fn holds_shared_cell(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Cell(_) | Ty::Handle(_) | Ty::Channel(_) | Ty::Sender(_) | Ty::Receiver(_) => true,
            Ty::At(x, _) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) => self.holds_shared_cell(&x, seen),
            Ty::Result(e, x) => self.holds_shared_cell(&e, seen) || self.holds_shared_cell(&x, seen),
            Ty::Named(n, args) => {
                if args.iter().any(|a| self.holds_shared_cell(a, seen)) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                self.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| self.holds_shared_cell(ft, seen)))
                    || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_shared_cell(p, seen))))
            }
            _ => false,
        }
    }

    /// Lane 507 (D2): the trait of a read `dyn` (`borrow dyn T`) whose patterns take only plain implementors: a type arm for an
    /// implementor that holds unique or arena data, or a binder arm (`other => ..`, which would copy a lent `unique dyn` into
    /// a counted one), keeps the value unmatched (E0115). A `_` arm binds nothing, so it is always accepted.
    fn read_dyn_copy(&self, t: &Ty, pats: &[&Pat]) -> Option<Ty> {
        let Ty::Borrow(x) = self.resolve(t) else { return None };
        let Ty::Dyn(tr) = self.resolve(&x) else { return None };
        let variants = self.dyn_variants(&tr, false);
        let ok = pats.iter().all(|p| match p {
            Pat::Wild => true,
            Pat::Variant { name, .. } => variants.iter().find(|(v, _)| v == name).map_or(true, |(_, ps)| ps.iter().all(|t| !self.is_unique_ty(t) && !self.holds_arena_memory(t) && !self.holds_shared_cell(t, &mut HashSet::new()))),
            _ => false,
        });
        ok.then_some(Ty::Dyn(tr))
    }

    /// Whether a type is a `unique` value or a named unique type (`unique type`, `unique enum`, a resource).
    fn is_unique_ty(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(_) => true,
            Ty::Named(n, _) => self.is_unique_name(&n),
            _ => false,
        }
    }

    /// Lane 507 (D3): a scalar read as itself under an operator (`+ - * / %`, the bit operators, the shifts and the
    /// comparisons): `borrow Int`, `borrow Float`, a fixed-width integer or `Bool` is the value. Every other type is as it was.
    fn read_scalar(&mut self, ty: &Ty) -> Ty {
        if let Ty::Borrow(x) = self.resolve(ty) {
            let inner = self.resolve(&x);
            if matches!(inner, Ty::Int | Ty::Float | Ty::Width(_) | Ty::Bool) {
                return inner;
            }
        }
        ty.clone()
    }

    /// Whether a `Result` type holds a resource (R-OWN-7) in its error or success part, at any depth. Such a value is
    /// linear like the resource: it is consumed by a `match`, an `is` binder, `?` or a move, and it is unwound with its
    /// owner when the riverflow is cancelled.
    fn holds_resource(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Result(e, x) => self.is_resource(&e) || self.is_resource(&x) || self.holds_resource(&e) || self.holds_resource(&x),
            Ty::Option(x) => self.is_resource(&x) || self.holds_resource(&x),
            Ty::Named(n, _) if self.is_syncx_builtin(&n) && syncx_builtin_spec(&n).is_some_and(|s| s.is_enum) => true,
            _ => false,
        }
    }

    /// A value that must be consumed exactly once: a resource, or a `Result` that holds one (lane 038).
    fn linear(&self, t: &Ty) -> bool {
        self.is_resource(t) || self.holds_resource(t)
    }

    /// A payload type that a match can move into a binding: plain, `unique`, or an owning `Result`.
    fn movable_payload(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(x) => self.movable_unique(&x),
            other => self.plain(&other) || self.owning_result(&other) || self.owning_enum(&other),
        }
    }

    /// The type under a `unique` that a match can move: data and resources. A unique channel end, handle or cell stays
    /// unmatched (E0115).
    fn movable_unique(&self, x: &Ty) -> bool {
        !matches!(self.base(x), Ty::Receiver(_) | Ty::Sender(_) | Ty::Channel(_) | Ty::Handle(_) | Ty::Cell(_) | Ty::Borrow(_))
    }

    /// E0119's set (DECISIONS 117.292 A1): every owned value that a match can move. A `unique` value that is not a channel
    /// end, handle, cell or borrow (a Bytes, a Vec, a unique record, a resource, an arena value of a unique type), or a
    /// `Result` or `Option` with such a part. A channel end is no owned part (`owned_part`), so a `Result` or `Option` whose
    /// only owned parts are channel ends is outside the set, as a bare end is, while one with an owned buffer next to an end
    /// is inside it (DECISIONS 117.442 D3, B-954); the unwind handles the ends by counts (116.214). Both E0119 sites
    /// (`var_use`, `note_temp`) test it, and the MIR verifier's suspend backstop tests the same set (`mir_verify::held_owned`).
    fn held_owned(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(x) => self.movable_unique(&x),
            other => self.owned_part(&other),
        }
    }

    /// Whether some part of a `Result` or `Option`, at any depth through them, is `unique` and movable (lane 441, D3). A part
    /// no match can move (a `Cell`, a handle) next to such a part does not take the value out of E0119's set: the owned part
    /// still needs the cancel unwind, whether or not the whole value can be matched (`owning_result`).
    fn owned_part(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(x) => self.movable_unique(&x),
            Ty::Named(n, _) if self.is_syncx_builtin(&n) && syncx_builtin_spec(&n).is_some_and(|s| s.is_enum) => true,
            Ty::Result(e, x) => self.owned_part(&e) || self.owned_part(&x),
            Ty::Option(x) => self.owned_part(&x),
            _ => false,
        }
    }

    /// `var x = e;` or `var x: T = e;` (R-VAR-1). A var is never a constant.
    fn var_decl(&mut self, name: &str, ty: Option<&Type>, value: &Expr, line: usize) {
        let v = self.expr(value, true);
        let bind = match ty {
            Some(t) => {
                self.check_written_regions(t, line);
                if t.name == "borrow" && t.args.len() == 1 && t.args[0].name == "Slice" && !t.args[0].args.is_empty() {
                    self.err_help(
                        line,
                        "E0105",
                        format!("`var {}` cannot have type `{}`: a `var` binding cannot hold a borrowed `Slice` view", name, written(t)),
                        "use `var Vec[Float|Int]` for a mutable local buffer, or `let` for a borrow view",
                    );
                    self.fresh()
                } else {
                    let at = self.conv(t, true, line);
                    let at = self.apply_written_regions(t, &at);
                    self.coerce_written(&v, &at, line)
                }
            }
            None => {
                self.cell_get_owner_check(&v, line);
                self.commit_whole(&v.ty);
                self.open_vec_check(&v.ty, line);
                v.ty.clone()
            }
        };
        // A Bytes buffer is plain data for a var (R-VAR-1, DECISIONS.md 27.1); a match still refuses it (R-MAT-3).
        if self.is_iter_ty(&bind) {
            self.err_e1417(line);
        } else {
            let fn_allowed_var = matches!(self.resolve(&bind), Ty::Fn { .. }) && !v.fn_once;
            let bad_var = !fn_allowed_var && !self.plain(&bind) && !self.is_bytes_owned(&bind) && !self.owned_record(&bind);
            if bad_var {
                self.var_not_plain(name, &bind, line);
            }
            let open_check = !bad_var && !vars_in(&self.zonk(&bind)).is_empty();
            self.push_var(name, bind.clone(), BTreeSet::new(), true, line);
            let vid = {
                let vr = self.vars.last_mut().unwrap();
                vr.is_var = true;
                vr.fn_once = v.fn_once;
                vr.fn_not_send = v.fn_not_send.clone();
                vr.fn_non_idemp = v.fn_non_idemp.clone();
                vr.fn_is_idemp = v.fn_is_idemp;
                vr.id
            };
            if bad_var {
                self.poisoned_e0118_vars.insert(vid);
            } else if open_check && !fn_allowed_var {
                // B-923: `var o = None;` has no payload type yet, so `plain` passed; the test is repeated in `finish_fn`.
                self.open_vars.push((name.to_string(), vid, bind, line));
            }
            return;
        }
        self.push_var(name, bind, BTreeSet::new(), true, line);
        let vid = self.vars.last().unwrap().id;
        self.vars.last_mut().unwrap().is_var = true;
        self.poisoned_e0118_vars.insert(vid);
    }

    /// The E0111 of a `var` whose type is not plain (R-VAR-1).
    fn var_not_plain(&mut self, name: &str, bind: &Ty, line: usize) {
        let shown = self.show(bind);
        self.err(
            line,
            Some("E0111"),
            format!("`var {}` would hold a value of type `{}`, which a var may not hold: a resource, channel end, join handle, unique (other than Bytes and Vec), borrowed or Cell value (R-VAR-1)", name, shown),
        );
    }

    /// `x = e;` (R-VAR-2): `x` must be a var, and the value has the var's type (R-TYP-1).
    fn set_var(&mut self, name: &str, value: &Expr, line: usize) {
        let v = self.expr(value, true);
        match self.vars.iter().rposition(|b| b.name == name) {
            // CD2 (V1): a `var` parameter of a plain type is a slot of the caller's: assigning it replaces that value. A Bytes
            // buffer keeps E0112 (its owner frees it).
            Some(i) if self.vars[i].is_var || (self.vars[i].is_varparam && !self.is_bytes_owned(&self.vars[i].ty.clone()) && !self.owned_record(&self.vars[i].ty.clone())) => {
                let ty = self.zonk(&self.vars[i].ty.clone());
                // R-REG-2: a value of a region is stored only in a var whose type has that region (or an inner one) or an open var
                // scoped inside it; a value of no region may replace one of a region.
                let vz = self.zonk(&v.ty);
                if self.regions_in(&vz).is_empty() {
                    let mut plain = v.clone();
                    plain.ty = vz;
                    self.coerce_v(&plain, &erase(&ty), line);
                } else if self.check_region_fit(&vz, &ty, line, Some(name), true) {
                    if vars_in(&ty).is_empty() {
                        let mut plain = v.clone();
                        plain.ty = erase(&vz);
                        self.coerce_v(&plain, &erase(&ty), line);
                    } else {
                        let mut widened = v.clone();
                        widened.ty = self.widen_to(&vz, &ty);
                        self.coerce_v(&widened, &ty, line);
                    }
                }
                // The variable holds a new value now: an earlier move of it no longer counts (R-LOP-3).
                let id = self.vars[i].id;
                self.root_check(id, "assigned", line);
                self.changes.push((id, "assigned"));
                self.note_outer_mutation(id, line);
                self.unmark_moved(id);
                self.open_moved.remove(&id);
            }
            Some(_) => self.err_help(
                line,
                "E0112",
                format!("`{}` is a let or a parameter, not a var; only a `var` may be assigned (R-VAR-2)", name),
                &format!("make `{}` with `var` instead of `let` where it is first written", name),
            ),
            None if self.statics.contains_key(name) => self.err(
                line,
                Some("E0407"),
                format!("`{}` is a static, a global is immutable (R-SND-7)", name),
            ),
            None => self.err_help(line, "E1402", format!("unresolved name `{}` (R-TYP-2)", name), "check the spelling, or make the name with `let` before this line"),
        }
    }

    /// `while cond { body }` (R-LOP-1, R-LOP-3). The condition and the body are checked once, from the move state
    /// the loop starts with. A binding from before the loop that is moved and not assigned on a path to the
    /// back-edge or a `continue` is moved again by the next iteration: E0114 at the move. After the loop the state is
    /// the state after the condition (the exit is taken there) union the state at each `break`.
    fn while_stmt(&mut self, cond: &Expr, body: &Block, line: usize) {
        // The condition runs on every iteration, so its moves belong to the loop.
        let start_id = self.next_id;
        let loop_tick = self.tick + 1;
        let held_mark = self.held.len();
        self.loops.push((self.vars.len(), start_id));
        self.loop_moves.push(LoopMoves {
            start_id,
            breaks: Vec::new(),
            open_breaks: Vec::new(),
            sites: BTreeSet::new(),
            open_sites: BTreeSet::new(),
            flagged: BTreeSet::new(),
            open_flagged: BTreeSet::new(),
        });
        let mark = self.vars.len();
        self.lift += 1;
        let (c, _) = self.cond(cond, false);
        self.lift -= 1;
        if !self.unify(&c.ty, &Ty::Bool) {
            let shown = self.show(&c.ty);
            self.err_help(line, "E1404", format!("the condition of `while` has type `{}`, not Bool (R-LOP-1)", shown), "write a comparison such as `n < 10`");
        }
        self.promote_open_moves();
        let after_cond = self.moved.clone();
        let log_mark = self.move_log.len();
        let open_after_cond = self.open_moved.clone();
        let for_lent_start = self.changes.len();
        let mut for_lent = if let ExprKind::Call { name, args, .. } = &cond.kind {
            if name.starts_with("__for_cond#") {
                args.first()
                    .and_then(|a| if let ExprKind::Var(vn) = &a.kind { self.for_srcs.get(vn).map(|info| info.roots.clone()) } else { None })
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let bv = self.block(body, true);
        if !for_lent.is_empty() {
            let mut reported = Vec::new();
            self.lent_check(&mut for_lent, &mut reported, for_lent_start, "for", line);
        }
        self.pop_to(mark);
        self.loops.pop();
        // A binding from before the loop that is read in it is read again by the next iteration: live to the loop's end.
        self.bump_tick();
        let (end, first) = (self.tick, loop_tick);
        let at = self.arms.clone();
        for (id, reads) in self.last_use.iter_mut() {
            if *id > self.fn_first_id && *id <= start_id && reads.iter().any(|(u, _)| *u >= first) {
                reads.push((end, at.clone()));
            }
        }
        // Lane 165 review: a loop inside a call's arguments leaves its reads held until the call ends, with the arms of
        // each read; the next iteration reads them again too, so they also get the read at the loop's end.
        let mut held: Vec<usize> = self.held[held_mark..].iter().map(|(id, _)| *id).filter(|id| *id > self.fn_first_id && *id <= start_id).collect();
        held.sort_unstable();
        held.dedup();
        for id in held {
            self.last_use.entry(id).or_default().push((end, at.clone()));
        }
        let mut lm = {
            self.promote_open_moves();
            self.loop_moves.pop().expect("the loop's move state")
        };
        if self.resolve(&bv.ty) != Ty::Never && !self.unify(&bv.ty, &Ty::Unit) {
            let shown = self.show(&bv.ty);
            self.err(line, Some("E1404"), format!("the body of `while` has type `{}`, not unit (R-LOP-1)", shown));
        }
        if self.resolve(&bv.ty) != Ty::Never {
            let live = self.live_sites(&lm);
            lm.flagged.extend(live);
            let open_live: Vec<(usize, usize)> = lm.open_sites.iter().filter(|(id, at)| self.open_moved.get(id) == Some(at)).copied().collect();
            lm.open_flagged.extend(open_live);
        }
        for (id, at) in &lm.open_flagged {
            if let Some(v) = self.vars.iter().rev().find(|v| v.id == *id) {
                if self.can_become_moved_ty(&v.ty) {
                    self.open_loop_moves.push((*id, v.name.clone(), v.ty.clone(), line, *at));
                }
            }
        }
        for (id, at) in &lm.flagged {
            // A move in a nested loop is seen by both loops: one error per move.
            if !self.e0114_reported.insert((*id, *at)) {
                continue;
            }
            let name = self.vars.iter().find(|v| v.id == *id).map_or(String::new(), |v| v.name.clone());
            self.err(
                *at,
                Some("E0114"),
                format!("`{}` is moved inside a `while` loop and not assigned on every path to the next iteration (R-LOP-3)", name),
            );
            self.poison_e0118(*id, line);
        }
        let mut exit = after_cond;
        for b in lm.breaks {
            for (k, v) in b {
                exit.entry(k).or_insert(v);
            }
        }
        let prev = std::mem::replace(&mut self.moved, exit);
        self.sync_moved_from(log_mark, &prev);
        let mut open_exit = open_after_cond;
        for b in lm.open_breaks {
            for (k, v) in b {
                open_exit.entry(k).or_insert(v);
            }
        }
        self.open_moved = open_exit;
    }

    /// The moves inside the loop of bindings from before it that are still in the move state: each would be
    /// moved again by the next iteration if it reached the back-edge or a `continue` (R-LOP-3).
    fn live_sites(&self, lm: &LoopMoves) -> Vec<(usize, usize)> {
        lm.sites.iter().filter(|(id, at)| self.moved.get(id) == Some(at)).copied().collect()
    }

    /// `break;` (R-LOP-2): only inside a `while`; the resources declared in the loop since it started are
    /// dropped by the exit (R-OWN-7).
    fn break_stmt(&mut self, line: usize) {
        match self.loops.last().copied() {
            None => self.err_help(line, "E1405", "`break` outside a `while` loop (R-LOP-2)".to_string(), "`break` only leaves a loop: move it inside the loop or delete it"),
            Some((mark, _)) => {
                self.promote_open_moves();
                self.check_leaks(line, mark);
                self.with_exits(line, mark);
                let state = self.moved.clone();
                let open_state = self.open_moved.clone();
                if let Some(lm) = self.loop_moves.last_mut() {
                    lm.breaks.push(state);
                    lm.open_breaks.push(open_state);
                }
            }
        }
    }

    /// `continue;` (R-LOP-4): the same loop and leak checks as `break`, with its own code outside a loop.
    fn continue_stmt(&mut self, line: usize) {
        match self.loops.last().copied() {
            None => self.err_help(line, "E1411", "`continue` outside a `while` or `for` loop (R-LOP-4)".to_string(), "`continue` only skips to the next round of a loop: move it inside the loop or delete it"),
            Some((mark, _)) => {
                self.promote_open_moves();
                self.check_leaks(line, mark);
                self.with_exits(line, mark);
                if let Some(lm) = self.loop_moves.last() {
                    let live = self.live_sites(lm);
                    let open_live: Vec<(usize, usize)> = lm.open_sites.iter().filter(|(id, at)| self.open_moved.get(id) == Some(at)).copied().collect();
                    if let Some(lm) = self.loop_moves.last_mut() {
                        lm.flagged.extend(live);
                        lm.open_flagged.extend(open_live);
                    }
                }
            }
        }
    }

    /// `match e { pat => expr, ... }` (R-MAT-1 to R-MAT-4). The arms are alternatives: each starts from the
    /// moves made before the match, and the match moves what any arm that completes moves.
    /// An unqualified variant pattern `V(..)` resolved against the scrutinee's enum (R-MAT-5): the same pattern with its
    /// enum filled in, or `None` after E1412 (the scrutinee is no known enum) or E1413 (the enum has no such variant).
    fn qualify_pat(&mut self, pat: &Pat, enum_name: &Option<String>, variants: &[(String, Vec<Ty>)], sty: &Ty, line: usize) -> Option<Pat> {
        let Pat::Variant { name, binds, .. } = pat else { return Some(pat.clone()) };
        match enum_name {
            Some(en) if variants.iter().any(|(v, _)| v == name) => Some(Pat::Variant { ty: en.clone(), name: name.clone(), binds: binds.clone() }),
            Some(en) => {
                let en = en.strip_suffix("$dyn").unwrap_or(en);
                let near = variants.iter().map(|(v, _)| v.as_str()).find(|v| near_name(v, name));
                let hint = near.map_or(String::new(), |v| format!("; did you mean `{}`?", v));
                self.err_help(line, "E1413", format!("no variant `{}` in `{}`, and an uppercase pattern name is never a binding (R-MAT-5){}", name, en, hint), &format!("write one of the choices of `{}`, or a lowercase name to match anything", en));
                None
            }
            None => {
                let shown = self.show(sty);
                // B-449 (lane 153, P4 choice a): a type that only a later line gives the scrutinee is not known here.
                self.err_help(
                    line,
                    "E1412",
                    format!("`{}` cannot be resolved: the scrutinee type `{}` is not a known enum, so write the qualified form `Enum::{}` (R-MAT-5)", name, shown, name),
                    "or annotate where the type is first decided, as in `var o: Option[Color] = None;` or `let ch: Channel[Color] = channel(4, Block);`",
                );
                None
            }
        }
    }

    /// A lowercase binding that spells a variant of the scrutinee's enum is a mistyped variant: E1416 (the lint W1412 of
    /// lane 037 was only a trace note, so it was never seen; lane 045 makes it an error).
    fn lookalike_lint(&mut self, bind: &str, en: &str, variants: &[(String, Vec<Ty>)], line: usize) {
        let en = en.strip_suffix("$dyn").unwrap_or(en);
        if let Some((v, _)) = variants.iter().find(|(v, _)| v.eq_ignore_ascii_case(bind)) {
            self.err_help(
                line,
                "E1416",
                format!("`{}` looks like the choice `{}::{}`, but a lowercase name in a `match` arm matches anything", bind, en, v),
                &format!("write `{}` with a capital letter to match that choice, or use another name to match anything", v),
            );
        }
    }

    /// Lane 894 (B-2069, B-2073): a non-moving field read of an owned scrutinee's binder (`from_owned`, bound at or above `mark`) that is
    /// the value of an arm or branch is a borrow of the binder, which dies at the arm's or branch's end (E0104). The value must be a field
    /// path (`x.o`), owning a unique part; a `borrow` scrutinee's binders are not owned and a moving read is a take-out, not this.
    fn check_owned_field_yield(&mut self, v: &V, tail: Option<&Expr>, moved: bool, mark: usize, line: usize) {
        let Some(t) = tail else { return };
        let _ = (t, moved);
        if !v.lent_field || matches!(self.resolve(&v.ty), Ty::Borrow(_)) || !self.holds_unique(&v.ty) {
            return;
        }
        if let Some(local) = self.vars[mark..].iter().find(|x| x.from_owned && v.lent_roots.contains(&x.id)) {
            let name = local.name.clone();
            self.err_help(
                line,
                "E0104",
                format!("a borrow of `{}`, bound by this pattern, is the value of the arm or block that ends its scope (R-OWN-3, R-MAT-3)", name),
                "return an owned value, or borrow from a name declared outside the match",
            );
        }
    }

    /// A borrow whose root is a binding made at or above `mark` (an arm's or an `is`'s payload binder) would outlive it
    /// when it is the value of the arm or the block (R-OWN-3, E0104).
    fn check_binder_borrow(&mut self, v: &V, mark: usize, line: usize) {
        if matches!(self.resolve(&v.ty), Ty::Borrow(_)) {
            if let Some(local) = self.vars[mark..].iter().find(|x| v.roots.contains(&x.id)) {
                let name = local.name.clone();
                self.err_help(
                    line,
                    "E0104",
                    format!("a borrow of `{}`, bound by this pattern, is the value of the arm or block that ends its scope (R-OWN-3, R-MAT-3)", name),
                    "return an owned value, or borrow from a name declared outside the match",
                );
            }
        }
    }

    /// Whether `e` is a bare name whose value is an owning `Result` (a match or `is` binder consumes it).
    fn owning_name(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var(n) => self.vars.iter().rposition(|v| &v.name == n).map_or(false, |i| self.owning_result(&self.vars[i].ty) || self.owning_enum(&self.vars[i].ty)),
            _ => false,
        }
    }

    /// Whether a scrutinee of `match`, `is` with a binder, or `?` is evaluated in move position. A bare name is
    /// moved when it is an owning `Result` (`owning_name`). A block or `if` passes the move to its tail or branches,
    /// so `{ r }` and `if c { r } else { .. }` consume `r` as the bare name does (lane 038 review F1); the value
    /// of such an expression is checked after it is evaluated, so a non-owning value there is still E0115.
    /// The implementors of a sealed trait as the variants of its `dyn` (lane 035 S3): each holds the implementor, as a
    /// unique value for a `unique dyn`. Sorted by name, so the order of the diagnostics is fixed.
    fn dyn_variants(&self, tr: &str, unique: bool) -> Vec<(String, Vec<Ty>)> {
        let mut impls: Vec<String> = self.trait_impls.iter().filter(|(t, _)| t == tr).map(|(_, ty)| ty.clone()).collect();
        impls.sort();
        impls
            .into_iter()
            .map(|ty| {
                let payload = if unique { Ty::Unique(Box::new(Ty::Named(ty.clone(), Vec::new()))) } else { Ty::Named(ty.clone(), Vec::new()) };
                (ty, vec![payload])
            })
            .collect()
    }

    /// The enum `Trait$dyn` of a lowered `dyn`, under any mode (only the instance recheck sees one).
    fn lowered_dyn_name(&self, t: &Ty) -> Option<String> {
        match self.resolve(t) {
            Ty::Named(n, _) if n.ends_with("$dyn") => Some(n),
            Ty::Unique(x) | Ty::Borrow(x) => self.lowered_dyn_name(&x),
            _ => None,
        }
    }

    /// The trait of a `dyn` scrutinee and whether it is `unique dyn` (lane 035 S3), in a region or not (`dyn T@a`, as `is` reads it).
    fn dyn_scrutinee(&self, t: &Ty) -> Option<(String, bool)> {
        match self.base(t) {
            Ty::Dyn(s) => Some((s, false)),
            Ty::Unique(x) => match self.base(&x) {
                Ty::Dyn(s) => Some((s, true)),
                _ => None,
            },
            _ => None,
        }
    }

    fn consumes_scrutinee(&self, e: &Expr) -> bool {
        match &e.kind {
            // A unique `dyn` is consumed by a match: its payload is moved into the binder.
            ExprKind::Var(n) if self.vars.iter().rposition(|v| &v.name == n).map_or(false, |i| self.dyn_scrutinee(&self.vars[i].ty).map_or(false, |d| d.1)) => true,
            ExprKind::Var(_) => self.owning_name(e),
            // B-684 (293a finding 7): a match is a scrutinee shape too, so a field read in its arm is a take-out.
            ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } => true,
            // Lane 293: a field read is a take-out when its field owns a unique payload (`field`, `take_out`).
            ExprKind::Field { .. } => true,
            _ => false,
        }
    }

    /// A `_` arm, or an `is` that fails, drops the payloads of the variants no earlier arm covered: a unique `Bytes`
    /// is freed, a resource cannot be dropped (E0107, R-OWN-7).
    ///
    /// `what` names the construct in the message (lane 442, D5, B-957): "the `_` arm" or "the failing branch of this `is` test". Only
    /// the `_` arm and an `is` test that names a binder (`r is Err(e)`; `is_pattern` calls this only then) drop a channel end with
    /// a diagnostic. `Ok(_)` as a pattern, `discard r`, a binder never used and an `is` test with no named binder (`r is Err(_)`,
    /// `o is None`) lose the end silently and are not diagnosed (B-957 keeps this gap open).
    fn discard_check(&mut self, variants: &[(String, Vec<Ty>)], covered: &HashSet<String>, line: usize, what: &str) {
        for (v, payload) in variants {
            if !covered.contains(v) && payload.iter().any(|t| self.is_resource(t) || self.chan_end(t)) {
                self.err(
                    line,
                    Some("E0107"),
                    format!("{} drops the resource or channel end in the payload of `{}` without closing it; match `{}` first and close it (R-OWN-7, R-MAT-3)", what, v, v),
                );
            }
        }
    }

    fn match_expr(&mut self, scrut: &Expr, arms: &[Arm], mv: bool, line: usize) -> V {
        // A name holding an owning `Result` is consumed by the match (R-MAT-3): its payloads move into the bindings.
        // lane 129 (U4, B-649): a match over a lowered `Trait$dyn` is the dispatch of a `dyn` call, which was checked before
        // lowering (the instance recheck is the only place that sees one). It reads the `dyn` and moves nothing: a `unique self`
        // method moves the binder of its arm, and the `dyn` itself was moved or borrowed at the call as it was typed.
        let lowered_dyn = match &scrut.kind {
            ExprKind::Var(n) => self.vars.iter().rev().find(|v| &v.name == n).and_then(|v| self.lowered_dyn_name(&v.ty)),
            _ => None,
        };
        let mv_scrut = lowered_dyn.is_none() && self.consumes_scrutinee(scrut);
        self.at_field(scrut, MATCH_AT);
        let mut s = self.expr(scrut, mv_scrut);
        // Lane 894: the binders of an owned scrutinee (not a `borrow`) die at the end of their arm (`from_owned`).
        let scrut_owned = !matches!(self.resolve(&s.ty), Ty::Borrow(_));
        // Lane 507 (B-1474, D1, D2): a `borrow T` of a plain `T`, or a read `dyn` whose arms take plain implementors, is matched as the value.
        let arm_pats: Vec<&Pat> = arms.iter().map(|a| &a.pat).collect();
        if let Some(inner) = self.borrow_copy(&s.ty).or_else(|| self.read_dyn_copy(&s.ty, &arm_pats)) {
            s.ty = inner;
        }
        let owning = self.owning_result(&s.ty) || self.owning_enum(&s.ty);
        let dyn_scrut = self.dyn_scrutinee(&s.ty);
        if !self.plain(&s.ty) && !owning && dyn_scrut.is_none() && lowered_dyn.is_none() {
            if let Some(n) = self.read_holder(scrut, &s.ty) {
                self.err_help(
                    line,
                    "E0115",
                    format!("`{n}` is only read here; write `own {n}` to match its payloads (R-OWN-3, R-MAT-3)"),
                    &format!("write `own {n}`"),
                );
                return self.fresh_v();
            }
            let shown = self.show(&s.ty);
            self.err(
                line,
                Some("E0115"),
                format!("`match` on a value of type `{}`: only a `Result` that holds unique payloads can be matched; a bare resource, unique, handle, channel or borrowed value cannot (R-MAT-3)", shown),
            );
            return self.fresh_v();
        }
        if owning && s.from_field {
            self.err(
                line,
                Some("E0110"),
                "`match` on a field that holds a unique payload would move it out of its owner; a field read is a borrow (R-OWN-11, R-MAT-3)".to_string(),
            );
            return self.fresh_v();
        }
        // The scrutinee is an enum or a Result; an unknown type takes the enum of the first variant pattern.
        // `Ok` and `Err` with no `Result::` take the prelude enum while the scrutinee type is unknown (lane 153, P3).
        let first_variant = arms.iter().find_map(|a| match &a.pat {
            Pat::Variant { ty, .. } if !ty.is_empty() => Some(ty.clone()),
            Pat::Variant { name, .. } if name == "Ok" || name == "Err" => Some("Result".to_string()),
            _ => None,
        });
        if let (Ty::Var(_), Some(t)) = (self.resolve(&s.ty), &first_variant) {
            if t == "Result" {
                let (e, x) = (self.fresh(), self.fresh());
                self.unify_or_err(&s.ty, &Ty::Result(Box::new(e), Box::new(x)), line);
            } else if let Some(sp) = syncx_builtin_spec(t).filter(|sp| sp.is_enum && self.is_syncx_builtin(t)) {
                let args: Vec<Ty> = (0..sp.arity).map(|_| self.fresh()).collect();
                self.unify_or_err(&s.ty, &Ty::Named(t.clone(), args), line);
            } else {
                self.unify_or_err(&s.ty, &Ty::Named(t.clone(), Vec::new()), line);
            }
        }
        let sty = match &lowered_dyn {
            Some(n) => Ty::Named(n.clone(), Vec::new()),
            None => self.resolve(&s.ty),
        };
        // An enum value of region `r`: its payloads are in `r` too (R-REG-5). A `unique dyn T@r` has its region under the mode,
        // so it is read there as well (lane 112 fix round 1).
        let (sbase, sreg) = match &sty {
            Ty::At(x, r) => (self.resolve(x), Some(*r)),
            Ty::Unique(x) if owning && matches!(self.resolve(x), Ty::Named(..)) => (self.resolve(x), self.leaf(x).1),
            Ty::Unique(x) => (sty.clone(), self.leaf(x).1),
            other => (other.clone(), None),
        };
        let (enum_name, variants): (Option<String>, Vec<(String, Vec<Ty>)>) = match &sbase {
            Ty::Result(e, x) => (Some("Result".to_string()), vec![("Ok".to_string(), vec![(**x).clone()]), ("Err".to_string(), vec![(**e).clone()])]),
            Ty::Option(x) => (Some("Option".to_string()), vec![("Some".to_string(), vec![(**x).clone()]), ("None".to_string(), vec![])]),
            // lane 129: the payloads of a lowered `dyn` take the mode of the `dyn` (a unique one binds `unique T`, as `dyn_variants` does).
            Ty::Named(n, _) if lowered_dyn.is_some() => {
                let unique = matches!(self.resolve(&s.ty), Ty::Unique(_));
                let tr = n.trim_end_matches("$dyn").to_string();
                (Some(n.clone()), self.dyn_variants(&tr, unique))
            }
            Ty::Named(n, args) if self.syncx_enum_variants(n, args).is_some() => {
                let vs = self.syncx_enum_variants(n, args).unwrap_or_default();
                (Some(n.clone()), vs)
            }
            Ty::Named(n, _) if self.adts.get(n).map_or(false, |d| d.is_enum) => (Some(n.clone()), self.variants.get(n).cloned().unwrap_or_default()),
            // A `dyn` of a sealed trait is matched by its implementors: `Circle(c) => ...` binds the value (R-TRT-9).
            _ if dyn_scrut.is_some() => {
                let (tr, unique) = dyn_scrut.clone().unwrap_or_default();
                let variants = self.dyn_variants(&tr, unique);
                (Some(tr), variants)
            }
            _ => (None, Vec::new()),
        };
        let variants: Vec<(String, Vec<Ty>)> = variants.into_iter().map(|(n, ps)| (n, ps.iter().map(|p| self.lift(p, sreg)).collect())).collect();
        if enum_name.is_none() && first_variant.is_some() {
            let shown = self.show(&sty);
            self.err_help(line, "E1406", format!("`match` on a value of type `{}`, which is not an enum (R-MAT-1)", shown), "`match` works on an enum, a number, text or a true/false value");
            return self.fresh_v();
        }
        if arms.is_empty() {
            self.err_help(line, "E1407", "`match` has no arms, so it is not exhaustive (R-MAT-2)".to_string(), "add an arm for each choice, or one last arm `_ => ...`");
            return self.fresh_v();
        }
        self.promote_open_moves();
        let before = self.moved.clone();
        let log_mark = self.move_log.len();
        let open_before = self.open_moved.clone();
        let mut covered: HashSet<String> = HashSet::new();
        let mut catch_all = false;
        // Literal arms (`0 =>`, `"quit" =>`, `true =>`): the ones seen, to refuse a repeat and to know whether `true` and
        // `false` are both there.
        let mut lits: Vec<Lit> = Vec::new();
        let mut done: Vec<(V, HashMap<usize, usize>, HashMap<usize, usize>)> = Vec::new();
        let branch = self.new_branch();
        for (ai, arm) in arms.iter().enumerate() {
            if catch_all {
                self.err_help(arm.line, "E1408", "this arm follows a catch-all pattern, so it is unreachable (R-MAT-4)".to_string(), "delete this arm, or move the catch-all arm to the end");
            }
            let mark = self.vars.len();
            let prev = std::mem::replace(&mut self.moved, before.clone());
            self.sync_moved_from(log_mark, &prev);
            self.open_moved = open_before.clone();
            let mut ok = true;
            let qualified = match &arm.pat {
                Pat::Variant { ty, .. } if ty.is_empty() => self.qualify_pat(&arm.pat, &enum_name, &variants, &sty, arm.line),
                p => Some(p.clone()),
            };
            let Some(pat) = qualified else {
                self.pop_to(mark);
                continue;
            };
            if let (Pat::Bind(n), Some(en)) = (&pat, &enum_name) {
                self.lookalike_lint(n, en, &variants, arm.line);
            }
            match &pat {
                Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
                Pat::Wild => {
                    if owning {
                        self.discard_check(&variants, &covered, arm.line, "the `_` arm");
                    }
                    catch_all = true
                }
                Pat::Bind(n) => {
                    catch_all = true;
                    self.commit_whole(&sty);
                    self.push_var(n, sty.clone(), BTreeSet::new(), true, arm.line);
                }
                Pat::Lit(l, site) => {
                    if enum_name.is_some() {
                        let shown = self.show(&sty);
                        self.err_help(arm.line, "E1406", format!("a literal pattern does not match a scrutinee of type `{}` (R-MAT-1)", shown), "write one of the choices of the enum, or `_`");
                        ok = false;
                    } else {
                        // A literal of the wrong kind is said in the words of the `match`, not as a bare type mismatch.
                        let (kind, want) = match l {
                            Lit::Int(_) => ("a number", self.fresh_int()),
                            Lit::Float(_) => ("a Float", Ty::Float),
                            Lit::Str(_) => ("text", Ty::Str),
                            Lit::Bool(_) => ("true or false", Ty::Bool),
                        };
                        if !self.unify(&sty, &want) {
                            let shown = self.show(&sty);
                            self.err_help(arm.line, "E1401", format!("this pattern is {}, but the `match` is on a value of type {} (R-MAT-8)", kind, shown), &format!("write a pattern of type {}, or `_`", shown));
                        }
                        match l {
                            Lit::Int(n) => {
                                let t = want;
                                self.widths.push((site.clone(), t.clone()));
                                self.pending.push((*n as i128, t.clone(), arm.line));
                                self.int_only.push((t, arm.line, "a number pattern in `match`"));
                            }
                            Lit::Float(_) | Lit::Str(_) | Lit::Bool(_) => {}
                        }
                        if lits.contains(l) {
                            self.err_help(arm.line, "E1408", "this pattern is matched by an earlier arm (R-MAT-4)".to_string(), "delete this arm, or change its pattern");
                        }
                        lits.push(l.clone());
                    }
                }
                Pat::Variant { ty, name, binds } => {
                    let user_ty = ty.strip_suffix("$dyn").unwrap_or(ty);
                    if enum_name.as_deref() != Some(ty.as_str()) {
                        let want = enum_name.as_deref().map(|w| w.strip_suffix("$dyn").unwrap_or(w)).unwrap_or_default();
                        self.err(
                            arm.line,
                            Some("E1406"),
                            format!("pattern `{}::{}` does not match a scrutinee of type `{}` (R-MAT-1)", user_ty, name, want),
                        );
                        ok = false;
                    } else { match variants.iter().find(|(v, _)| v == name) {
                        None => {
                            self.err(arm.line, Some("E1402"), format!("unknown variant `{}::{}`", user_ty, name));
                            ok = false;
                        }
                        Some((_, payload)) => {
                            // patlower.rs gives each arm it generates for a nested or or-pattern the `match` line, and the body of the
                            // arm the line of its source row (lane 539, D1): the row's line is where the user wrote the pattern.
                            let at = if arm.line == line { row_line(&arm.body, line) } else { arm.line };
                            self.type_use(at, ty, "a pattern of variant", &format!("`{}`", name));
                            if payload.len() != binds.len() {
                                self.err(
                                    arm.line,
                                    Some("E1403"),
                                    format!("`{}::{}` has {} payload value(s), the pattern binds {}", user_ty, name, payload.len(), binds.len()),
                                );
                            }
                            if !covered.insert(name.clone()) {
                                self.err_help(arm.line, "E1408", format!("`{}::{}` is matched by an earlier arm (R-MAT-4)", user_ty, name), "delete this arm, or change its pattern");
                            }
                            let mut seen_binds: HashSet<&str> = HashSet::new();
                            let mut reported_binds: HashSet<&str> = HashSet::new();
                            for (b, pt) in binds.iter().zip(payload.iter()) {
                                if b != "_" {
                                    if !seen_binds.insert(b.as_str()) {
                                        if reported_binds.insert(b.as_str()) {
                                            self.err(
                                                arm.line,
                                                Some("E1403"),
                                                format!("binder `{}` is bound more than once in this pattern (R-TYP-4)", b),
                                            );
                                        }
                                        ok = false;
                                        continue;
                                    }
                                    self.push_var(b, pt.clone(), BTreeSet::new(), true, arm.line);
                                } else if self.is_resource(pt) {
                                    self.err(
                                        arm.line,
                                        Some("E0107"),
                                        format!("`{}::{}(_)` would drop a resource without closing it; bind it and close it (R-OWN-7, R-MAT-3)", user_ty, name),
                                    );
                                }
                            }
                        }
                    } }
                }
            }
            if ok {
                self.enter_arm(branch, ai as u32);
                for b in &mut self.vars[mark..] {
                    b.from_owned = scrut_owned;
                }
                if self.mentions_e0109(&sty) {
                    for b in &self.vars[mark..] {
                        self.poisoned_e0118_vars.insert(b.id);
                    }
                }
                let mvb = self.yield_moves(&arm.body, mv, mark);
                self.narrow_pos = matches!(arm.body.kind, ExprKind::If { .. });
                let v = self.expr(&arm.body, mvb);
                self.narrow_pos = false;
                self.leave_arm();
                self.check_binder_borrow(&v, mark, arm.line);
                self.check_owned_field_yield(&v, Some(&arm.body), mvb, mark, arm.line);
                self.pop_to(mark);
                let arm_moved = std::mem::replace(&mut self.moved, before.clone());
                self.sync_moved_from(log_mark, &arm_moved);
                done.push((v, arm_moved, std::mem::replace(&mut self.open_moved, open_before.clone())));
            } else {
                self.pop_to(mark);
            }
        }
        if let (Some((tr, _)), None) = (&dyn_scrut, &lowered_dyn) {
            self.pkg_facts.dyn_matches.push((line, tr.clone(), catch_all));
        }
        if !catch_all && !lits.is_empty() {
            let both_bools = lits.contains(&Lit::Bool(true)) && lits.contains(&Lit::Bool(false));
            if !both_bools {
                let msg = if lits.iter().all(|l| matches!(l, Lit::Bool(_))) {
                    "non-exhaustive `match`: a Bool needs both `true` and `false`, or a last arm `_` (R-MAT-2)"
                } else {
                    "non-exhaustive `match`: numbers and text cannot all be listed, so the last arm must be `_` (R-MAT-2)"
                };
                self.err_help(line, "E1407", msg.to_string(), "end the `match` with an arm `_ => ...`");
            }
        }
        if !catch_all {
            let missing: Vec<String> = variants.iter().filter(|(v, _)| !covered.contains(v)).map(|(v, _)| v.clone()).collect();
            if !missing.is_empty() {
                let shown = enum_name.clone().unwrap_or_default();
                let list: Vec<String> = missing.iter().map(|m| format!("`{}::{}`", shown, m)).collect();
                self.err_help(
                    line,
                    "E1407",
                    format!("non-exhaustive `match`: no arm for {} and no `_` (R-MAT-2)", list.join(", ")),
                    "add an arm for each missing choice, or one last arm `_ => ...`",
                );
            }
        }
        // The result is the type of the arms that complete, which must agree.
        let mut result: Option<Ty> = None;
        let mut srcs = BTreeSet::new();
        let mut roots = BTreeSet::new();
        let mut lent_field = false;
        let mut lent_roots = BTreeSet::new();
        let mut tail_spawn = false;
        let mut tail_spawn_reported = false;
        let arm_tys: Vec<Ty> = done.iter().filter(|(v, _, _)| self.resolve(&v.ty) != Ty::Never).map(|(v, _, _)| v.ty.clone()).collect();
        let mut arm_tys = self.join_regions(&arm_tys).into_iter();
        for (v, _, _) in &done {
            if self.resolve(&v.ty) == Ty::Never {
                continue;
            }
            let vt = arm_tys.next().unwrap_or_else(|| v.ty.clone());
            roots.extend(v.roots.iter().cloned());
            lent_field |= v.lent_field;
            lent_roots.extend(v.lent_roots.iter().cloned());
            tail_spawn |= v.tail_spawn;
            match result.clone() {
                None => result = Some(vt),
                Some(r) => {
                    let (vr, rr) = (self.resolve(&vt), self.resolve(&r));
                    if v.tail_spawn && matches!(vr, Ty::Unit) && !matches!(rr, Ty::Unit | Ty::Never | Ty::Var(_)) {
                        if !tail_spawn_reported {
                            self.report_tail_spawn_mismatch(&rr, line);
                            tail_spawn_reported = true;
                        }
                    } else if tail_spawn && matches!(rr, Ty::Unit) && !matches!(vr, Ty::Unit | Ty::Never | Ty::Var(_)) {
                        if !tail_spawn_reported {
                            self.report_tail_spawn_mismatch(&vr, line);
                            tail_spawn_reported = true;
                        }
                    } else {
                        self.unify_or_err(&vt, &r, line);
                    }
                }
            }
            srcs.extend(v.srcs.iter().cloned());
        }
        // Moves: what any completing arm moves is moved after the match; an arm that leaves a resource open
        // while another closes it is E0107, as for an `if`.
        // Only the arms that complete reach the code after the match (a `break` or `return` arm does not).
        let live: Vec<&HashMap<usize, usize>> = done
            .iter()
            .filter(|(v, _, _)| self.resolve(&v.ty) != Ty::Never)
            .map(|(_, m, _)| m)
            .collect();
        let live = if live.is_empty() { done.iter().map(|(_, m, _)| m).collect() } else { live };
        let mut union = HashMap::new();
        for m in live {
            for (k, v) in m {
                union.entry(*k).or_insert(*v);
            }
        }
        for (v, m, _) in &done {
            if self.resolve(&v.ty) != Ty::Never {
                // B-848 (lane 460 D1): the message names the `match`, not an `if`.
                self.one_path_closes(&union, m, line, "arm of this `match`");
            }
        }
        let prev = std::mem::replace(&mut self.moved, union);
        self.sync_moved_from(log_mark, &prev);
        let open_live: Vec<&HashMap<usize, usize>> = done
            .iter()
            .filter(|(v, _, _)| self.resolve(&v.ty) != Ty::Never)
            .map(|(_, _, m)| m)
            .collect();
        let open_live = if open_live.is_empty() { done.iter().map(|(_, _, m)| m).collect() } else { open_live };
        let mut open_union = HashMap::new();
        for m in open_live {
            for (k, v) in m {
                open_union.entry(*k).or_insert(*v);
            }
        }
        self.open_moved = open_union;
        match result {
            Some(t) => {
                let mut out = self.mk(t, srcs);
                out.roots = roots;
                out.lent_field = lent_field;
                out.lent_roots = lent_roots;
                out.tail_spawn = tail_spawn;
                out.fn_once = done.iter().any(|(v, _, _)| v.fn_once);
                out.fn_not_send = done.iter().find_map(|(v, _, _)| v.fn_not_send.clone());
                out.fn_non_idemp = done.iter().find_map(|(v, _, _)| v.fn_non_idemp.clone());
                out.fn_is_idemp = !done.is_empty() && done.iter().all(|(v, _, _)| v.fn_is_idemp);
                out
            }
            None if done.is_empty() => self.fresh_v(),
            None => self.mk(Ty::Never, BTreeSet::new()),
        }
    }

    fn select_expr(&mut self, arms: &[crate::parser::SelectArm], mv: bool, line: usize) -> V {
        use crate::parser::SelectArmKind;
        if arms.is_empty() {
            self.err_help(line, "E1401", "`select` must have at least 1 arm (R-SEL-1)".to_string(), "add at least one channel, timer, `ctx_done`, or `default` arm");
            return self.fresh_v();
        }
        if arms.len() > 64 {
            self.err(line, Some("E1401"), format!("`select` has {} arms, exceeding the maximum of 64 (R-SEL-1)", arms.len()));
        }
        let mut default_count = 0usize;
        let mut after_count = 0usize;
        let mut ctx_count = 0usize;
        for arm in arms {
            match &arm.kind {
                SelectArmKind::Default => {
                    default_count += 1;
                    if default_count > 1 {
                        self.err(arm.line, Some("E1401"), "`select` may have at most one `default` arm (R-SEL-1)".to_string());
                    }
                }
                SelectArmKind::After { .. } => {
                    after_count += 1;
                    if after_count > 1 {
                        self.err(arm.line, Some("E1401"), "`select` may have at most one `after` arm (R-SEL-1)".to_string());
                    }
                }
                SelectArmKind::CtxDone { .. } => {
                    ctx_count += 1;
                    if ctx_count > 1 {
                        self.err(arm.line, Some("E1401"), "`select` may have at most one `ctx_done` arm (R-SEL-1)".to_string());
                    }
                }
                SelectArmKind::Recv { .. } | SelectArmKind::Send { .. } => {}
            }
        }
        if default_count > 0 && after_count > 0 {
            self.err_help(
                line,
                "E1401",
                "`select` cannot combine `default` and `after` because `default` never suspends (R-SEL-1)".to_string(),
                "remove `after`, or replace `default` with `after 0`",
            );
        }

        // Stage 1: evaluate all arm headers left-to-right before suspension, tracking bindings per arm and cross-header aliases.
        let mut arm_binds: Vec<Option<(String, Ty, usize)>> = vec![None; arms.len()];
        let mut lent: Vec<(usize, String)> = Vec::new();
        let mut reported: Vec<usize> = Vec::new();
        let view_mark = self.view_lent.len();
        let multi_arm = arms.len() >= 2;
        for (ai, arm) in arms.iter().enumerate() {
            match &arm.kind {
                SelectArmKind::Recv { bind, chan } => {
                    let chg_start = self.changes.len();
                    let lends = self.lent_roots(chan);
                    let ch = self.expr(chan, false);
                    let view = self.view_lends(chan, &ch);
                    self.lent_check(&mut lent, &mut reported, chg_start, "select", chan.line);
                    self.note_view_lent(&view);
                    lent.extend(self.lent_kept(lends));
                    if let Some(el) = self.chan_elem(&ch.ty, false, chan.line) {
                        if bind != "_" {
                            arm_binds[ai] = Some((bind.clone(), el, arm.line));
                        } else if self.linear(&el) {
                            self.err(
                                arm.line,
                                Some("E0107"),
                                "discarding a linear resource received in `select` with `_` drops it unclosed (R-SEL-3, R-OWN-7)".to_string(),
                            );
                        }
                    }
                }
                SelectArmKind::Send { chan, val } => {
                    let chg_start1 = self.changes.len();
                    let lends1 = self.lent_roots(chan);
                    let ch = self.expr(chan, false);
                    let view1 = self.view_lends(chan, &ch);
                    self.lent_check(&mut lent, &mut reported, chg_start1, "select", chan.line);
                    self.note_view_lent(&view1);
                    lent.extend(self.lent_kept(lends1));

                    let chg_start2 = self.changes.len();
                    let lends2 = self.lent_roots(val);
                    let v = self.expr(val, true);
                    let view2 = self.view_lends(val, &v);
                    self.lent_check(&mut lent, &mut reported, chg_start2, "select", val.line);
                    self.note_view_lent(&view2);
                    lent.extend(self.lent_kept(lends2));

                    let at = val.line;
                    if let Some(el) = self.chan_elem(&ch.ty, true, chan.line) {
                        if !self.raw_use(&v, at, "sent on a channel") {
                            if let Some(r) = self.arena_in(&v.ty) {
                                self.err_help(at, "E0202", format!("a value of arena `{}` is sent on a channel; it escapes its arena (R-REG-2)", self.arena_name(r)), ARENA_REWRITES);
                            } else {
                                match self.resolve(&v.ty) {
                                    Ty::Borrow(_) => match self.read_src(&v) {
                                        Some(n) => self.err_help(
                                            at,
                                            "E0103",
                                            format!("`{n}` is only read here; write `own {n}` to keep it (R-OWN-3)"),
                                            &format!("write `own {n}`"),
                                        ),
                                        None => self.err(at, Some("E0103"), "a borrow is sent on a channel; it escapes the call (R-OWN-3)".to_string()),
                                    },
                                    _ => {
                                        if multi_arm && self.linear(&v.ty) {
                                            self.err(
                                                at,
                                                Some("E0107"),
                                                "`send` of a linear resource in a multi-arm `select` could silently drop it if another arm wins (R-SEL-3, R-OWN-7)".to_string(),
                                            );
                                        }
                                        if self.send_check(&v.ty, at, "sent on a channel") {
                                            self.send_value(&el, &v.ty, at);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                SelectArmKind::CtxDone { bind, ctx } => {
                    let chg_start = self.changes.len();
                    let lends = self.lent_roots(ctx);
                    let cv = self.expr(ctx, false);
                    let view = self.view_lends(ctx, &cv);
                    self.lent_check(&mut lent, &mut reported, chg_start, "select", ctx.line);
                    self.note_view_lent(&view);
                    lent.extend(self.lent_kept(lends));

                    let cty = self.without_modes(&cv.ty);
                    match cty {
                        Ty::Var(_) | Ty::Never => self.unify_or_err(&cty, &Ty::Named("Context".to_string(), Vec::new()), ctx.line),
                        Ty::Named(n, _) if n == "Context" => {}
                        _ => {
                            let shown = self.show_plain(&cv.ty);
                            self.err(ctx.line, Some("E1401"), format!("`ctx_done` expects `Context` or `borrow Context`, found `{}` (R-SEL-3)", shown));
                        }
                    }
                    if bind != "_" {
                        arm_binds[ai] = Some((bind.clone(), Ty::Named("CtxErr".to_string(), Vec::new()), arm.line));
                    }
                }
                SelectArmKind::After(ms) => {
                    let chg_start = self.changes.len();
                    let lends = self.lent_roots(ms);
                    let mv_expr = self.expr(ms, false);
                    let view = self.view_lends(ms, &mv_expr);
                    self.lent_check(&mut lent, &mut reported, chg_start, "select", ms.line);
                    self.note_view_lent(&view);
                    lent.extend(self.lent_kept(lends));
                    self.unify_or_err(&mv_expr.ty, &Ty::Int, ms.line);
                }
                SelectArmKind::Default => {}
            }
        }
        self.view_lent.truncate(view_mark);

        // Stage 2: check arm bodies in isolated branch move state and unify result types.
        self.promote_open_moves();
        let before = self.moved.clone();
        let log_mark = self.move_log.len();
        let open_before = self.open_moved.clone();
        let mut done: Vec<(V, HashMap<usize, usize>, HashMap<usize, usize>)> = Vec::new();
        let branch = self.new_branch();
        for (ai, arm) in arms.iter().enumerate() {
            let mark = self.vars.len();
            let prev = std::mem::replace(&mut self.moved, before.clone());
            self.sync_moved_from(log_mark, &prev);
            self.open_moved = open_before.clone();
            if let Some((bname, bty, bline)) = arm_binds[ai].take() {
                self.push_var(&bname, bty, BTreeSet::new(), true, bline);
            }
            self.enter_arm(branch, ai as u32);
            for b in &mut self.vars[mark..] {
                b.from_owned = true;
            }
            let mvb = self.yield_moves(&arm.body, mv, mark);
            self.narrow_pos = matches!(arm.body.kind, ExprKind::If { .. });
            let v = self.expr(&arm.body, mvb);
            self.narrow_pos = false;
            self.leave_arm();
            self.check_binder_borrow(&v, mark, arm.line);
            self.check_owned_field_yield(&v, Some(&arm.body), mvb, mark, arm.line);
            self.pop_to(mark);
            let arm_moved = std::mem::replace(&mut self.moved, before.clone());
            self.sync_moved_from(log_mark, &arm_moved);
            done.push((v, arm_moved, std::mem::replace(&mut self.open_moved, open_before.clone())));
        }

        let mut result: Option<Ty> = None;
        let mut srcs = BTreeSet::new();
        let mut roots = BTreeSet::new();
        let mut lent_field = false;
        let mut lent_roots = BTreeSet::new();
        let mut tail_spawn = false;
        let mut tail_spawn_reported = false;
        let arm_tys: Vec<Ty> = done.iter().filter(|(v, _, _)| self.resolve(&v.ty) != Ty::Never).map(|(v, _, _)| v.ty.clone()).collect();
        let mut arm_tys = self.join_regions(&arm_tys).into_iter();
        for (v, _, _) in &done {
            if self.resolve(&v.ty) == Ty::Never {
                continue;
            }
            let vt = arm_tys.next().unwrap_or_else(|| v.ty.clone());
            roots.extend(v.roots.iter().cloned());
            lent_field |= v.lent_field;
            lent_roots.extend(v.lent_roots.iter().cloned());
            tail_spawn |= v.tail_spawn;
            match result.clone() {
                None => result = Some(vt),
                Some(r) => {
                    let (vr, rr) = (self.resolve(&vt), self.resolve(&r));
                    if v.tail_spawn && matches!(vr, Ty::Unit) && !matches!(rr, Ty::Unit | Ty::Never | Ty::Var(_)) {
                        if !tail_spawn_reported {
                            self.report_tail_spawn_mismatch(&rr, line);
                            tail_spawn_reported = true;
                        }
                    } else if tail_spawn && matches!(rr, Ty::Unit) && !matches!(vr, Ty::Unit | Ty::Never | Ty::Var(_)) {
                        if !tail_spawn_reported {
                            self.report_tail_spawn_mismatch(&vr, line);
                            tail_spawn_reported = true;
                        }
                    } else {
                        self.unify_or_err(&vt, &r, line);
                    }
                }
            }
            srcs.extend(v.srcs.iter().cloned());
        }
        let live: Vec<&HashMap<usize, usize>> = done.iter().filter(|(v, _, _)| self.resolve(&v.ty) != Ty::Never).map(|(_, m, _)| m).collect();
        let live = if live.is_empty() { done.iter().map(|(_, m, _)| m).collect() } else { live };
        let mut union = HashMap::new();
        for m in live {
            for (k, v) in m {
                union.entry(*k).or_insert(*v);
            }
        }
        for (v, m, _) in &done {
            if self.resolve(&v.ty) != Ty::Never {
                self.one_path_closes(&union, m, line, "arm of this `select`");
            }
        }
        let prev = std::mem::replace(&mut self.moved, union);
        self.sync_moved_from(log_mark, &prev);
        let open_live: Vec<&HashMap<usize, usize>> = done.iter().filter(|(v, _, _)| self.resolve(&v.ty) != Ty::Never).map(|(_, _, m)| m).collect();
        let open_live = if open_live.is_empty() { done.iter().map(|(_, _, m)| m).collect() } else { open_live };
        let mut open_union = HashMap::new();
        for m in open_live {
            for (k, v) in m {
                open_union.entry(*k).or_insert(*v);
            }
        }
        self.open_moved = open_union;
        match result {
            Some(t) => {
                let mut out = self.mk(t, srcs);
                out.roots = roots;
                out.lent_field = lent_field;
                out.lent_roots = lent_roots;
                out.tail_spawn = tail_spawn;
                out.fn_once = done.iter().any(|(v, _, _)| v.fn_once);
                out.fn_not_send = done.iter().find_map(|(v, _, _)| v.fn_not_send.clone());
                out.fn_non_idemp = done.iter().find_map(|(v, _, _)| v.fn_non_idemp.clone());
                out.fn_is_idemp = !done.is_empty() && done.iter().all(|(v, _, _)| v.fn_is_idemp);
                out
            }
            None => self.mk(Ty::Never, BTreeSet::new()),
        }
    }

    fn binary(&mut self, e: &Expr, op: BinOp, lhs: &Expr, rhs: &Expr, site: &IntSite, line: usize) -> V {
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                let l = self.expr(lhs, false);
                let r = self.expr(rhs, false);
                // `"hi " + name`: `+` joins two Strs into a new Str. Nothing else is defined on Str.
                // Lane 458 (B-1052): a `borrow Str` operand is read as a Str; the sum is a new Str that does not alias it.
                let (lb, rb) = (self.strip_borrow(&l.ty), self.strip_borrow(&r.ty));
                if op == BinOp::Add && (self.resolve(&lb) == Ty::Str || self.resolve(&rb) == Ty::Str) {
                    self.unify_or_err(&lb, &Ty::Str, line);
                    self.unify_or_err(&rb, &Ty::Str, line);
                    STR_CAT_SITES.with(|s| s.borrow_mut().insert(Rc::as_ptr(site) as usize));
                    return self.mk(Ty::Str, BTreeSet::new());
                }
                // Both operands and the result have one integer type, chosen by the context.
                let t = self.fresh_int();
                let (lt, rt) = (self.read_scalar(&l.ty), self.read_scalar(&r.ty));
                self.unify_or_err(&lt, &t, line);
                self.unify_or_err(&rt, &t, line);
                self.widths.push((site.clone(), t.clone()));
                if op == BinOp::Rem {
                    self.int_only.push((t.clone(), line, "`%`"));
                }
                if let Some(c) = self.const_of(e) {
                    self.pending.push((c, t.clone(), line));
                }
                // `%` overflows exactly when `/` does (MIN % -1, R-RES-5): its quotient is checked too.
                if op == BinOp::Rem {
                    if let (Some(a), Some(b)) = (self.const_of(lhs), self.const_of(rhs)) {
                        if b != 0 {
                            self.pending.push((a / b, t.clone(), line));
                        }
                    }
                }
                self.mk(t, BTreeSet::new())
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                let l = self.expr(lhs, false);
                let r = self.expr(rhs, false);
                let t = self.fresh_int();
                let (lt, rt) = (self.read_scalar(&l.ty), self.read_scalar(&r.ty));
                self.unify_or_err(&lt, &t, line);
                self.unify_or_err(&rt, &t, line);
                self.widths.push((site.clone(), t.clone()));
                self.int_only.push((t.clone(), line, match op { BinOp::BitAnd => "`&`", BinOp::BitOr => "`|`", _ => "`^`" }));
                self.mk(t, BTreeSet::new())
            }
            BinOp::Shl | BinOp::Shr => {
                // The result has the left operand's type; the count is any integer, checked at run time (R-OPS-4).
                let l = self.expr(lhs, false);
                let r = self.expr(rhs, false);
                let t = self.fresh_int();
                let (lt, rt) = (self.read_scalar(&l.ty), self.read_scalar(&r.ty));
                self.unify_or_err(&lt, &t, line);
                let count = self.fresh_int();
                self.unify_or_err(&rt, &count, line);
                self.widths.push((site.clone(), t.clone()));
                self.int_only.push((t.clone(), line, if op == BinOp::Shl { "`<<`" } else { "`>>`" }));
                self.int_only.push((count.clone(), line, if op == BinOp::Shl { "`<<`" } else { "`>>`" }));
                self.mk(t, BTreeSet::new())
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let shown = match op {
                    BinOp::Lt => "<",
                    BinOp::Le => "<=",
                    BinOp::Gt => ">",
                    _ => ">=",
                };
                let (l, r) = self.compare_operands(lhs, rhs, shown);
                if self.wrapper_compared(&l.ty, &r.ty, line) || self.raw_compared(&l.ty, &r.ty, line, shown) {
                    return self.mk(Ty::Bool, BTreeSet::new());
                }
                let t = self.fresh_int();
                let (lt, rt) = (self.read_scalar(&l.ty), self.read_scalar(&r.ty));
                self.unify_or_err(&lt, &t, line);
                self.unify_or_err(&rt, &t, line);
                self.widths.push((site.clone(), t.clone()));
                self.mk(Ty::Bool, BTreeSet::new())
            }
            BinOp::And => {
                // The bindings of an `x is p` conjunct are in scope to its right and nowhere else (R-MAT-7).
                let mark = self.vars.len();
                let (v, _) = self.cond(e, false);
                self.last_conjunct_binders(e, mark);
                self.pop_to(mark);
                v
            }
            BinOp::Or => {
                // Both operands are Bool; the right one is evaluated only when the left does not decide (R-OPS-2).
                let l = self.expr(lhs, false);
                let r = self.expr(rhs, false);
                self.unify_or_err(&l.ty, &Ty::Bool, line);
                self.unify_or_err(&r.ty, &Ty::Bool, line);
                self.mk(Ty::Bool, BTreeSet::new())
            }
            BinOp::Eq | BinOp::NotEq => {
                let op_s = if op == BinOp::Eq { "==" } else { "!=" };
                let (l, r) = self.compare_operands(lhs, rhs, op_s);
                if self.wrapper_compared(&l.ty, &r.ty, line) || self.raw_compared(&l.ty, &r.ty, line, op_s) {
                    return self.mk(Ty::Bool, BTreeSet::new());
                }
                // Lane 448 (B-1125): a `borrow T` operand needs the bound exactly as a bare `T` does.
                let bare = self.strip_borrow(&l.ty);
                if let Ty::Param(p) = self.resolve(&bare) {
                    // A parameter bounded by `Eq` compares with `==` and `!=` (lane 130 T1); every other operation stays E0605.
                    let eq = self.tbounds.iter().any(|(n, b)| *n == p && b.iter().any(|x| x == "Eq"));
                    if !eq {
                        self.param_operation(&p, line);
                    }
                }
                // Lane 315 D1: the hidden C pointer of a foreign handle is never compared.
                if let Some(h) = self.handle_in_ty(&l.ty, &mut HashSet::new()) {
                    self.err(line, Some("E1505"), format!("a comparison of the handle `{}`: the C pointer is hidden, so a handle (or a value holding one) is never compared (R-CTX-5)", h));
                }
                // `==` only reads its operands, so one `borrow` wrapper on either side is dropped before the types
                // are compared (B-199): `unique Bytes == borrow Bytes` holds in both orders and moves neither.
                let (lt, rt) = (self.strip_borrow(&l.ty), self.strip_borrow(&r.ty));
                // Lane 458 (B-1128): the read of a Bytes field of a unique value is `unique Bytes`; the comparison reads it and moves
                // nothing, so a `unique` wrapper over Bytes is dropped on either side too (any other `unique` type keeps its verdict).
                // Only when both sides are closed: an open type (a channel element not fixed yet) meets `unique Bytes` as it did,
                // so it is not bound to a counted `Bytes` that a later `send` of an owned Bytes would refuse.
                let open = matches!(self.resolve(&lt), Ty::Var(_)) || matches!(self.resolve(&rt), Ty::Var(_));
                let (lt, rt) = if open { (lt, rt) } else { (self.strip_unique_bytes(&lt), self.strip_unique_bytes(&rt)) };
                self.unify_or_err(&rt, &lt, line);
                // B-1358: `==` / `!=` on `Option[T]` (and nested `Option` / `Result` / compound types holding `T`) requires `T: Eq`.
                let l_after = self.zonk(&lt);
                let r_after = self.zonk(&rt);
                if let Some(p) = self.uncomparable_param_in(&l_after).or_else(|| self.uncomparable_param_in(&r_after)) {
                    self.param_operation(&p, line);
                } else if self.ty_open(&l_after) {
                    self.eq_param_sites.push((l_after, line));
                }
                // B-689: the interpreter compares two Vecs, the C backend has no equality for one, so the checker refuses it.
                // Lane 514 (B-1752): also a value that holds a Vec (an `Option`, a `Result`, a record or an enum, at any depth).
                self.vec_sink(&lt, line, "compared with `==` or `!=`");
                self.widths.push((site.clone(), l.ty.clone()));
                self.mk(Ty::Bool, BTreeSet::new())
            }
        }
    }

    /// B-1358: the first type parameter inside `t` (through `Option`, `Result`, `borrow`, `unique`, etc.) that lacks an `Eq` bound.
    fn uncomparable_param_in(&self, t: &Ty) -> Option<String> {
        match self.resolve(t) {
            Ty::Param(p) => {
                let eq = self.tbounds.iter().any(|(n, b)| *n == p && b.iter().any(|x| x == "Eq"));
                if eq { None } else { Some(p) }
            }
            Ty::Unique(x)
            | Ty::Borrow(x)
            | Ty::At(x, _)
            | Ty::Option(x)
            | Ty::Vec(x)
            | Ty::Slice(x)
            | Ty::Cell(x)
            | Ty::Channel(x)
            | Ty::Sender(x)
            | Ty::Receiver(x)
            | Ty::Handle(x) => self.uncomparable_param_in(&x),
            Ty::Result(e, x) => self.uncomparable_param_in(&e).or_else(|| self.uncomparable_param_in(&x)),
            Ty::Named(_, args) => args.iter().find_map(|a| self.uncomparable_param_in(a)),
            _ => None,
        }
    }

    /// Whether a value of this type is a `Vec[T]`, under any `borrow`, `unique` or region wrapper (B-689).
    fn is_vec_value(&mut self, ty: &Ty) -> bool {
        let z = self.zonk(ty);
        let mut t = self.resolve(&z);
        loop {
            match t {
                Ty::Borrow(x) | Ty::Unique(x) | Ty::At(x, _) => t = self.resolve(&x),
                Ty::Vec(_) | Ty::Slice(_) => return true,
                _ => return false,
            }
        }
    }

    /// B-1891 (DECISIONS 21.4, R-DER-7): every consumer of untyped `Raw` input other than a move or `decode` is E1007;
    /// `==`, `!=` and orderings would create an oracle on untyped input.
    fn raw_compared(&mut self, l: &Ty, r: &Ty, line: usize, op: &str) -> bool {
        if self.names_raw(l) || self.names_raw(r) {
            self.err(
                line,
                Some("E1007"),
                format!("untyped `Raw` input is compared with `{}`; it may only be passed to `decode` (R-DER-7)", op),
            );
            return true;
        }
        false
    }

    /// Lane 342 (D3): `==`, `!=` and the orderings never take an operand that holds a `Classified` wrapper (an equality
    /// oracle on a secret); `cls_same_str` and `cls_same_int` are the explicit, listable form. True when it reported.
    fn wrapper_compared(&mut self, l: &Ty, r: &Ty, line: usize) -> bool {
        if self.holds_wrapper(l) || self.holds_wrapper(r) {
            let held = if self.holds_wrapper(l) { l.clone() } else { r.clone() };
            self.report_wrapper_site(&held, line, "==");
            return true;
        }
        self.wrapper_sites.push((l.clone(), line, "==".to_string()));
        self.wrapper_sites.push((r.clone(), line, "==".to_string()));
        false
    }

    /// Lane 342 (D3): a trace sink (`print`, `__unit`, `__bench`, `log`) of a value that holds a wrapper is E0406. A type that is
    /// still open here is checked again at the end of the function.
    fn wrapper_sink(&mut self, t: &Ty, line: usize, sink: &str) {
        if self.holds_wrapper(t) {
            self.report_wrapper_site(t, line, sink);
        } else {
            self.wrapper_sites.push((t.clone(), line, sink.to_string()));
        }
    }

    fn report_wrapper_site(&mut self, t: &Ty, line: usize, sink: &str) {
        let shown = self.show(t);
        if sink == "==" {
            self.err_help(
                line,
                "E1401",
                format!("`{}` holds a Classified wrapper, which cannot be compared with `==`, `!=` or an ordering (R-SND-6)", shown),
                "compare with `cls_same_str` or `cls_same_int` from std/classified.cm, which return only a Bool",
            );
        } else if sink == "disk_write" {
            self.err_help(
                line,
                "E1002",
                format!("`{}` holds a Classified wrapper, so it cannot be written to disk as it is (R-SND-6, R-DER-2)", shown),
                "write a masked form made with `cls_mask_full` or `cls_mask_last`, or a revealed value through `cls_reveal_str` or `cls_reveal_int`",
            );
        } else {
            let help = if sink == "__unit" {
                "show it masked with `cls_mask_full` or `cls_mask_last`; inside a `check`, bind the wrapper to a name with `let` first (a failing check reports the values of its operands, and a wrapper is never reported)"
            } else {
                "show it masked with `cls_mask_full` or `cls_mask_last` from std/classified.cm"
            };
            self.err_help(line, "E0406", format!("`{}` holds a Classified wrapper, so it cannot reach `{}` (R-SND-6)", shown, sink), help);
        }
    }

    /// The sites whose type was still open when they were checked (end of the function).
    fn recheck_wrapper_sites(&mut self) {
        let mut reported: HashSet<(usize, String)> = HashSet::new();
        for (t, line, sink) in std::mem::take(&mut self.wrapper_sites) {
            if self.holds_wrapper(&t) {
                if reported.insert((line, sink.clone())) {
                    self.report_wrapper_site(&t, line, &sink);
                }
            } else if self.ty_open(&t) {
                // Still open: a function checked later may close it (an inferred return type), so look again at the very end.
                self.late_wrapper_sites.push((t, line, sink));
            }
        }
    }

    /// Whether a type still has an unresolved variable anywhere in it.
    fn ty_open(&self, t: &Ty) -> bool {
        match self.zonk(t) {
            Ty::Var(_) => true,
            Ty::Named(_, args) => args.iter().any(|a| self.ty_open(a)),
            Ty::Result(e, x) => self.ty_open(&e) || self.ty_open(&x),
            Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::Channel(x) | Ty::Cell(x) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::At(x, _) => self.ty_open(&x),
            Ty::Fn { params, ret, .. } => params.iter().any(|p| self.ty_open(p)) || self.ty_open(&ret),
            _ => false,
        }
    }

    /// The last look, when every body of the program is checked (lane 342, B1).
    fn recheck_late_wrapper_sites(&mut self) {
        let mut reported: HashSet<(usize, String)> = HashSet::new();
        for (t, line, sink) in std::mem::take(&mut self.late_wrapper_sites) {
            if self.holds_wrapper(&t) && reported.insert((line, sink.clone())) {
                self.report_wrapper_site(&t, line, &sink);
            }
        }
    }

    /// Lane 514 (B-1752): a value that is, or holds, a `Vec` reaches the C text or equality helper at `print`, `eprint`, `log`,
    /// `disk_write`, `==` and `!=`, where C has none for a Vec. Reports E1401; a type that is still open is looked at again later.
    fn vec_sink(&mut self, ty: &Ty, line: usize, what: &str) {
        if !self.report_vec_hold(ty, line, what) && self.ty_open(ty) {
            self.vec_sites.push((ty.clone(), line, what.to_string()));
        }
    }

    /// True when it reported: the plain-Vec message of lane 324 for a Vec itself, the holder message for a value that holds one.
    fn report_vec_hold(&mut self, ty: &Ty, line: usize, what: &str) -> bool {
        if self.is_vec_value(ty) {
            self.vec_text_or_eq_err(what, line);
            return true;
        }
        let z = self.zonk(ty);
        let mut v = self.resolve(&z);
        while let Ty::Borrow(x) | Ty::Unique(x) | Ty::At(x, _) = v {
            v = self.resolve(&x);
        }
        let Some(site) = self.vec_site_in(&v, None, &mut HashSet::new()) else {
            return false;
        };
        let shown = self.show(&v);
        self.err_help(
            line,
            "E1401",
            format!("`{}` holds a `Vec` ({}), which cannot be {}: the C backend has no text form or equality for a Vec", shown, site, what),
            "print the length with vec_len, or compare the elements in a loop",
        );
        true
    }

    /// Where a value of this type holds a `Vec` (the model is `holds_wrapper_in`: `Named` arguments, the fields of a record, the
    /// payloads of an enum, `Option`, `Result`, `Cell`, `borrow`, `unique`, an arena region, and the implementors of a sealed `dyn`,
    /// with a seen-set against recursive types). `place` says where the type being looked at sits in its holder; a `Vec` with no
    /// holder (`place` is `None`) is the plain rule's, so it gives `None` here.
    fn vec_site_in(&self, t: &Ty, place: Option<&str>, seen: &mut HashSet<String>) -> Option<String> {
        match self.resolve(t) {
            Ty::Vec(_) | Ty::Slice(_) => place.map(str::to_string),
            Ty::Unique(x) | Ty::Borrow(x) | Ty::At(x, _) => self.vec_site_in(&x, place, seen),
            Ty::Option(x) => self.vec_site_in(&x, Some("the payload of `Some`"), seen),
            Ty::Cell(x) => self.vec_site_in(&x, Some("the content of a `Cell`"), seen),
            Ty::Result(e, x) => self.vec_site_in(&e, Some("the payload of `Err`"), seen).or_else(|| self.vec_site_in(&x, Some("the payload of `Ok`"), seen)),
            Ty::Named(n, args) => {
                for a in &args {
                    if let Some(s) = self.vec_site_in(a, Some(&format!("a type argument of `{}`", n)), seen) {
                        return Some(s);
                    }
                }
                if !seen.insert(n.clone()) {
                    return None;
                }
                // An enum is in `adts` too (its payloads as fields named by the variant), so the payload wording comes first.
                if let Some(vs) = self.variants.get(&n) {
                    for (vn, ps) in vs {
                        for p in ps {
                            if let Some(s) = self.vec_site_in(p, Some(&format!("the payload of `{}` of `{}`", vn, n)), seen) {
                                return Some(s);
                            }
                        }
                    }
                    return None;
                }
                if let Some(d) = self.adts.get(&n) {
                    for (f, ft) in &d.fields {
                        if let Some(s) = self.vec_site_in(ft, Some(&format!("field `{}` of `{}`", f, n)), seen) {
                            return Some(s);
                        }
                    }
                }
                None
            }
            Ty::Dyn(tr) => {
                let keys: Vec<String> = self.trait_impls.iter().filter(|(t, _)| *t == tr).map(|(_, k)| k.clone()).collect();
                keys.iter().find_map(|k| self.vec_site_in(&Ty::Named(k.clone(), Vec::new()), place, seen))
            }
            _ => None,
        }
    }

    /// The sites of `vec_sites` at the end of the function: reported now if their type became one that holds a Vec; kept for the
    /// very end if it is still open (an inferred return type of a function checked later).
    fn recheck_vec_sites(&mut self) {
        let mut reported: HashSet<(usize, String)> = HashSet::new();
        for (t, line, what) in std::mem::take(&mut self.vec_sites) {
            if reported.contains(&(line, what.clone())) {
                continue;
            }
            if self.report_vec_hold(&t, line, &what) {
                reported.insert((line, what));
            } else if self.ty_open(&t) {
                self.late_vec_sites.push((t, line, what));
            }
        }
    }

    fn broadcast_elem_ty(&self, t: &Ty) -> Option<Ty> {
        match self.resolve(t) {
            Ty::Unique(x) => self.broadcast_elem_ty(&x),
            Ty::Result(_, x) => self.broadcast_elem_ty(&x),
            Ty::Option(x) => self.broadcast_elem_ty(&x),
            Ty::Named(n, args)
                if self.is_syncx_builtin(&n)
                    && matches!(n.as_str(), "BroadcastPair" | "BroadcastTx" | "BroadcastRx")
                    && args.len() == 1 =>
            {
                Some(args[0].clone())
            }
            _ => None,
        }
    }

    /// Lane 550 (B-1853): the sites of `join_sites` at the end of the function: Send-checked now if their element type became known,
    /// kept for the very end if it is still open (an inferred return type of a function checked later).
    fn recheck_join_sites(&mut self) {
        for (t, line) in std::mem::take(&mut self.join_sites) {
            if self.ty_open(&t) {
                self.late_join_sites.push((t, line));
            } else {
                self.send_check(&t, line, "returned through join");
            }
        }
        for (t, line) in std::mem::take(&mut self.bcast_sites) {
            if self.ty_open(&t) {
                self.late_bcast_sites.push((t, line));
            } else {
                self.send_check(&t, line, "sent over Broadcast");
            }
        }
    }

    fn recheck_late_join_sites(&mut self) {
        for (t, line) in std::mem::take(&mut self.late_join_sites) {
            self.send_check(&t, line, "returned through join");
        }
        for (t, line) in std::mem::take(&mut self.late_bcast_sites) {
            self.send_check(&t, line, "sent over Broadcast");
        }
    }

    /// B-1955: recheck uses of bindings that were moved while their type was still open.
    fn recheck_open_move_uses(&mut self) {
        for (id, name, ty, moved_at, line) in std::mem::take(&mut self.open_move_uses) {
            if self.is_moved_ty(&ty) {
                self.report_use_after_move(id, &name, &ty, moved_at, line);
            } else if self.can_become_moved_ty(&ty) {
                self.late_open_move_uses.push((id, name, ty, moved_at, line));
            }
        }
    }

    fn recheck_late_open_move_uses(&mut self) {
        for (id, name, ty, moved_at, line) in std::mem::take(&mut self.late_open_move_uses) {
            if self.is_moved_ty(&ty) {
                self.report_use_after_move(id, &name, &ty, moved_at, line);
            }
        }
    }

    fn recheck_open_loop_moves(&mut self) {
        for (id, name, ty, loop_line, line) in std::mem::take(&mut self.open_loop_moves) {
            if self.is_moved_ty(&ty) {
                if self.e0114_reported.insert((id, line)) {
                    self.err(
                        line,
                        Some("E0114"),
                        format!("`{}` is moved inside a `while` loop and not assigned on every path to the next iteration (R-LOP-3)", name),
                    );
                    self.poison_e0118(id, loop_line);
                }
            } else if self.can_become_moved_ty(&ty) {
                self.late_open_loop_moves.push((id, name, ty, loop_line, line));
            }
        }
    }

    fn recheck_late_open_loop_moves(&mut self) {
        for (id, name, ty, loop_line, line) in std::mem::take(&mut self.late_open_loop_moves) {
            if self.is_moved_ty(&ty) && self.e0114_reported.insert((id, line)) {
                self.err(
                    line,
                    Some("E0114"),
                    format!("`{}` is moved inside a `while` loop and not assigned on every path to the next iteration (R-LOP-3)", name),
                );
                self.poison_e0118(id, loop_line);
            }
        }
    }

    fn recheck_late_vec_sites(&mut self) {
        let mut reported: HashSet<(usize, String)> = HashSet::new();
        for (t, line, what) in std::mem::take(&mut self.late_vec_sites) {
            if !reported.contains(&(line, what.clone())) && self.report_vec_hold(&t, line, &what) {
                reported.insert((line, what));
            }
        }
    }

    /// B-689 (D1): `print` and `==` of a `Vec` run in the interpreter and are unsupported in C, so both engines refuse them here.
    fn vec_text_or_eq_err(&mut self, what: &str, line: usize) {
        self.err_help(
            line,
            "E1401",
            format!("a `Vec` cannot be {}: the C backend has no text form or equality for a Vec", what),
            "print the length with vec_len, or compare the elements in a loop",
        );
    }

    /// The type under one `borrow` wrapper, or the type itself when it is not a borrow.
    fn strip_borrow(&mut self, ty: &Ty) -> Ty {
        match self.resolve(ty) {
            Ty::Borrow(x) => *x,
            _ => ty.clone(),
        }
    }

    /// Lane 458 (B-1128): `unique Bytes` as `Bytes`, for an operation that only reads (`==`, `!=`); every other type as it is.
    fn strip_unique_bytes(&mut self, ty: &Ty) -> Ty {
        if let Ty::Unique(x) = self.resolve(ty) {
            if matches!(self.resolve(&x), Ty::Named(n, a) if n == "Bytes" && a.is_empty()) {
                return *x;
            }
        }
        ty.clone()
    }

    /// Report a wrong argument count for a builtin; checks the arguments anyway.
    fn arity(&mut self, name: &str, args: &[Expr], want: usize, line: usize) -> bool {
        if args.len() == want {
            return true;
        }
        self.err_help(line, "E1403", format!("`{}` takes {} argument(s), found {}", name, want, args.len()), &format!("give `{}` exactly {} value(s)", name, want));
        for a in args {
            self.expr(a, false);
        }
        false
    }

    /// The Bytes builtins (R-BYT-1 to R-BYT-3). `None` when `name` is not one of them.
    fn bytes_call(&mut self, name: &str, args: &[Expr], line: usize) -> Option<V> {
        if name == "bytes_new_in" {
            return Some(self.bytes_new_in(args, line));
        }
        if name == "slice" {
            return Some(self.slice_call(args, line));
        }
        let (params, ret): (Vec<BArg>, Ty) = match name {
            "bytes_new" => (vec![BArg::Int], bytes_ty()),
            "bytes_with_cap" => (vec![BArg::Int], bytes_ty()),
            "bytes_cap" => (vec![BArg::Owned], Ty::Int),
            "bytes_clear" => (vec![BArg::Mut], Ty::Unit),
            "bytes_truncate" => (vec![BArg::Mut, BArg::Int], Ty::Unit),
            "bytes_push_be" => (vec![BArg::Mut, BArg::Int, BArg::Int], Ty::Unit),
            "bytes_push_copy" => (vec![BArg::Mut, BArg::Read, BArg::Int, BArg::Int], Ty::Unit),
            "bytes_from_str" => (vec![BArg::Str], bytes_ty()),
            "str_from_bytes" => (vec![BArg::Read], Ty::Result(Box::new(Ty::Named("IoError".to_string(), Vec::new())), Box::new(Ty::Str))),
            "path_from_bytes" => (vec![BArg::Read], Ty::Result(Box::new(Ty::Named("ConvertError".to_string(), Vec::new())), Box::new(Ty::Str))),
            "bytes_eq_str" => (vec![BArg::Read, BArg::Str], Ty::Bool),
            "bytes_len" => (vec![BArg::Read], Ty::Int),
            "bytes_get" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::U8)),
            "bytes_set" => (vec![BArg::Mut, BArg::Int, BArg::Num(Width::U8)], Ty::Unit),
            "bytes_copy" => (vec![BArg::Mut, BArg::Int, BArg::Read, BArg::Int, BArg::Int], Ty::Unit),
            "bytes_get_i16" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::I16)),
            "bytes_get_i32" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::I32)),
            "bytes_get_i64" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::I64)),
            "bytes_get_i8" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::I8)),
            "bytes_get_u16" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::U16)),
            "bytes_get_u32" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::U32)),
            "bytes_get_u64" => (vec![BArg::Read, BArg::Int], Ty::Width(Width::U64)),
            "bytes_put_i16" => (vec![BArg::Mut, BArg::Int, BArg::Num(Width::I16)], Ty::Unit),
            "bytes_put_i32" => (vec![BArg::Mut, BArg::Int, BArg::Num(Width::I32)], Ty::Unit),
            "bytes_put_i64" => (vec![BArg::Mut, BArg::Int, BArg::Num(Width::I64)], Ty::Unit),
            "bytes_eq" => (vec![BArg::Read, BArg::Int, BArg::Read, BArg::Int, BArg::Int], Ty::Bool),
            "crc32c" => (vec![BArg::Read, BArg::Int, BArg::Int], Ty::Width(Width::U32)),
            "crc32c_update" => (vec![BArg::Num(Width::U32), BArg::Read, BArg::Int, BArg::Int], Ty::Width(Width::U32)),
            "bytes_get_be" => (vec![BArg::Read, BArg::Int, BArg::Int], Ty::Int),
            "bytes_put_be" => (vec![BArg::Mut, BArg::Int, BArg::Int, BArg::Int], Ty::Unit),
            "widen" => (vec![BArg::Width], Ty::Int),
            "bytes_put_text_int" => (vec![BArg::Mut, BArg::Int, BArg::Int], Ty::Int),
            // The Float token of R-FLT-8: None for a bad token or a range outside the buffer.
            "bytes_parse_float" => (vec![BArg::Read, BArg::Int, BArg::Int], Ty::Option(Box::new(Ty::Float))),
            "wrapping_add" | "wrapping_sub" | "wrapping_mul" => (vec![BArg::Int, BArg::Int], Ty::Int),
            "bytes_hash64" => (vec![BArg::Read, BArg::Int, BArg::Int], Ty::Int),
            "str_hash64" => (vec![BArg::Str], Ty::Int),
            _ => return None,
        };
        if args.len() != params.len() {
            self.err_help(line, "E1403", format!("`{}` takes {} argument(s), found {}", name, params.len(), args.len()), &format!("give `{}` exactly {} value(s)", name, params.len()));
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        }
        self.field_read_clash(name, args, &params);
        let mut starts = Vec::with_capacity(args.len() + 1);
        let mut mutated = None;
        let vl_mark = self.view_lent.len();
        let mut lent: Vec<(usize, String)> = Vec::new();
        let mut lent_fields: Vec<(Option<usize>, String)> = Vec::new();
        let mut reported: Vec<usize> = Vec::new();
        for (i, (a, p)) in args.iter().zip(params.iter()).enumerate() {
            starts.push(self.reads.len());
            let from = self.changes.len();
            let errs_before = self.errs.len();
            // A read-only Bytes or mutable (`var`) Bytes buffer is lent to the builtin for the call (R-VAR-4).
            let lends = if matches!(p, BArg::Read | BArg::Mut) { self.lent_roots(a) } else { Vec::new() };
            let mut view: Vec<(usize, String)> = Vec::new();
            match p {
                BArg::Mut => {
                    if let Some(root) = self.bytes_buffer(a, name) {
                        if let Some(vty) = self.vars.iter().rev().find(|v| v.id == root).map(|v| v.ty.clone()) {
                            let is_slice = match self.resolve(&vty) {
                                Ty::Unique(x) => matches!(self.base(&x), Ty::Slice(_)),
                                _ => false,
                            };
                            if is_slice {
                                let plain = erase(&self.zonk(&vty));
                                self.unify_or_err(&plain, &bytes_ty(), a.line);
                            }
                        }
                        mutated = Some((i, root));
                    }
                }
                BArg::Owned => {
                    let v = self.expr(a, false);
                    let inner = match self.resolve(&v.ty) {
                        Ty::Borrow(x) => {
                            self.err_help(
                                a.line,
                                "E0113",
                                format!("`{}` takes an owned buffer; a borrow or slice has a length, not a capacity (R-BYT-10)", name),
                                "call `bytes_len` instead, or pass the owned name",
                            );
                            *x
                        }
                        other => other,
                    };
                    let inner = erase(&self.zonk(&inner));
                    self.unify_or_err(&inner, &bytes_ty(), a.line);
                }
                BArg::Read => {
                    let v = self.expr(a, false);
                    // Lane 466: a branch that yields a borrow still lends its roots next to a branch that yields a name.
                    view = self.view_lends(a, &v);
                    let inner = match self.resolve(&v.ty) {
                        Ty::Borrow(x) => *x,
                        other => other,
                    };
                    let inner = erase(&self.zonk(&inner));
                    let want = self.read_bytes_want(a, &inner);
                    self.unify_or_err(&inner, &want, a.line);
                }
                BArg::Int => {
                    let v = self.expr(a, false);
                    self.unify_or_err(&v.ty, &Ty::Int, a.line);
                }
                BArg::Float => {
                    let v = self.expr(a, false);
                    self.unify_or_err(&v.ty, &Ty::Float, a.line);
                }
                BArg::Str => {
                    let v = self.expr(a, false);
                    // Lane 458 (B-1052): a `borrow Str` is read as a Str (the builtin reads the characters during the call).
                    let t = self.strip_borrow(&v.ty);
                    self.unify_or_err(&t, &Ty::Str, a.line);
                }
                BArg::Num(w) => {
                    let v = self.expr(a, false);
                    self.unify_or_err(&v.ty, &Ty::Width(*w), a.line);
                }
                BArg::Width => {
                    let v = self.expr(a, false);
                    if !matches!(self.resolve(&v.ty), Ty::Width(_)) {
                        self.err(a.line, Some("E1401"), "a fixed-width integer is expected".to_string());
                    }
                }
                BArg::Host(kind) => {
                    let v = self.expr(a, false);
                    let inner = match self.resolve(&v.ty) {
                        Ty::Borrow(x) => *x,
                        other => other,
                    };
                    let inner = match self.resolve(&inner) {
                        Ty::Unique(x) => *x,
                        other => other,
                    };
                    self.unify_or_err(&inner, &Ty::Named(kind.to_string(), Vec::new()), a.line);
                }
            }
            self.lent_check(&mut lent, &mut reported, from, name, a.line);
            if self.errs.len() == errs_before {
                if let (Some((fid, field)), Some(exit)) = (lent_fields.first(), early_exit_in(a)) {
                    let msg = format!("`{}` in a later argument of `{}` may exit early while field read `{}` is lent (R-VAR-4)", exit, name, field);
                    let help = format!("evaluate the `{}` expression in a `let` before calling `{}`", exit, name);
                    if let Some(rid) = *fid {
                        self.emit_e0118(rid, a.line, Some(&help), msg);
                    } else {
                        self.err_help(a.line, "E0118", msg, &help);
                    }
                }
            }
            lent.extend(self.lent_kept(lends));
            self.note_view_lent(&view);
            if !view.is_empty() && field_path_root(a).is_some() {
                lent_fields.push((view.first().map(|(id, _)| *id), render_field_path(a)));
            }
            lent.extend(view);
        }
        // bytes_copy(dst, ..., src, ...): the destination is mutated and the source is read; one binding
        // cannot be both (R-BYT-3).
        let mut same = false;
        if name == "bytes_copy" {
            if let (ExprKind::Var(d), ExprKind::Var(s)) = (&args[0].kind, &args[2].kind) {
                if d == s {
                    same = true;
                    self.err(line, Some("E1409"), format!("`bytes_copy` takes `{}` as both destination and source (R-BYT-3)", d));
                }
            }
        }
        starts.push(self.reads.len());
        // The views an argument lent end with the call (lane 504): a later call does not inherit them.
        self.view_lent.truncate(vl_mark);
        if let (Some((m, root)), false) = (mutated, same) {
            let pure: Vec<bool> = args.iter().zip(params.iter()).map(|(a, p)| matches!(p, BArg::Int | BArg::Float | BArg::Num(_)) && pure_scalar_read(a, &self.sigs)).collect();
            if !reported.contains(&root) {
                self.alias_check(name, "changed", root, m, &starts, &pure, line);
            }
        }
        // The builtin changes its buffer when it runs, after every argument (lane 294).
        if let Some((_, root)) = mutated {
            self.changes.push((root, "changed"));
        }
        Some(self.mk(ret, BTreeSet::new()))
    }

    /// The text conversions (R-CNV-1, R-CNV-2): `parse_int(s)` and `int_str(n)`. `None` for other names.
    fn conv_call(&mut self, name: &str, args: &[Expr], line: usize) -> Option<V> {
        let (params, ret): (Vec<BArg>, Ty) = match name {
            "parse_int" => (
                vec![BArg::Str],
                Ty::Result(Box::new(Ty::Named("ConvertError".to_string(), Vec::new())), Box::new(Ty::Int)),
            ),
            "int_str" => (vec![BArg::Int], Ty::Str),
            // The length of a Str in bytes (UTF-8).
            "len" => (vec![BArg::Str], Ty::Int),
            // Number conversions are explicit: no `Int` becomes a `Float` or back by itself.
            "float" => (vec![BArg::Int], Ty::Float),
            "to_int" => (vec![BArg::Float], Ty::Int),
            "floor" | "ceil" | "round" => (vec![BArg::Float], Ty::Float),
            // The number text of R-FLT-6 and the Float math of R-FLT-7.
            "parse_float" => (
                vec![BArg::Str],
                Ty::Result(Box::new(Ty::Named("ConvertError".to_string(), Vec::new())), Box::new(Ty::Float)),
            ),
            "sqrt" | "abs" => (vec![BArg::Float], Ty::Float),
            "float_bits" => (vec![BArg::Float], Ty::Int),
            "float_from_bits" => (vec![BArg::Int], Ty::Float),
            _ => return None,
        };
        if args.len() != params.len() {
            self.err_help(line, "E1403", format!("`{}` takes {} argument(s), found {}", name, params.len(), args.len()), &format!("give `{}` exactly {} value(s)", name, params.len()));
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        }
        for (a, p) in args.iter().zip(params.iter()) {
            let v = self.expr(a, false);
            match p {
                BArg::Str => {
                    let t = self.strip_borrow(&v.ty);
                    self.unify_or_err(&t, &Ty::Str, a.line)
                }
                BArg::Float => self.unify_or_err(&v.ty, &Ty::Float, a.line),
                _ => self.unify_or_err(&v.ty, &Ty::Int, a.line),
            }
        }
        Some(self.mk(ret, BTreeSet::new()))
    }

    /// `slice(b, off, n)` (R-SLC-1): a read-only view of `[off, off+n)` of a Bytes root or another slice. It is a
    /// `borrow` whose roots and sources are the argument's, so an `alias_check` or a `root_check` on the root finds it
    /// (R-VAR-4, E0118), and it cannot be returned, stored or sent like any borrow (E0104, E0105, E0103).
    /// The element type of a `Vec[T]` (Vec stage A): `Ty::Vec` under a unique wrapper, or under a borrow of one. Any other
    /// type is a type error, and the element type is a fresh variable.
    fn vec_elem_of(&mut self, t: &Ty, line: usize) -> Ty {
        let mut inner = self.resolve(t);
        if let Ty::Borrow(x) = inner {
            inner = self.resolve(&x);
        }
        if let Ty::Unique(x) = inner {
            inner = self.resolve(&x);
        }
        if let Ty::At(x, _) = inner {
            inner = self.resolve(&x);
        }
        if let Ty::Vec(e) | Ty::Slice(e) = inner {
            return *e;
        }
        let e = self.fresh();
        self.unify_or_err(&inner, &Ty::Vec(Box::new(e.clone())), line);
        e
    }

    /// A `Vec` element type must be plain (Vec stage A): Int, Float, a fixed width, Bool, or a struct or enum built only
    /// from those; lane 452 (B-888) adds a `Str` as the element itself. Anything else (Bytes, a unique or arena value, a
    /// pointer, a type parameter, a struct holding a Str) is E0111 at the type.
    fn vec_elem_check(&mut self, e: &Ty, line: usize) {
        if !self.tparams_in_scope.is_empty() {
            if let Ty::Param(p) = self.resolve(e) {
                if self.tparams_in_scope.iter().any(|t| t == &p) {
                    return;
                }
            }
        }
        if !self.pod_elem(e) {
            let shown = self.show(e);
            self.err_help(
                line,
                "E0111",
                format!("`Vec[{}]`: a var or Vec element holds only Int, Float, fixed widths, Bool, Str, and structs or enums built from the scalars; `{}` is not plain (R-VAR-1)", shown, shown),
                "use a plain element type, and keep the other values in `let` bindings",
            );
        }
    }

    /// Lane 452 (D1): a `Str` is a Vec element itself, and nowhere deeper (`pod_in` is not widened): the C backend pins a Str at
    /// each store into the Vec, so no count of it is released while the Vec holds it.
    fn pod_elem(&self, t: &Ty) -> bool {
        matches!(self.base(t), Ty::Str) || self.pod_in(t, &mut Vec::new())
    }

    fn pod_in(&self, t: &Ty, path: &mut Vec<String>) -> bool {
        match self.resolve(t) {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Width(_) | Ty::Fn { .. } => true,
            Ty::At(x, _) => self.pod_in(&x, path),
            Ty::Named(n, args) => {
                if n == "Pair" && args.len() == 2 {
                    return self.pod_in(&args[0], path) && self.pod_in(&args[1], path);
                }
                if !args.is_empty() || path.contains(&n) || self.is_unique_name(&n) {
                    return false;
                }
                let Some(d) = self.adts.get(&n) else { return false };
                path.push(n.clone());
                let mut ok = d.fields.iter().all(|(_, ft)| self.pod_in(ft, path));
                if ok {
                    if let Some(vs) = self.variants.get(&n) {
                        ok = vs.iter().all(|(_, ps)| ps.iter().all(|p| self.pod_in(p, path)));
                    }
                }
                path.pop();
                ok
            }
            _ => false,
        }
    }

    /// `let v = []` or `var v = []` with no annotation (Vec stage A): the element type is not found from the value (E1415).
    fn open_vec_check(&mut self, t: &Ty, line: usize) {
        let open = match self.resolve(t) {
            Ty::Unique(x) => match self.base(&x) {
                // An integer literal's element is an integer-kinded variable, which defaults to Int: not open.
                Ty::Vec(e) => matches!(self.resolve(&e), Ty::Var(v) if !self.int_vars.contains(&v)),
                _ => false,
            },
            _ => false,
        };
        if open {
            self.err_help(line, "E1415", "a `Vec` with no element type: `[]` takes its element type from its binding or annotation".to_string(), "write the type, as `var v: Vec[Int] = []`");
        }
    }

    /// `[e1, e2, ...]` (Vec stage A): a fresh `Vec` of the elements, all of one type. `[]` takes its element type from
    /// the binding or annotation it is written in.
    fn vec_lit(&mut self, elems: &[Expr], line: usize) -> V {
        let elem = self.fresh();
        let mut vs = Vec::with_capacity(elems.len());
        for e in elems {
            vs.push((self.expr(e, true), e.line));
        }
        let raw_tys: Vec<Ty> = vs.iter().map(|(v, _)| v.ty.clone()).collect();
        let any_fn_once = vs.iter().any(|(v, _)| v.fn_once);
        let not_send = vs.iter().find_map(|(v, _)| v.fn_not_send.clone());
        let joined = self.join_regions(&raw_tys);
        for ((mut v, l), jt) in vs.into_iter().zip(joined) {
            v.ty = jt;
            self.coerce_v(&v, &elem, l);
        }
        let el = self.resolve(&elem);
        if self.is_iter_ty(&el) {
            self.err_e1417(line);
        } else if matches!(el, Ty::Fn { .. }) && any_fn_once {
            self.err(
                line,
                Some("E0111"),
                "`Vec` cannot hold a once-closure that captures a `unique` value (R-VAR-1)".to_string(),
            );
        } else if !matches!(el, Ty::Var(_)) {
            self.vec_elem_check(&el, line);
        }
        let mut out = self.mk(vec_ty(elem), BTreeSet::new());
        out.fn_not_send = not_send;
        out
    }

    /// `v[i]` (Vec stage A): the element at `i`, copied out. The index is an Int; a miss is a run-time error (E1410).
    fn index_read(&mut self, base: &Expr, index: &Expr, line: usize) -> V {
        // Lane 587 (B-1928, DECISIONS 117.587 D1): the ids already moved before a base that is not a place is checked; a root that this
        // base's own evaluation moved (an id in `moved` now and not here) does not stop it from being a temporary (`note_temp_base`).
        let pre = if is_place(base) { None } else { Some(self.move_log.len()) };
        let b = match &base.kind {
            ExprKind::Var(n) => self.var_use(n, false, line),
            _ => self.expr(base, false),
        };
        self.note_temp_base(base, &b, pre);
        let elem = self.vec_elem_of(&b.ty, line);
        // Lane 896 (B-1869): a view base is lent for the index operand, as an earlier argument of a call is lent for a later one, so a
        // `set` written in the operand (or in a call that the operand makes) is E0118 (`lent_check`).
        let vl_mark = self.view_lent.len();
        let mut lent = self.index_lends(base, &b);
        let mut reported: Vec<usize> = Vec::new();
        self.note_view_lent(&lent);
        let from = self.changes.len();
        let i = self.expr(index, false);
        self.lent_check(&mut lent, &mut reported, from, "[]", index.line);
        self.view_lent.truncate(vl_mark);
        self.unify_or_err(&i.ty, &Ty::Int, index.line);
        self.mk(elem, BTreeSet::new())
    }

    /// The roots that an index base lends for its operand (lane 896, B-1869): a view made in place (`s.v.get()`, a call or method that
    /// returns a borrow) by `view_lends`, and a `let` or parameter view named by its binding, whose roots are the roots of its source.
    fn index_lends(&self, base: &Expr, b: &V) -> Vec<(usize, String)> {
        if !matches!(base.kind, ExprKind::Var(_)) {
            return self.view_lends(base, b);
        }
        if !matches!(self.resolve(&b.ty), Ty::Borrow(_)) {
            // Lane 902 (B-2187): an owned name read as an index base is lent for the operand, as a bare-name argument is for a later one.
            let ExprKind::Var(n) = &base.kind else { return Vec::new() };
            return self.vars.iter().rev().find(|x| &x.name == n).filter(|x| !self.moved.contains_key(&x.id)).map(|x| (x.id, x.name.clone())).into_iter().collect();
        }
        b.roots.iter().filter_map(|id| self.vars.iter().rev().find(|x| x.id == *id && !self.moved.contains_key(&x.id)).map(|x| (x.id, x.name.clone()))).collect()
    }

    /// `v[i] = e;`, `v[i].f = e;`, `s.slots[i] = e;`, and `s.a.slots[i].f = e;` (Vec stage A, B-992): a write to an
    /// element of the Vec at `base.vec_path`. The write changes the root, so it needs a `var` or a unique parameter, and
    /// R-VAR-4 applies to it as to a Bytes write (E0118 at a live borrow).
    fn index_assign(&mut self, base: &str, vec_path: &[String], index: &Expr, path: &[String], value: &Expr, line: usize) {
        let target = self.var_use(base, false, line);
        let i = self.expr(index, false);
        self.unify_or_err(&i.ty, &Ty::Int, index.line);
        let v = self.expr(value, true);
        // A var, a var parameter, or a unique parameter: the same buffers a Bytes mutator may change (bytes_buffer).
        let (can_mut, var_root, is_read, id) = match self.vars.iter().rev().find(|b| b.name == base) {
            Some(b) => (b.is_var || b.is_varparam || !b.is_let, b.is_var || b.is_varparam, b.read, Some(b.id)),
            None => (false, false, false, None),
        };
        if let Some(vid) = id {
            if can_mut && !is_read {
                self.note_outer_mutation(vid, line);
            }
        }
        let t = self.resolve(&target.ty);
        let shown = if vec_path.is_empty() {
            format!("{}[..]", base)
        } else {
            format!("{}.{}[..]", base, vec_path.join("."))
        };
        if matches!(t, Ty::Borrow(_)) || is_read {
            self.err_help(line, "E0101", format!("assignment to `{}` through a borrow: a borrow is read-only (R-OWN-1)", shown), "write through the owned Vec, as a var");
            return;
        }
        if !can_mut {
            self.err_help(line, "E0101", format!("assignment to `{}` through an immutable value: `{}` is not a var (R-VAR-2)", shown, base), &format!("make `{}` a `var`", base));
            return;
        }
        let vec_ty = if vec_path.is_empty() {
            t
        } else {
            let holder = match &t {
                Ty::Unique(x) | Ty::Borrow(x) => self.leaf(x).1,
                other => self.leaf(other).1,
            };
            let arena_root = match &t {
                Ty::Unique(x) if !var_root && self.struct_name(x).is_some() => holder,
                _ => None,
            };
            if let Some(r) = arena_root {
                self.err(
                    line,
                    Some("E0101"),
                    format!("assignment to `{}` through an immutable value: `{}` is a value of arena `{}`; a field of an arena value changes only through a `Cell` (R-REG-5)", shown, base, self.arena_name(r)),
                );
                return;
            }
            let start = match t {
                Ty::Unique(x) => self.struct_name(&x),
                x if var_root => self.struct_name(&x),
                _ => None,
            };
            let Some(mut owner) = start else {
                self.err(
                    line,
                    Some("E0101"),
                    format!("assignment to `{}` through an immutable value: the value is counted (shared) or not a struct (R-OWN-1)", shown),
                );
                return;
            };
            let mut field_ty = None;
            for (idx, f) in vec_path.iter().enumerate() {
                let found = self.adts.get(&owner).and_then(|d| d.fields.iter().find(|(k, _)| k == f).map(|(_, ft)| ft.clone()));
                let ft = match found {
                    Some(ft) => {
                        self.type_use(line, &owner, "a write of field", &format!("`{}`", f));
                        ft
                    }
                    None => {
                        self.err(line, Some("E1402"), format!("struct `{}` has no field `{}`", owner, f));
                        return;
                    }
                };
                if idx + 1 == vec_path.len() {
                    field_ty = Some(ft);
                    break;
                }
                let next = match self.resolve(&ft) {
                    Ty::Unique(x) => self.struct_name(&x),
                    x if var_root => self.struct_name(&x).filter(|m| !self.struct_reaches(m, m)),
                    _ => None,
                };
                match next {
                    Some(m) => owner = m,
                    None => {
                        self.err(
                            line,
                            Some("E0101"),
                            format!("assignment to `{}` through an immutable value: field `{}` is counted (shared) or not a struct, so a write through it changes every sharer (R-OWN-1)", shown, f),
                        );
                        return;
                    }
                }
            }
            self.resolve(&field_ty.expect("non-empty vec_path sets field_ty"))
        };
        let elem = self.vec_elem_of(&vec_ty, line);
        let mut dest = elem.clone();
        for f in path {
            let owner = match self.struct_name(&dest) {
                Some(o) => o,
                None => {
                    self.err(line, Some("E0101"), format!("assignment to `{}[..].{}`: the element is not a struct", base, f));
                    return;
                }
            };
            let found = self.adts.get(&owner).and_then(|d| d.fields.iter().find(|(k, _)| k == f).map(|(_, ft)| ft.clone()));
            match found {
                Some(ft) => {
                    self.type_use(line, &owner, "a write of field", &format!("`{}`", f));
                    dest = ft
                }
                None => {
                    self.err(line, Some("E1402"), format!("struct `{}` has no field `{}`", owner, f));
                    return;
                }
            }
        }
        let vz = self.zonk(&v.ty);
        if path.is_empty() {
            if self.regions_in(&vz).is_empty() {
                let mut plain = v.clone();
                plain.ty = vz;
                self.coerce_v(&plain, &erase(&dest), line);
            } else if self.check_region_fit(&vz, &dest, line, Some(base), false) {
                if vars_in(&dest).is_empty() {
                    let mut plain = v.clone();
                    plain.ty = erase(&vz);
                    self.coerce_v(&plain, &erase(&dest), line);
                } else {
                    let mut widened = v.clone();
                    widened.ty = self.widen_to(&vz, &dest);
                    self.coerce_v(&widened, &dest, line);
                }
            }
        } else {
            let holder = self.arena_in(&elem);
            if let Some(r) = self.regions_in(&vz).into_iter().rev().find(|r| !self.sees(holder, *r)) {
                self.report_region_escape(r, line, Some(base), false);
            } else {
                let mut plain = v.clone();
                plain.ty = erase(&vz);
                self.coerce_v(&plain, &erase(&dest), line);
            }
        }
        if let Some(id) = id {
            self.root_check(id, "assigned", line);
            self.changes.push((id, "assigned"));
        }
    }

    /// The `Vec` buffer a mutating `vec_*` builtin changes in place (B-992): a bare `var` / `unique` parameter name
    /// or a field path `s.slots` / `s.a.slots` into a `var` / `unique` record. Returns `(root_id, vec_field_ty)`.
    fn vec_mut_buffer(&mut self, a: &Expr, name: &str) -> Option<(usize, Ty)> {
        let Some((base, vec_path)) = crate::parser::field_path(a) else {
            self.expr(a, false);
            self.err(
                a.line,
                Some("E0113"),
                format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
            );
            return None;
        };
        if vec_path.is_empty() {
            let id = self.bytes_buffer(a, name)?;
            let t = self.vars.iter().rev().find(|b| b.id == id).map(|b| b.ty.clone()).unwrap_or(Ty::Unit);
            return Some((id, t));
        }
        let found = self.vars.iter().rposition(|v| v.name == base);
        let target = if found.is_some() {
            self.var_use(&base, false, a.line)
        } else {
            self.expr(a, false)
        };
        let Some(i) = found else {
            self.err(
                a.line,
                Some("E0113"),
                format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
            );
            return None;
        };
        let v = &self.vars[i];
        let id = v.id;
        let v_name = v.name.clone();
        let v_read = v.read;
        let v_is_let = v.is_let;
        let var_root = v.is_var || v.is_varparam;
        let resolved_root = self.resolve(&target.ty);
        let arena_root = match &resolved_root {
            Ty::Unique(x) if !var_root && self.struct_name(x).is_some() => self.leaf(x).1,
            _ => None,
        };
        if v_read {
            self.err_help(a.line, "E0113", format!("`{v_name}` is read-only; write `var {v_name}`"), &format!("write `var {v_name}`"));
            return None;
        }
        if matches!(resolved_root, Ty::Borrow(_)) {
            self.err(
                a.line,
                Some("E0113"),
                format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
            );
            return None;
        }
        if (!var_root && v_is_let) || arena_root.is_some() {
            self.err_help(
                a.line,
                "E0113",
                format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
                &format!("write `var {v_name}` where the buffer is made"),
            );
            return None;
        }
        let start = match resolved_root {
            Ty::Unique(x) => self.struct_name(&x),
            t if var_root => self.struct_name(&t),
            _ => None,
        };
        let Some(mut owner) = start else {
            self.err(
                a.line,
                Some("E0113"),
                format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
            );
            return None;
        };
        for (idx, f) in vec_path.iter().enumerate() {
            let found_ft = self.adts.get(&owner).and_then(|d| d.fields.iter().find(|(k, _)| k == f).map(|(_, t)| t.clone()));
            let Some(ft) = found_ft else {
                self.err(a.line, Some("E1402"), format!("struct `{}` has no field `{}`", owner, f));
                return None;
            };
            self.type_use(a.line, &owner, "a write of field", &format!("`{}`", f));
            if idx + 1 == vec_path.len() {
                if !self.is_bytes_owned(&ft) {
                    self.err(
                        a.line,
                        Some("E0113"),
                        format!("`{}` changes its buffer in place, so the buffer must be a `Vec` (R-BYT-1)", name),
                    );
                    return None;
                }
                self.note_outer_mutation(id, a.line);
                return Some((id, ft));
            }
            let next = match self.resolve(&ft) {
                Ty::Unique(x) => self.struct_name(&x),
                t if var_root => self.struct_name(&t).filter(|m| !self.struct_reaches(m, m)),
                _ => None,
            };
            match next {
                Some(m) => owner = m,
                None => {
                    self.err(
                        a.line,
                        Some("E0113"),
                        format!("`{}` changes its buffer in place through an immutable field `{}`", name, f),
                    );
                    return None;
                }
            }
        }
        None
    }

    /// The `Vec` builtins (Vec stage A). `vec_new`, `vec_fill` and `vec_len` make or read a Vec; `vec_push`, `vec_pop`,
    /// `vec_swap` and `vec_clear` change the Vec named by their first argument in place, as a Bytes mutator does (R-VAR-4).
    fn vec_call(&mut self, name: &str, args: &[Expr], line: usize) -> Option<V> {
        let want = match name {
            "vec_new" => 0,
            "vec_fill" | "vec_push" => 2,
            "vec_len" | "vec_pop" | "vec_clear" => 1,
            "vec_swap" => 3,
            _ => return None,
        };
        if !self.arity(name, args, want, line) {
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        }
        match name {
            "vec_new" => {
                let e = self.fresh();
                Some(self.mk(vec_ty(e), BTreeSet::new()))
            }
            "vec_fill" => {
                let n = self.expr(&args[0], false);
                self.unify_or_err(&n.ty, &Ty::Int, args[0].line);
                let x = self.expr(&args[1], true);
                let el = self.resolve(&x.ty);
                if !matches!(el, Ty::Var(_)) {
                    self.vec_elem_check(&el, line);
                }
                Some(self.mk(vec_ty(x.ty), BTreeSet::new()))
            }
            "vec_len" => {
                let v = self.expr(&args[0], false);
                self.vec_elem_of(&v.ty, line);
                Some(self.mk(Ty::Int, BTreeSet::new()))
            }
            _ => {
                if matches!(name, "vec_push" | "vec_pop" | "vec_clear") {
                    let slice_elem = if let ExprKind::Var(vn) = &args[0].kind {
                        self.vars.iter().rev().find(|v| &v.name == vn).and_then(|v| {
                            let mut t = self.resolve(&v.ty);
                            loop {
                                match t {
                                    Ty::Borrow(x) | Ty::Unique(x) | Ty::At(x, _) => t = self.resolve(&x),
                                    Ty::Slice(e) => return Some(*e),
                                    _ => return None,
                                }
                            }
                        })
                    } else {
                        None
                    };
                    if let Some(elem) = slice_elem {
                        for a in args {
                            self.expr(a, false);
                        }
                        self.err_help(
                            args[0].line,
                            "E0113",
                            format!("`{}` changes length/capacity and cannot be called on `Slice`", name),
                            "mutate elements in place with `s[i] = val` or `vec_swap(s, i, j)`, or use a `var Vec[T]`",
                        );
                        let ret = if name == "vec_pop" { Ty::Option(Box::new(elem)) } else { Ty::Unit };
                        return Some(self.mk(ret, BTreeSet::new()));
                    }
                }
                let mut starts = Vec::with_capacity(args.len() + 1);
                let mut pure = vec![false];
                starts.push(self.reads.len());
                let buf = self.vec_mut_buffer(&args[0], name);
                if matches!(name, "vec_push" | "vec_pop" | "vec_clear")
                    && buf.as_ref().is_some_and(|(_, t)| match self.resolve(t) {
                        Ty::Unique(x) => matches!(self.base(&x), Ty::Slice(_)),
                        _ => false,
                    })
                {
                    self.err_help(
                        args[0].line,
                        "E0113",
                        format!("`{}` changes length/capacity and cannot be called on `Slice`", name),
                        "mutate elements in place with `s[i] = val` or `vec_swap(s, i, j)`, or use a `var Vec[T]`",
                    );
                }
                let root = buf.as_ref().map(|(id, _)| *id);
                let mut lent: Vec<(usize, String)> = match root {
                    Some(id) => {
                        if matches!(args[0].kind, ExprKind::Field { .. }) {
                            self.vars
                                .iter()
                                .rev()
                                .find(|v| v.id == id && !self.moved.contains_key(&v.id) && !matches!(self.resolve(&v.ty), Ty::Borrow(_)) && self.holds_unique(&v.ty))
                                .map(|v| vec![(v.id, v.name.clone())])
                                .unwrap_or_default()
                        } else {
                            self.lent_roots(&args[0])
                        }
                    }
                    None => Vec::new(),
                };
                let mut reported: Vec<usize> = Vec::new();
                let elem = match buf {
                    Some((_, t)) => self.vec_elem_of(&t, line),
                    None => self.fresh(),
                };
                for a in &args[1..] {
                    starts.push(self.reads.len());
                    let from = self.changes.len();
                    match name {
                        "vec_push" => {
                            let x = self.expr(a, true);
                            let xz = self.zonk(&x.ty);
                            let ez = self.zonk(&elem);
                            let target = crate::parser::field_path(&args[0]).map(|(n, _)| n);
                            if self.regions_in(&xz).is_empty() {
                                let mut plain = x.clone();
                                plain.ty = xz;
                                self.coerce_v(&plain, &erase(&ez), a.line);
                            } else if self.check_region_fit(&xz, &ez, a.line, target.as_deref(), false) {
                                if vars_in(&ez).is_empty() {
                                    let mut plain = x.clone();
                                    plain.ty = erase(&xz);
                                    self.coerce_v(&plain, &erase(&ez), a.line);
                                } else {
                                    let mut widened = x.clone();
                                    widened.ty = self.widen_to(&xz, &ez);
                                    self.coerce_v(&widened, &ez, a.line);
                                }
                            }
                        }
                        _ => {
                            let x = self.expr(a, false);
                            self.unify_or_err(&x.ty, &Ty::Int, a.line);
                        }
                    }
                    self.lent_check(&mut lent, &mut reported, from, name, a.line);
                    pure.push(pure_scalar_read(a, &self.sigs));
                }
                starts.push(self.reads.len());
                if let Some(id) = root {
                    if !reported.contains(&id) {
                        self.alias_check(name, "changed", id, 0, &starts, &pure, line);
                    }
                    self.changes.push((id, "changed"));
                }
                let ret = match name {
                    "vec_pop" => Ty::Option(Box::new(elem)),
                    _ => Ty::Unit,
                };
                Some(self.mk(ret, BTreeSet::new()))
            }
        }
    }

    /// The help of a `slice` of the field path `var.path`: one destructuring per level, with `..` where the struct has
    /// more fields so that it compiles (B-814), then the slice of the last name.
    fn field_path_help(&self, var: &str, path: &[String], owner: Option<Ty>) -> String {
        let named = |t: &Ty| -> Option<String> {
            let t = match self.resolve(t) {
                Ty::Unique(x) | Ty::Borrow(x) => self.resolve(&x),
                other => other,
            };
            let t = match t {
                Ty::Unique(x) => self.resolve(&x),
                other => other,
            };
            match self.base(&t) {
                Ty::Named(n, _) => Some(n),
                _ => None,
            }
        };
        let mut cur_ty = owner;
        let mut cur = var.to_string();
        let mut lets: Vec<String> = Vec::new();
        for seg in path {
            let tname = cur_ty.as_ref().and_then(|t| named(t));
            let next = tname.as_ref().and_then(|n| self.adts.get(n)).and_then(|d| d.fields.iter().find(|(f, _)| f == seg).map(|(_, t)| t.clone()));
            // `..` only where the struct has other fields: all fields bound is a complete pattern (E1403 otherwise).
            let single = tname.as_ref().and_then(|n| self.adts.get(n)).is_some_and(|d| d.fields.len() == 1);
            let rest = if single { "" } else { ", .." };
            lets.push(format!("let {} {{ {}{} }} = {};", tname.unwrap_or_else(|| "T".to_string()), seg, rest, cur));
            cur_ty = next;
            cur = seg.clone();
        }
        let last = path.last().map(String::as_str).unwrap_or("");
        if lets.len() == 1 {
            format!("bind the field first, as `{}`, then slice `{}`", lets[0], last)
        } else {
            format!("bind each level first, as `{}`, then slice `{}`", lets.join(" "), last)
        }
    }

    fn slice_call(&mut self, args: &[Expr], line: usize) -> V {
        if !self.arity("slice", args, 3, line) {
            return self.fresh_v();
        }
        let mut lent: Vec<(usize, String)> = self.lent_roots(&args[0]);
        let mut reported: Vec<usize> = Vec::new();
        let vl_mark = self.view_lent.len();
        let b = self.expr(&args[0], false);
        // Lane 565 (B-1969, D1): a view as the buffer (a call or method whose value is a borrow, a nested `slice`, or a block, `if`
        // or `match` that yields one) lends its roots for the whole call, as the argument loops of `call`, `bytes_call` and
        // `host_call` lend them: found once the argument is checked, held before the first later argument's `lent_check`.
        let view = self.view_lends(&args[0], &b);
        self.note_view_lent(&view);
        lent.extend(view);
        let inner = match self.resolve(&b.ty) {
            Ty::Borrow(x) => *x,
            other => other,
        };
        // A slice of a Vec borrows it too (Vec stage A): the borrow freezes its root (R-SLC-2).
        let is_vec = match self.resolve(&inner) {
            Ty::Unique(x) => matches!(self.base(&x), Ty::Vec(_)),
            _ => false,
        };
        // A slice of a buffer of region `r` is a borrow in `r` (R-REG-1, R-SLC-1).
        let kind = if is_vec {
            inner
        } else {
            let plain = erase(&self.zonk(&inner));
            // Lane 165 (B-461, V3): a field read of a Bytes is a borrow of its owner, not a named buffer. Slicing a field
            // path is not supported; say that, not "type mismatch" (E1401 reused, 106.150 W1).
            let field = crate::parser::field_path(&args[0]).filter(|(_, p)| b.from_field && !p.is_empty());
            match field {
                Some((var, path)) if matches!(self.resolve(&plain), Ty::Named(n, _) if n == "Bytes") => {
                    let kept = self.vars.iter().rev().find(|v| v.name == var).map(|v| (v.ty.clone(), v.is_varparam));
                    // A borrow or a `var` parameter cannot be destructured (E0106, E0103): the field goes to a helper instead.
                    let var_param = kept.as_ref().is_some_and(|(_, vp)| *vp);
                    let borrowed = kept.as_ref().is_some_and(|(t, _)| matches!(self.resolve(t), Ty::Borrow(_)));
                    let help = if var_param || borrowed {
                        format!(
                            "`{}` is {}, which cannot be destructured: pass `{}.{}` to a function that takes `borrow Bytes` and slice it there",
                            var,
                            if var_param { "a `var` parameter" } else { "a borrow" },
                            var,
                            path.join(".")
                        )
                    } else {
                        self.field_path_help(&var, &path, kept.map(|(t, _)| t))
                    };
                    self.err_help(
                        args[0].line,
                        "E1401",
                        format!("`slice` of the field path `{}.{}`: a slice borrows from a named buffer, not from a field (R-SLC-1)", var, path.join(".")),
                        &help,
                    )
                }
                _ => {
                    self.unify_or_err(&plain, &bytes_ty(), args[0].line);
                }
            }
            match self.arena_in(&inner) {
                Some(r) => self.put_region(&bytes_ty(), r, false),
                None => bytes_ty(),
            }
        };
        for a in &args[1..] {
            let from = self.changes.len();
            let v = self.expr(a, false);
            self.unify_or_err(&v.ty, &Ty::Int, a.line);
            self.lent_check(&mut lent, &mut reported, from, "slice", a.line);
        }
        // The views the buffer lent end with the call (lane 504): a later call does not inherit them.
        self.view_lent.truncate(vl_mark);
        // A block, `if` or call that yields an owned buffer is a temporary of the statement too (lane 126, V4).
        let temp_value = !is_place(&args[0]) && self.is_bytes_owned(&b.ty);
        if (b.roots.is_empty() || temp_value) && !matches!(self.resolve(&b.ty), Ty::Borrow(_)) {
            self.err_help(
                line,
                "E0104",
                "`slice` needs a named buffer to borrow from, not a temporary (R-SLC-1)".to_string(),
                "bind the buffer with `let` or `var` first",
            );
        }
        let mut out = self.mk(Ty::Borrow(Box::new(kind)), b.srcs.clone());
        out.roots = b.roots.clone();
        out
    }

    /// `bytes_new_in(a, n)` (R-REG-1, R-REG-6): a Bytes buffer of `n` bytes in arena `a`. Its region is `a`, so
    /// it may not escape `a` (R-REG-2), as an arena struct may not.
    fn bytes_new_in(&mut self, args: &[Expr], line: usize) -> V {
        if args.len() != 2 {
            self.err(line, Some("E1403"), format!("`bytes_new_in` takes 2 argument(s), found {}", args.len()));
            for a in args {
                self.expr(a, false);
            }
            return self.fresh_v();
        }
        let region = match &args[0].kind {
            ExprKind::Var(r) => r.clone(),
            _ => {
                self.err(args[0].line, Some("E0201"), "`bytes_new_in` takes an arena name as its first argument (R-REG-1)".to_string());
                self.expr(&args[1], false);
                return self.fresh_v();
            }
        };
        let rid = self.arena_or_closed(&region, line);
        let v = self.expr(&args[1], false);
        self.unify_or_err(&v.ty, &Ty::Int, args[1].line);
        // R-REG-9: a buffer of type `Bytes@a`.
        let t = self.put_region(&bytes_ty(), rid, false);
        self.mk(t, BTreeSet::new())
    }

    /// The host I/O builtins (R-IO-1 to R-IO-5): their argument types, their results and the buffers they change.
    fn host_call(&mut self, name: &str, args: &[Expr], line: usize) -> Option<V> {
        if !crate::checker::is_host_builtin(name) {
            return None;
        }
        let io = || Ty::Named("IoError".to_string(), Vec::new());
        let host = |k: &str| Ty::Unique(Box::new(Ty::Named(k.to_string(), Vec::new())));
        let res = |t: Ty| Ty::Result(Box::new(io()), Box::new(t));
        let (params, ret): (Vec<BArg>, Ty) = match name {
            "file_open" | "file_open_append" | "file_create" | "file_open_read" => (vec![BArg::Str], res(host("File"))),
            "file_append" => (vec![BArg::Host("File"), BArg::Read, BArg::Int, BArg::Int], res(Ty::Int)),
            "file_sync" => (vec![BArg::Host("File")], res(Ty::Unit)),
            "file_read_at" => (vec![BArg::Host("File"), BArg::Int, BArg::Mut, BArg::Int, BArg::Int], res(Ty::Int)),
            "file_size" => (vec![BArg::Host("File")], res(Ty::Int)),
            "file_truncate" => (vec![BArg::Host("File"), BArg::Int], res(Ty::Unit)),
            "dir_create" | "dir_sync" | "file_unlink" => (vec![BArg::Str], res(Ty::Unit)),
            "dir_list" => (vec![BArg::Str], res(bytes_ty())),
            "file_mtime" => (vec![BArg::Str], res(Ty::Int)),
            // Lane 075: the lock is a File (the held resource of AD5); rename and replace give Unit.
            "dir_lock" => (vec![BArg::Str], res(host("File"))),
            "file_rename" => (vec![BArg::Str, BArg::Str], res(Ty::Unit)),
            "file_replace" => (vec![BArg::Str, BArg::Read, BArg::Int, BArg::Int], res(Ty::Unit)),
            "tcp_listen" => (vec![BArg::Int], res(host("Listener"))),
            "tcp_listen_at" => (vec![BArg::Str, BArg::Int], res(host("Listener"))),
            "tcp_accept" => (vec![BArg::Host("Listener")], res(host("Conn"))),
            "tcp_connect" => (vec![BArg::Int], res(host("Conn"))),
            "tcp_connect_to" => (vec![BArg::Str, BArg::Int], res(host("Conn"))),
            // Lane 372 (B-1046, B-1001): the peer address of a Conn and the bound port of a Listener, both Int.
            "tcp_peer_ip4" => (vec![BArg::Host("Conn")], res(Ty::Int)),
            "tcp_listener_port" => (vec![BArg::Host("Listener")], res(Ty::Int)),
            "tcp_read" => (vec![BArg::Host("Conn"), BArg::Mut, BArg::Int, BArg::Int], res(Ty::Int)),
            "stdin_read" => (vec![BArg::Mut, BArg::Int, BArg::Int], res(Ty::Int)),
            "tcp_write" => (vec![BArg::Host("Conn"), BArg::Read, BArg::Int, BArg::Int], res(Ty::Int)),
            "tcp_sendfile" => (vec![BArg::Host("Conn"), BArg::Host("File"), BArg::Int, BArg::Int], res(Ty::Int)),
            "arg" => (vec![BArg::Int], Ty::Str),
            "exit" => (vec![BArg::Int], Ty::Never),
            "net_deadline" => (vec![BArg::Int], Ty::Unit),
            "test_clock_advance" => (vec![BArg::Int], Ty::Unit),
            _ => return None,
        };
        if name == "file_open" {
            // Decision 67.3: `file_open` is an alias of `file_open_append`, which creates a missing file.
            self.notes.push(format!(
                "note: line {}: `file_open` creates a missing file; use `file_open_read` to open an existing one (R-IO-1)",
                line
            ));
        }
        if args.len() != params.len() {
            self.err_help(line, "E1403", format!("`{}` takes {} argument(s), found {}", name, params.len(), args.len()), &format!("give `{}` exactly {} value(s)", name, params.len()));
            for a in args {
                self.expr(a, false);
            }
            return Some(self.fresh_v());
        }
        self.field_read_clash(name, args, &params);
        let mut starts = Vec::with_capacity(args.len() + 1);
        let mut mutated = None;
        let vl_mark = self.view_lent.len();
        let mut lent: Vec<(usize, String)> = Vec::new();
        let mut lent_fields: Vec<(Option<usize>, String)> = Vec::new();
        let mut reported: Vec<usize> = Vec::new();
        for (i, (a, p)) in args.iter().zip(params.iter()).enumerate() {
            starts.push(self.reads.len());
            let from = self.changes.len();
            let errs_before = self.errs.len();
            // Lane 446 (B-907), B-1325: the handle or mutable buffer of a host call is lent for the call as a read buffer is, so a later argument that closes or reassigns it is E0118.
            let lends = if matches!(p, BArg::Read | BArg::Host(_) | BArg::Mut) { self.lent_roots(a) } else { Vec::new() };
            let mut view: Vec<(usize, String)> = Vec::new();
            match p {
                // A buffer that the call fills in place (R-BYT-1): a var or a unique parameter.
                BArg::Mut => {
                    if let Some(root) = self.bytes_buffer(a, name) {
                        if let Some(vty) = self.vars.iter().rev().find(|v| v.id == root).map(|v| v.ty.clone()) {
                            let is_slice = match self.resolve(&vty) {
                                Ty::Unique(x) => matches!(self.base(&x), Ty::Slice(_)),
                                _ => false,
                            };
                            if is_slice {
                                let plain = erase(&self.zonk(&vty));
                                self.unify_or_err(&plain, &bytes_ty(), a.line);
                            }
                        }
                        mutated = Some((i, root));
                    }
                }
                BArg::Str => {
                    let v = self.expr(a, false);
                    // Lane 518 (B-1353, x13): the views of a `Str` argument are lent for the call, as those of a read buffer are.
                    view = self.view_lends(a, &v);
                    // Lane 458 (B-1052): a `borrow Str` is read as a Str (the builtin reads the characters during the call).
                    let t = self.strip_borrow(&v.ty);
                    self.unify_or_err(&t, &Ty::Str, a.line);
                }
                BArg::Owned => {
                    let v = self.expr(a, false);
                    let t = erase(&self.zonk(&v.ty));
                    self.unify_or_err(&t, &bytes_ty(), a.line);
                }
                BArg::Read => {
                    let v = self.expr(a, false);
                    // Lane 466: a branch that yields a borrow still lends its roots next to a branch that yields a name.
                    view = self.view_lends(a, &v);
                    let inner = match self.resolve(&v.ty) {
                        Ty::Borrow(x) => *x,
                        other => other,
                    };
                    let inner = erase(&self.zonk(&inner));
                    let want = self.read_bytes_want(a, &inner);
                    self.unify_or_err(&inner, &want, a.line);
                }
                BArg::Int => {
                    let v = self.expr(a, false);
                    self.unify_or_err(&v.ty, &Ty::Int, a.line);
                }
                BArg::Float => {
                    let v = self.expr(a, false);
                    self.unify_or_err(&v.ty, &Ty::Float, a.line);
                }
                BArg::Num(w) => {
                    let v = self.expr(a, false);
                    self.unify_or_err(&v.ty, &Ty::Width(*w), a.line);
                }
                BArg::Width => {
                    let v = self.expr(a, false);
                    if !matches!(self.resolve(&v.ty), Ty::Width(_)) {
                        self.err(a.line, Some("E1401"), "a fixed-width integer is expected".to_string());
                    }
                }
                BArg::Host(kind) => {
                    let v = self.expr(a, false);
                    // Lane 472 (B-1691): a handle read through a field (`r.h`, `w.hd.h`, a field of an `Option` payload) lends its root
                    // record for the call, as a field read buffer does, so a later argument that closes or moves the record is E0118.
                    view = self.view_lends(a, &v);
                    let inner = match self.resolve(&v.ty) {
                        Ty::Borrow(x) => *x,
                        other => other,
                    };
                    let inner = match self.resolve(&inner) {
                        Ty::Unique(x) => *x,
                        other => other,
                    };
                    self.unify_or_err(&inner, &Ty::Named(kind.to_string(), Vec::new()), a.line);
                }
            }
            self.lent_check(&mut lent, &mut reported, from, name, a.line);
            if self.errs.len() == errs_before {
                if let (Some((fid, field)), Some(exit)) = (lent_fields.first(), early_exit_in(a)) {
                    let msg = format!("`{}` in a later argument of `{}` may exit early while field read `{}` is lent (R-VAR-4)", exit, name, field);
                    let help = format!("evaluate the `{}` expression in a `let` before calling `{}`", exit, name);
                    if let Some(rid) = *fid {
                        self.emit_e0118(rid, a.line, Some(&help), msg);
                    } else {
                        self.err_help(a.line, "E0118", msg, &help);
                    }
                }
            }
            lent.extend(self.lent_kept(lends));
            self.note_view_lent(&view);
            if !view.is_empty() && field_path_root(a).is_some() {
                lent_fields.push((view.first().map(|(id, _)| *id), render_field_path(a)));
            }
            lent.extend(view);
        }
        starts.push(self.reads.len());
        // The views an argument lent end with the call (lane 504): a later call does not inherit them.
        self.view_lent.truncate(vl_mark);
        if let Some((m, root)) = mutated {
            let pure: Vec<bool> = args.iter().zip(params.iter()).map(|(a, p)| matches!(p, BArg::Int | BArg::Float | BArg::Num(_)) && pure_scalar_read(a, &self.sigs)).collect();
            if !reported.contains(&root) {
                self.alias_check(name, "changed", root, m, &starts, &pure, line);
            }
        }
        // The builtin changes its buffer when it runs, after every argument (lane 294).
        if let Some((_, root)) = mutated {
            self.changes.push((root, "changed"));
        }
        Some(self.mk(ret, BTreeSet::new()))
    }

    /// Whether the `let` borrow `id` can still be read after the current point. Pass 1 (`live_in` is `None`) says yes
    /// until the borrow's scope ends; pass 2 says yes only if it is read at a later tick (a read in a call's arguments
    /// counts at the end of the call, a read in a loop from before it at the end of the loop), except a read in another
    /// arm of an `if` or `match` that holds the current point: no run of that branch reaches both (lane 165).
    fn borrow_live(&self, id: usize) -> bool {
        match &self.live_in {
            None => true,
            Some(m) => m.get(&id).is_some_and(|reads| reads.iter().any(|(u, at)| *u > self.tick && !sibling_arms(&self.arms, at))),
        }
    }

    /// Lane 165 (V2): a new `if` or `match`, numbered for `arms`.
    fn new_branch(&mut self) -> u32 {
        self.branches += 1;
        self.branches
    }

    fn enter_arm(&mut self, branch: u32, arm: u32) {
        Rc::make_mut(&mut self.arms).push((branch, arm));
    }

    fn leave_arm(&mut self) {
        Rc::make_mut(&mut self.arms).pop();
    }

    /// E0118 (R-VAR-4): a call changes the buffer `root` (argument `mutated`) or moves it. It is an error
    /// when an in-scope `let` borrows from `root`, or when another argument reads it. `starts` marks where
    /// each argument's reads begin in `reads`, with one more entry for the end of the call. An argument marked in
    /// `pure` is a pure scalar read (`pure_scalar_read`), evaluated before the mutation begins: it may name `root`.
    fn alias_check(&mut self, name: &str, verb: &str, root: usize, mutated: usize, starts: &[usize], pure: &[bool], line: usize) {
        let root_name = self.vars.iter().find(|v| v.id == root).map(|v| v.name.clone()).unwrap_or_default();
        if let Some(h) = self.vars.iter().find(|v| v.roots.contains(&root) && self.borrow_live(v.id)) {
            let msg = format!(
                "`{}` is {} by `{}` while the borrow `{}` of it is in scope (R-VAR-4)",
                root_name, verb, name, h.name
            );
            // A by-value argument was already reported at the move itself (`root_check` in `var_use`).
            if !self.errs.iter().any(|e| e.starts_with("error[E0118]: ") && e.contains(&format!("`{}` is moved while the borrow `{}`", root_name, h.name)) && e.ends_with(&format!(" at line {}", line))) {
                self.emit_e0118(root, line, None, msg);
            }
            return;
        }
        // Lane 126 (V3): the test binary alone can switch the other-argument check off, to show it is the only guard.
        #[cfg(test)]
        if BYPASS_R_VAR_4_ARGS.with(|b| b.get()) {
            return;
        }
        for j in 0..starts.len().saturating_sub(1) {
            if j != mutated && !pure.get(j).copied().unwrap_or(false) && self.reads[starts[j]..starts[j + 1]].contains(&root) {
                let msg = format!("`{}` is {} by `{}` and also passed in another argument of the same call (R-VAR-4)", root_name, verb, name);
                self.emit_e0118(root, line, None, msg);
                return;
            }
        }
    }

    /// E0118 (R-VAR-4) at every site that reassigns or moves the root `root`: an in-scope `let` that borrows from it
    /// would be left pointing at a freed or moved buffer (lane 010 BUG-2). `verb` is "assigned" or "moved".
    fn root_check(&mut self, root: usize, verb: &str, line: usize) {
        self.root_check_but(root, verb, line, None);
    }

    /// `root_check`, but the borrow `but` is not the one that is looked for (lane 325, B-807: the name a `set` is written through).
    fn root_check_but(&mut self, root: usize, verb: &str, line: usize, but: Option<usize>) {
        let root_name = self.vars.iter().find(|v| v.id == root).map(|v| v.name.clone()).unwrap_or_default();
        if let Some(h) = self.vars.iter().find(|v| v.roots.contains(&root) && Some(v.id) != but && self.borrow_live(v.id)) {
            if !self.root_reported.insert((root, line)) && verb == "moved" {
                return;
            }
            let msg = format!("`{}` is {} while the borrow `{}` of it is in scope (R-VAR-4)", root_name, verb, h.name);
            self.emit_e0118(root, line, None, msg);
        }
    }

    /// Fix round 324b (B-730, validator 324a B2): `lent_root` knows bare names only, so a field read `x.f` as a read
    /// builtin's argument lends nothing (B-906, lane 319) and `lent_check` cannot see a later argument move or change `x`.
    /// Until B-906 is fixed, a field-path Read argument is accepted only when no OTHER argument of the same call names its
    /// root `x`, except as a field read (`x.g`, `x.g.h`) in a read position (shape A, lane 324b). Once per call.
    /// B-730: a read of a `Bytes` field of a unique value has the plain type `Bytes`; a read-only builtin accepts it,
    /// but only when the argument IS a field path (`x.f`, `x.f.g`). A block, `if`, `match` or call whose value is plain
    /// `Bytes` keeps the base rule (E1401): `field_read_clash` sees field paths only.
    fn read_bytes_want(&self, a: &Expr, inner: &Ty) -> Ty {
        if field_path_root(a).is_some() && matches!(inner, Ty::Named(n, xs) if n == "Bytes" && xs.is_empty()) {
            Ty::Named("Bytes".to_string(), Vec::new())
        } else {
            bytes_ty()
        }
    }

    fn field_read_clash(&mut self, callee: &str, args: &[Expr], params: &[BArg]) {
        for (i, (a, p)) in args.iter().zip(params.iter()).enumerate() {
            let Some(root) = field_path_root(a) else { continue };
            if !matches!(p, BArg::Read) {
                continue;
            }
            for (j, (b, q)) in args.iter().zip(params.iter()).enumerate() {
                if j == i {
                    continue;
                }
                let read_pos = matches!(q, BArg::Read | BArg::Int | BArg::Float | BArg::Str | BArg::Num(_) | BArg::Width);
                let ok = if read_pos { only_field_reads(b, root, &self.sigs) } else { !mentions_name(b, root) };
                if !ok {
                    let msg = format!("`{root}` is changed or moved by another argument of the same call as the read of `{}` by `{callee}` (R-VAR-4)", render_field_path(a));
                    let help = format!("compute the other argument first (`let k = ...;`), then read `{}`", render_field_path(a));
                    if let Some(rid) = self.vars.iter().rev().find(|v| v.name == root).map(|v| v.id) {
                        self.emit_e0118(rid, b.line, Some(&help), msg);
                    } else {
                        self.err_help(b.line, "E0118", msg, &help);
                    }
                    return;
                }
            }
        }
    }

    /// Lane 504 (B-1294, D1): whether a call of `name` may `set` a cell field. A trait call through a sealed `dyn` or a type
    /// parameter (`Trait::m[dyn]`, `Trait::m[P]`) reaches any implementor of `m`, so it sets when one of them does; a call of a
    /// concrete impl method (`Trait::m[Type]`) is that method.
    fn sets_a_cell(&self, name: &str) -> bool {
        if self.cell_setters.contains(name) {
            return true;
        }
        let Some((tr, rest)) = name.split_once("::") else { return false };
        let Some((method, via)) = rest.split_once('[') else { return false };
        let via = via.trim_end_matches(']');
        let prefix = format!("{tr}::{method}[");
        (via == "dyn" || self.tbounds.iter().any(|(n, _)| n == via)) && self.cell_setters.iter().any(|n| n.starts_with(&prefix))
    }

    /// The roots an argument lends (lanes 129, 294, 446, 466): a bare name, or the operand of a `dyn` coercion, that holds a unique
    /// value (a `unique` record or `dyn`, a Bytes buffer, a Vec), is not moved yet and is not itself a borrow. A block, `if` or
    /// `match` lends every such name any of its branches can yield (`yielded_names`, R-VAR-4): the checker cannot tell which branch
    /// runs, so a later argument that changes one of them is refused whichever branch is taken.
    fn lent_roots(&self, a: &Expr) -> Vec<(usize, String)> {
        let root = match &a.kind {
            ExprKind::Call { name: dn, args: da, .. } if dn == "dyn" && da.len() == 1 => &da[0],
            _ => a,
        };
        yielded_names(root)
            .into_iter()
            .filter_map(|n| {
                self.vars
                    .iter()
                    .rev()
                    .find(|v| v.name == n)
                    .filter(|v| !self.moved.contains_key(&v.id) && !matches!(self.resolve(&v.ty), Ty::Borrow(_)) && self.holds_unique(&v.ty))
                    .map(|v| (v.id, v.name.clone()))
            })
            .collect()
    }

    /// The lent roots that are still lent once the argument is checked: a root the argument itself moved (a block that yields an
    /// owned name, D3 of lane 319) is reported once, as E0102, and is not held lent for the later arguments (lane 446, D2).
    fn lent_kept(&self, lends: Vec<(usize, String)>) -> Vec<(usize, String)> {
        lends.into_iter().filter(|(id, _)| !self.moved.contains_key(id)).collect()
    }

    /// The roots a field path or a view argument lends (D4 of lane 319, B-906), found after the argument is evaluated: the
    /// root name of a field path (`r.buf`, nested) that holds a unique value, and the roots of a call whose result is a
    /// borrow (`slice(b, 0, 1)`, `head(b)`, `head(head(b))`, a method returning `borrow[a]`, or a block, `if` or `match` that yields one). The lend is at the granularity
    /// of the root name, as `changes` is. A bare name stays with `lent_roots`.
    /// Lane 518 (B-1353, D1): the roots of a view (a value typed as a borrow) are lent whatever their type, a `Str`, a scalar and a
    /// plain record included, as a `let` of the view already holds them (`root_check` has no type test); only a field path keeps the
    /// `holds_unique` test, since a field read of a record without a unique field is a value read on every engine.
    fn view_lends(&self, a: &Expr, v: &V) -> Vec<(usize, String)> {
        // Lane 530 (B-1295, D2): a `borrow` parameter that holds a `Cell` is its own root (`var_use`), so the view `s.b.get()` of it is lent.
        let any_root = |x: &Var| {
            !self.moved.contains_key(&x.id) && (!matches!(self.resolve(&x.ty), Ty::Borrow(_)) || (x.is_param && self.holds_cell_in(&x.ty, &mut HashSet::new())))
        };
        let usable = |x: &Var| any_root(x) && self.holds_unique(&x.ty);
        match &a.kind {
            ExprKind::Field { .. } if self.holds_unique(&v.ty) => {
                let mut e = a;
                while let ExprKind::Field { base, .. } = &e.kind {
                    e = base;
                }
                // A field of a call or method that returns a borrow (`gv(r).buf`, `r.vw().buf`) lends the roots of that borrow.
                let ExprKind::Var(n) = &e.kind else {
                    return v.roots.iter().filter_map(|id| self.vars.iter().rev().find(|x| x.id == *id).filter(|x| usable(x)).map(|x| (x.id, x.name.clone()))).collect();
                };
                self.vars.iter().rev().find(|x| &x.name == n).filter(|x| usable(x)).map(|x| (x.id, x.name.clone())).into_iter().collect()
            }
            ExprKind::Call { name, .. } if name != "dyn" && matches!(self.resolve(&v.ty), Ty::Borrow(_)) => {
                v.roots.iter().filter_map(|id| self.vars.iter().rev().find(|x| x.id == *id).filter(|x| any_root(x)).map(|x| (x.id, x.name.clone()))).collect()
            }
            ExprKind::Method { .. } | ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Select { .. } | ExprKind::Arena { .. } | ExprKind::With { .. } if matches!(self.resolve(&v.ty), Ty::Borrow(_)) || v.lent_field => {
                v.roots.iter().filter_map(|id| self.vars.iter().rev().find(|x| x.id == *id).filter(|x| any_root(x)).map(|x| (x.id, x.name.clone()))).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Lane 518 (D2): the roots of `view` that join `view_lent`, the roots of a borrow of the contents. A root that holds no unique
    /// value (D1 lends it for the whole call) does not: the "set through its cell" entry of `changes` keeps the scope it has on the base.
    fn note_view_lent(&mut self, view: &[(usize, String)]) {
        // Lane 897 (B-1968): a holder that holds a `Cell` is lent too, so a `set` through the cell under the view is refused.
        let ids: Vec<usize> = view
            .iter()
            .filter(|(i, _)| self.vars.iter().rev().find(|x| x.id == *i).is_some_and(|x| self.holds_unique(&x.ty) || self.holds_cell_in(&x.ty, &mut HashSet::new())))
            .map(|(i, _)| *i)
            .collect();
        self.view_lent.extend(ids);
    }

    /// E0118 (R-VAR-4, lanes 129 and 294): a root lent by an earlier argument of `callee` stays lent until the call ends. After
    /// each later argument, a lent root that is moved, or that is in `changes` from `from` on (the argument's span: nested
    /// calls, blocks and branches), is an error at that argument's line, once per call and root (`reported` holds the roots
    /// already reported in this call).
    fn lent_check(&mut self, lent: &mut Vec<(usize, String)>, reported: &mut Vec<usize>, from: usize, callee: &str, line: usize) {
        let mut k = 0;
        while k < lent.len() {
            let vid = lent[k].0;
            // The root was already reported in this call (lent twice, or lent and then changed again): no second error.
            if reported.contains(&vid) {
                lent.remove(k);
                continue;
            }
            let found = if self.moved.contains_key(&vid) {
                Some((None, "moved"))
            } else {
                // A set through a cell invalidates a borrow of the contents, not the holder lent by its bare name (lane 504, D2).
                self.changes
                    .iter()
                    .enumerate()
                    .skip(from)
                    .find(|(_, (r, v))| *r == vid && (*v != "set through its cell" || self.view_lent.contains(&vid)))
                    .map(|(idx, (_, v))| (Some(idx), *v))
            };
            match found {
                Some((idx, verb)) => {
                    let (vid, vname) = lent.remove(k);
                    reported.push(vid);
                    if verb == "set through its cell" && idx.is_some_and(|i| self.cell_set_reported.contains(&i)) {
                        continue;
                    }
                    // Lane 504: a root set through a cell by a nested call names that call.
                    let by = idx.and_then(|i| self.set_by.get(&i));
                    let by = match by {
                        Some(c) => format!("{} by `{}` in another argument of the same call", verb, c),
                        None => format!("{} by another argument of the same call", verb),
                    };
                    if callee == "[]" {
                        let by = by.replace("another argument of the same call", "the index operand");
                        self.emit_e0118(vid, line, None, format!("`{}` is lent by the base of an index and {} (R-VAR-4)", vname, by));
                    } else {
                        self.emit_e0118(vid, line, None, format!("`{}` is lent by an argument of `{}` and {} (R-VAR-4)", vname, callee, by));
                    }
                    if verb == "moved" {
                        self.mark_moved(vid, line);
                    }
                }
                None => k += 1,
            }
        }
    }

    /// Lane 586 (B-1867, D1 and D3): the two operands of `==`, `!=`, `<`, `<=`, `>` and `>=`, checked in order. What the left operand
    /// lends (a bare name that holds a unique value, and the roots of a view: a `let` view, a call, method, `slice`, field read, block,
    /// `if`, `match` or `arena` whose value is a borrow) stays lent while the right operand runs, as the first argument of a call stays
    /// lent for the later ones: a root the right operand moves, assigns, changes or sets through its cell is E0118, once per comparison
    /// and root. A written `set` (lane 896) records its root by binding id in `changes`, so a `set` through a name that an inner binding
    /// shadows is the inner holder's, and the comparison counts only the root's own binding (lane 913, B-2091).
    fn compare_operands(&mut self, lhs: &Expr, rhs: &Expr, op: &str) -> (V, V) {
        let lends = self.lent_roots(lhs);
        let vl_mark = self.view_lent.len();
        let l = self.expr(lhs, false);
        let mut view = self.view_lends(lhs, &l);
        if matches!(self.resolve(&l.ty), Ty::Borrow(_)) {
            // The roots of a borrow-typed left value, filtered as the call arm of `view_lends` filters them.
            for id in &l.roots {
                let found = self.vars.iter().rev().find(|x| x.id == *id).filter(|x| {
                    !self.moved.contains_key(&x.id) && (!matches!(self.resolve(&x.ty), Ty::Borrow(_)) || (x.is_param && self.holds_cell_in(&x.ty, &mut HashSet::new())))
                });
                if let Some(x) = found {
                    if !view.iter().any(|(i, _)| *i == x.id) {
                        view.push((x.id, x.name.clone()));
                    }
                }
            }
        }
        let mut lent = self.lent_kept(lends);
        let view = self.lent_kept(view);
        self.note_view_lent(&view);
        for v in view {
            if !lent.iter().any(|(i, _)| *i == v.0) {
                lent.push(v);
            }
        }
        let (from, errs_from) = (self.changes.len(), self.errs.len());
        let r = self.expr(rhs, false);
        for (vid, vname) in lent {
            let changed = self.changes.iter().enumerate().skip(from).find(|(_, (r, v))| *r == vid && (*v != "set through its cell" || self.view_lent.contains(&vid))).map(|(i, (_, v))| (i, *v));
            let (verb, by) = if self.moved.contains_key(&vid) {
                ("moved", None)
            } else if let Some((i, v)) = changed {
                (v, self.set_by.get(&i).cloned())
            } else {
                continue;
            };
            let own = format!("error[E0118]: `{}` ", vname);
            let (at_end, at_help) = (format!(" at line {}", rhs.line), format!(" at line {}\nhelp: ", rhs.line));
            if self.errs.get(errs_from..).unwrap_or(&[]).iter().any(|e| e.starts_with(&own) && (e.ends_with(&at_end) || e.contains(&at_help))) {
                continue;
            }
            let by = match by {
                Some(c) => format!("`{}` in the right operand", c),
                None => "the right operand".to_string(),
            };
            self.emit_e0118(
                vid,
                rhs.line,
                Some("compute the right operand first with `let`, then compare"),
                format!("`{}` is lent by the left operand of `{}` and {} by {} (R-VAR-4)", vname, op, verb, by),
            );
        }
        self.view_lent.truncate(vl_mark);
        (l, r)
    }

    /// The first read parameter a value borrows from (D4), for the diagnostic that names it.
    fn read_src(&self, v: &V) -> Option<String> {
        v.srcs.iter().find(|n| self.vars.iter().any(|x| &x.name == *n && x.read)).cloned()
    }

    /// The buffer a mutating Bytes builtin changes in place (R-BYT-1): a plain name bound as a `var` or a
    /// `unique` parameter. It is read for the moved check, and never moved. Anything else is E0113.
    /// Returns the binding id of that buffer when it is one (the root for E0118).
    fn bytes_buffer(&mut self, a: &Expr, name: &str) -> Option<usize> {
        let found = match &a.kind {
            ExprKind::Var(n) => self.vars.iter().rposition(|v| &v.name == n),
            _ => None,
        };
        let ok = match found {
            Some(i) => {
                let v = &self.vars[i];
                // A var or a unique parameter (R-BYT-1, DECISIONS.md 27.1); a `let` buffer is not changed in place.
                (v.is_var || !v.is_let) && self.is_bytes_owned(&v.ty)
            }
            None => false,
        };
        match (&a.kind, found) {
            (ExprKind::Var(n), Some(_)) => {
                self.var_use(n, false, a.line);
            }
            _ => {
                self.expr(a, false);
            }
        }
        if !ok {
            match found.map(|i| (self.vars[i].read, self.vars[i].name.clone(), self.vars[i].is_let)) {
                Some((true, n, _)) => self.err_help(a.line, "E0113", format!("`{n}` is read-only; write `var {n}`"), &format!("write `var {n}`")),
                // Lane 170 (B-460 leak 4): layer 3 words only; `var` is the way to a buffer that changes in place.
                Some((false, n, true)) => self.err_help(
                    a.line,
                    "E0113",
                    format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
                    &format!("write `var {n}` where the buffer is made"),
                ),
                _ => self.err(
                    a.line,
                    Some("E0113"),
                    format!("`{}` changes its buffer in place, so the buffer must be a `var` name (R-BYT-1)", name),
                ),
            }
            return None;
        }
        found.map(|i| {
            let id = self.vars[i].id;
            self.note_outer_mutation(id, a.line);
            id
        })
    }

    /// Lane 299 (A2, B-095): a `unique type` record (not a resource, not an enum) whose fields are each plain with no arena
    /// memory, an owned Bytes or Vec, or such a record. A `var` may hold it and a `var` parameter may take it.
    fn owned_record(&self, t: &Ty) -> bool {
        self.owned_record_in(t, 0)
    }

    fn owned_record_in(&self, t: &Ty, depth: usize) -> bool {
        let Ty::Unique(x) = self.resolve(t) else { return false };
        let Ty::Named(n, _) = self.base(&x) else { return false };
        if depth == 0 && !self.regions_in(t).is_empty() {
            return false;
        }
        let Some(d) = self.adts.get(&n) else { return false };
        depth < 8
            && d.unique
            && !d.is_enum
            && !d.resource
            && d.fields.iter().all(|(_, ft)| self.is_bytes_owned(ft) || self.owned_record_in(ft, depth + 1) || (self.plain(ft) && !self.holds_arena_memory(ft)))
    }

    /// Lane 899b (B-1834): a `Bytes` buffer, a `Str` or a scalar, owned, `unique`, borrowed or in an arena: a value through which no
    /// callee can reach a `Cell`. Every other type (a record, an enum, a `dyn`, a type parameter, a type not known yet) is not one.
    fn no_cell_leaf(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Borrow(x) | Ty::Unique(x) | Ty::At(x, _) => self.no_cell_leaf(&x),
            Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Width(_) | Ty::Slice(_) => true,
            Ty::Named(n, args) => n == "Bytes" && args.is_empty(),
            _ => false,
        }
    }

    /// An owned Bytes buffer, Vec, or `var` Slice (`unique`, not a borrow).
    fn is_bytes_owned(&self, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Unique(x) => matches!(self.base(&x), Ty::Named(n, _) if n == "Bytes") || matches!(self.base(&x), Ty::Vec(_) | Ty::Slice(_)),
            _ => false,
        }
    }

    fn call(&mut self, name: &str, args: &[Expr], line: usize) -> V {
        let inst_site = self.cur_inst.take();
        // A program's own function of a builtin's name is the one called (DECISIONS.md 70.13): the builtin arms
        // are skipped, and the name matches none of them.
        let shadowed = self.sigs.contains_key(name) && crate::checker::is_builtin_name(name);
        if !shadowed && name == "convert" && !self.sigs.contains_key("convert") && !self.converts.is_empty() {
            if !self.arity(name, args, 1, line) {
                return self.fresh_v();
            }
            let peek_from = if let ExprKind::Var(n) = &args[0].kind {
                self.vars
                    .iter()
                    .rev()
                    .find(|v| &v.name == n)
                    .and_then(|v| conv_key(&erase(&self.resolve(&v.ty))))
            } else {
                None
            };
            let mv = match &peek_from {
                Some(fk) => {
                    let candidates: Vec<&String> = self.converts.iter().filter(|((a, _), _)| a == fk).map(|(_, f)| f).collect();
                    candidates.is_empty()
                        || candidates
                            .iter()
                            .any(|fn_name| self.sigs.get(*fn_name).is_some_and(|s| !matches!(s.params.first(), Some((_, Ty::Borrow(_))))))
                }
                None => true,
            };
            self.at_field(&args[0], "`convert` on");
            let v = self.expr(&args[0], mv);
            let erased = erase(&self.zonk(&v.ty));
            if self.tparams_in_scope.is_empty() {
                if let Some(fk) = conv_key(&erased) {
                    let mut matches: Vec<(&str, &str)> = self
                        .converts
                        .iter()
                        .filter(|((a, _), _)| a == &fk)
                        .map(|((_, b), fn_name)| (b.as_str(), fn_name.as_str()))
                        .collect();
                    matches.sort();
                    if matches.is_empty() {
                        self.err(
                            line,
                            Some("E0503"),
                            format!("no `impl Convert[{}, _]` for `convert` (R-RES-3)", self.show(&v.ty)),
                        );
                        return self.fresh_v();
                    } else if matches.len() == 1 {
                        let conv_fn = matches[0].1.to_string();
                        if let (Some(r), true) = (self.arena_in(&v.ty), self.holds_arena_memory(&erased)) {
                            let rname = self.arena_name(r);
                            self.err_help(
                                line,
                                "E0202",
                                format!("a value of arena `{}` is passed by value to `convert`; it escapes its arena (R-REG-2, R-RES-3)", rname),
                                ARENA_REWRITES,
                            );
                        }
                        if let Some(sig) = self.sigs.get(&conv_fn).cloned() {
                            if let Some((_, pty)) = sig.params.first() {
                                self.coerce_in(&v, pty, line, CoercePos::Param);
                            }
                            if let Some(site) = inst_site {
                                *site.borrow_mut() = Some(vec![Type { name: conv_fn, args: Vec::new(), source: None, region: None }]);
                            }
                            return self.mk(sig.ret, BTreeSet::new());
                        }
                    }
                } else if !matches!(erased, Ty::Var(_)) {
                    self.err(
                        line,
                        Some("E0503"),
                        format!("no `impl Convert[{}, _]` for `convert` (R-RES-3)", self.show(&v.ty)),
                    );
                    return self.fresh_v();
                }
            }
            if let Some(site) = inst_site {
                let ret = self.fresh();
                self.pending_converts.push(PendingConvert {
                    arg_ty: v.ty.clone(),
                    ret_ty: ret.clone(),
                    arena: self.arena_in(&v.ty),
                    read_src: self.read_src(&v),
                    from_field: v.from_field,
                    line,
                    site,
                });
                return self.mk(ret, BTreeSet::new());
            }
            return self.fresh_v();
        }
        // Lane 459 (B-1044, D2): the parser seeds the site of `f[T1, T2](args)` with the types written. Only a generic user function takes
        // them; for any other callee the call is checked as if none were written, after the error.
        // `mono.rs` renames a call of a generic function to its instance (`twice[Int]`) and leaves the resolved site set, so a name with
        // a `[` is an instance and its site is a result, not a request.
        let mut explicit: Vec<Type> = if name.contains('[') { Vec::new() } else { inst_site.as_ref().and_then(|s| s.borrow().clone()).unwrap_or_default() };
        // Only types the parser (or `check_insts`, for an explicit call) marked were written; an inferred call's resolved site is a result.
        if !explicit.iter().all(crate::parser::is_explicit_type_arg) {
            explicit.clear();
        }
        if !explicit.is_empty() {
            for t in &explicit {
                self.check_written_regions(t, line);
            }
            let generic = self.sigs.get(name).is_some_and(|s| !s.tparams.is_empty());
            if !generic {
                let found = explicit.len();
                if self.sigs.contains_key(name) {
                    self.err_help(line, "E1403", format!("`{}` takes 0 type argument(s), found {}", name, found), "it is not generic: remove the brackets");
                } else if crate::checker::is_builtin_name(name) {
                    self.err_help(line, "E1403", format!("`{}` is a builtin and takes no type arguments, found {}", name, found), "remove the brackets; `decode[T](x)` is the only builtin with a type");
                }
                // The site keeps the types written, so the second check pass reports the same error.
                explicit.clear();
            }
        }
        if !shadowed {
            if let Some(v) = self.bytes_call(name, args, line) {
                return v;
            }
            if let Some(v) = self.vec_call(name, args, line) {
                return v;
            }
            if let Some(v) = self.host_call(name, args, line) {
                return v;
            }
            if let Some(v) = self.conv_call(name, args, line) {
                return v;
            }
        }
        match if shadowed { "" } else { name } {
            "print" | "eprint" | "__bench" | "__unit" => {
                // Lane 535 (B-912, D1): the arguments of `print` and `eprint` lend what they name for the whole call, as a buffer a builtin
                // reads does (the `BArg::Read` arm of `bytes_call`): a later argument that changes, assigns or moves a lent root is E0118.
                // `__bench` and `__unit` keep their checks (testlower builds them from literals and names only).
                let lends_args = matches!(name, "print" | "eprint");
                let vl_mark = self.view_lent.len();
                let mut lent: Vec<(usize, String)> = Vec::new();
                let mut reported: Vec<usize> = Vec::new();
                for a in args {
                    let from = self.changes.len();
                    let lends = if lends_args { self.lent_roots(a) } else { Vec::new() };
                    let v = self.expr(a, false);
                    let view = if lends_args { self.view_lends(a, &v) } else { Vec::new() };
                    if let Ty::Param(p) = self.resolve(&v.ty) {
                        self.param_operation(&p, a.line);
                    }
                    if name == "__bench" {
                        // `__bench` keeps no text in C (it only keeps the value alive), so only a Vec itself is refused, as before lane 514.
                        if self.is_vec_value(&v.ty) {
                            self.vec_text_or_eq_err("printed", a.line);
                        }
                    } else {
                        self.vec_sink(&v.ty, a.line, "printed");
                    }
                    self.raw_use(&v, a.line, "printed");
                    // Lane 342 (D3): a trace sink never takes a value that holds a wrapper (the value is erased, so it cannot be masked at run time).
                    self.wrapper_sink(&v.ty, a.line, name);
                    if lends_args {
                        self.lent_check(&mut lent, &mut reported, from, name, a.line);
                        lent.extend(self.lent_kept(lends));
                        self.note_view_lent(&view);
                        lent.extend(view);
                    }
                }
                // The views an argument lent end with the call (lane 504): a later call does not inherit them.
                self.view_lent.truncate(vl_mark);
                return self.mk(Ty::Unit, BTreeSet::new());
            }
            "raw_line" => {
                // The bytes of one Bytes value (read, not moved) written as a bare stdout line (R-OUT-1).
                if args.len() == 1 {
                    let v = self.expr(&args[0], false);
                    let inner = match self.resolve(&v.ty) {
                        Ty::Borrow(x) => *x,
                        other => other,
                    };
                    let inner = erase(&self.zonk(&inner));
                    let want = self.read_bytes_want(&args[0], &inner);
                    self.unify_or_err(&inner, &want, args[0].line);
                } else {
                    self.err(line, Some("E1403"), format!("`raw_line` takes 1 argument(s), found {}", args.len()));
                    for a in args {
                        self.expr(a, false);
                    }
                }
                return self.mk(Ty::Unit, BTreeSet::new());
            }
            "channel" => {
                // channel(capacity, policy): the capacity is required (R-CHN-1) and so is the overflow
                // policy, with no default (R-CHN-4).
                if args.is_empty() {
                    self.err(line, Some("E1201"), "`channel` without a capacity; the channel must be bounded (R-CHN-1)".to_string());
                    for a in args {
                        self.expr(a, false);
                    }
                    return self.fresh_v();
                }
                if args.len() > 2 {
                    self.err(line, Some("E1403"), format!("`channel` takes 2 argument(s), found {}", args.len()));
                    for a in args {
                        self.expr(a, false);
                    }
                    return self.fresh_v();
                }
                let n = self.expr(&args[0], false);
                self.unify_or_err(&n.ty, &Ty::Int, line);
                if args.len() == 1 {
                    self.err(line, Some("E1204"), "`channel` without an overflow policy (Block, DropNewest, DropOldest or Fail) (R-CHN-4)".to_string());
                } else {
                    match &args[1].kind {
                        ExprKind::Var(p) if OVERFLOW_POLICIES.contains(&p.as_str()) => {}
                        _ => self.err(
                            args[1].line,
                            Some("E1204"),
                            "unknown overflow policy; write Block, DropNewest, DropOldest or Fail (R-CHN-4)".to_string(),
                        ),
                    }
                }
                let el = self.fresh();
                return self.mk(Ty::Channel(Box::new(el)), BTreeSet::new());
            }
            // Lane 351 (D2): the audited reveal's send is typed as `send` is; only what it does on a full or freed channel differs.
            "send" | "__cls_audit_send" => {
                if !self.arity(name, args, 2, line) {
                    return self.fresh_v();
                }
                let ch = self.expr(&args[0], false);
                let v = self.expr(&args[1], true);
                let at = args[1].line;
                let send_result = Ty::Result(Box::new(Ty::Named("Full".to_string(), Vec::new())), Box::new(Ty::Unit));
                // `send` returns Ok(()) or Err(Full) under Fail (R-CHN-4, DECISIONS.md 19.6, 19.7).
                let el = match self.chan_elem(&ch.ty, true, args[0].line) {
                    Some(el) => el,
                    None => return self.mk(send_result, BTreeSet::new()),
                };
                if self.is_iter_ty(&v.ty) {
                    self.err_e1417(at);
                    return self.mk(send_result, BTreeSet::new());
                }
                if self.raw_use(&v, at, "sent on a channel") {
                    return self.mk(send_result, BTreeSet::new());
                }
                if let Some(r) = self.arena_in(&v.ty) {
                    self.err_help(at, "E0202", format!("a value of arena `{}` is sent on a channel; it escapes its arena (R-REG-2)", self.arena_name(r)), ARENA_REWRITES);
                    return self.mk(send_result, BTreeSet::new());
                }
                match self.resolve(&v.ty) {
                    Ty::Borrow(_) => match self.read_src(&v) {
                        Some(n) => self.err_help(
                            at,
                            "E0103",
                            format!("`{n}` is only read here; write `own {n}` to keep it (R-OWN-3)"),
                            &format!("write `own {n}`"),
                        ),
                        None => self.err(
                            at,
                            Some("E0103"),
                            "a borrow is sent on a channel; it escapes the call (R-OWN-3)".to_string(),
                        ),
                    },
                    _ => {
                        if let Some(reason) = &v.fn_not_send {
                            self.err(
                                at,
                                Some("E0403"),
                                format!("{} is not Send, so it cannot be sent on a channel: {} (R-SND-3)", self.show(&v.ty), reason),
                            );
                        } else if self.send_check(&v.ty, at, "sent on a channel") {
                            self.send_value(&el, &v.ty, at);
                        }
                    }
                }
                return self.mk(send_result, BTreeSet::new());
            }
            "recv" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let ch = self.expr(&args[0], false);
                return match self.chan_elem(&ch.ty, false, args[0].line) {
                    Some(el) => self.mk(el, BTreeSet::new()),
                    None => self.fresh_v(),
                };
            }
            "try_recv" => {
                // Lane 135 N3 (B-203): a receive that never waits: Some(v) when a message is queued, None otherwise.
                // Like `recv` it needs a receiving end; it has no effect (it cannot suspend).
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let ch = self.expr(&args[0], false);
                return match self.chan_elem(&ch.ty, false, args[0].line) {
                    Some(el) => {
                        self.nested_holder_error(line, &el);
                        self.mk(Ty::Option(Box::new(el)), BTreeSet::new())
                    }
                    None => self.fresh_v(),
                };
            }
            "cancel" => {
                // R-CAN-1: cancelling a riverflow is a signal; the handle is only read.
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let h = self.expr(&args[0], false);
                let ok = match self.resolve(&h.ty) {
                    Ty::Handle(_) | Ty::Var(_) => true,
                    Ty::Borrow(x) => matches!(self.base(&x), Ty::Handle(_)),
                    _ => false,
                };
                if !ok {
                    let shown = self.show(&h.ty);
                    self.err(line, Some("E1401"), format!("`cancel` needs a riverflow handle, found `{}` (R-TYP-1)", shown));
                }
                return self.mk(Ty::Unit, BTreeSet::new());
            }
            "log" => {
                // R-SND-6: a log sink takes only Loggable values; a Classified wrapper is not.
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], false);
                if self.raw_use(&v, line, "logged") {
                    return self.mk(Ty::Unit, BTreeSet::new());
                }
                // Lane 514 (B-1752): `log` builds its text with the C helper of `print`, which has none for a Vec.
                self.vec_sink(&v.ty, line, "logged");
                if let Some(reason) = self.not_loggable(&v.ty, &mut HashSet::new()) {
                    let shown = self.show(&v.ty);
                    self.err(
                        line,
                        Some("E0406"),
                        format!("`{}` is not Loggable, so it cannot reach a log sink: {} (R-SND-6)", shown, reason),
                    );
                } else {
                    self.wrapper_sink(&v.ty, line, "log");
                }
                return self.mk(Ty::Unit, BTreeSet::new());
            }
            "race" => return self.race_call(args, line),
            "retry" => return self.retry_call(args, line),
            "disk_write" => {
                // N4: the value is written unsynced. Disk values are plain data that could derive Encode
                // (R-DER-2, E1002): resources, handles and channels are rejected; Raw input is E1007 (R-DER-7).
                if self.arity(name, args, 1, line) {
                    let v = self.expr(&args[0], false);
                    if !self.raw_use(&v, line, "written to disk") {
                        let inner = match self.resolve(&v.ty) {
                            Ty::Unique(x) => self.base(&x),
                            other => other,
                        };
                        let shown = self.show(&v.ty);
                        if self.is_resource(&v.ty) || matches!(inner, Ty::Handle(_) | Ty::Channel(_) | Ty::Sender(_) | Ty::Receiver(_)) {
                            self.err(line, Some("E1002"), format!("`{}` is not plain data, so it cannot be written to disk (R-DER-2)", shown));
                        } else {
                            // Lane 514 (B-1752): `disk_write` builds its text with the C helper of `print`, which has none for a Vec.
                            self.vec_sink(&v.ty, line, "written to disk");
                            // Lane 342 (D3): a Classified value is never written raw; an encoder for it has to be told (a finding, not v1).
                            self.wrapper_sink(&v.ty, line, "disk_write");
                        }
                    }
                    return self.mk(Ty::Unit, BTreeSet::new());
                }
                return self.fresh_v();
            }
            "raw_input" => {
                // The boundary where untyped input enters the program (R-DER-7).
                if self.arity(name, args, 1, line) {
                    let a = self.expr(&args[0], false);
                    self.unify_or_err(&a.ty, &Ty::Str, line);
                    return self.mk(Ty::Named("Raw".to_string(), vec![bytes_ty()]), BTreeSet::new());
                }
                return self.fresh_v();
            }
            "disk_sync" => {
                if self.arity(name, args, 0, line) {
                    return self.mk(Ty::Unit, BTreeSet::new());
                }
                return self.fresh_v();
            }
            "yield" => {
                if self.arity(name, args, 0, line) {
                    return self.mk(Ty::Unit, BTreeSet::new());
                }
                return self.fresh_v();
            }
            "now" | "wall_clock_ms" | "monotonic_ms" => {
                if self.arity(name, args, 0, line) {
                    return self.mk(Ty::Int, BTreeSet::new());
                }
                return self.fresh_v();
            }
            "_par_threads" => {
                if self.arity(name, args, 0, line) {
                    return self.mk(Ty::Int, BTreeSet::new());
                }
                return self.fresh_v();
            }
            // Lane 373 (B-1053): counter number i of the stats record, read now (R-STAT-1); the effect is Clock (checker.rs).
            "runtime_stat" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let a = self.expr(&args[0], false);
                self.unify_or_err(&a.ty, &Ty::Int, line);
                return self.mk(Ty::Int, BTreeSet::new());
            }
            "net_call" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let a = self.expr(&args[0], false);
                self.unify_or_err(&a.ty, &Ty::Str, line);
                return self.mk(Ty::Result(Box::new(Ty::Str), Box::new(Ty::Str)), BTreeSet::new());
            }
            "Ok" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], true);
                if self.raw_use(&v, line, "wrapped in a Result") {
                    return self.fresh_v();
                }
                if matches!(self.resolve(&v.ty), Ty::Borrow(_)) {
                    self.err_help(line, "E0105", "a borrow is a type argument of `Result` (R-OWN-5)".to_string(), "return an owned value in `Result`, and pass the borrow as a parameter");
                }
                self.nested_holder_error(line, &v.ty);
                let e = self.fresh();
                return self.mk(Ty::Result(Box::new(e), Box::new(v.ty)), BTreeSet::new());
            }
            "Some" => {
                if self.variant_named("Some") {
                    self.err_help(line, "E1402", "unresolved name `Some`: an enum declares a variant `Some`, which shadows the builtin `Option` constructor (R-TYP-2)".to_string(), "write the variant as `Enum::Some`, or rename it");
                    return self.fresh_v();
                }
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], true);
                if self.raw_use(&v, line, "wrapped in an Option") {
                    return self.fresh_v();
                }
                if matches!(self.resolve(&v.ty), Ty::Borrow(_)) {
                    self.err_help(line, "E0105", "a borrow is a type argument of `Option` (R-OWN-5)".to_string(), "return an owned value in `Option`, and pass the borrow as a parameter");
                } else if self.holds_unique(&v.ty) && !self.regions_in(&v.ty).is_empty() {
                    // Lane 299 (A1): a unique payload with no arena region is moved into the `Option`; one that names a region stays refused.
                    self.err_help(
                        line,
                        "E0202",
                        "`Some(x)` where the type of `x` can hold arena memory is not accepted yet; an `Option` carries no arena region (R-REG-2)".to_string(),
                        "wrap a counted value, or keep the buffer in a binding and pass it as a parameter",
                    );
                }
                self.nested_holder_error(line, &v.ty);
                return self.mk(Ty::Option(Box::new(v.ty)), BTreeSet::new());
            }
            "None" => {
                if self.variant_named("None") {
                    self.err_help(line, "E1402", "unresolved name `None`: an enum declares a variant `None`, which shadows the builtin `Option` constructor (R-TYP-2)".to_string(), "write the variant as `Enum::None`, or rename it");
                    return self.fresh_v();
                }
                if !self.arity(name, args, 0, line) {
                    return self.fresh_v();
                }
                let x = self.fresh();
                return self.mk(Ty::Option(Box::new(x)), BTreeSet::new());
            }
            "Err" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], true);
                if self.raw_use(&v, line, "wrapped in a Result") {
                    return self.fresh_v();
                }
                if matches!(self.resolve(&v.ty), Ty::Borrow(_)) {
                    self.err_help(line, "E0105", "a borrow is a type argument of `Result` (R-OWN-5)".to_string(), "return an owned value in `Result`, and pass the borrow as a parameter");
                } else if !self.is_error(&v.ty) {
                    let shown = self.show(&v.ty);
                    self.err(
                        line,
                        Some("E0501"),
                        format!("`Err` value of type `{}` does not implement `Error` (R-RES-1)", shown),
                    );
                }
                self.nested_holder_error(line, &v.ty);
                let x = self.fresh();
                return self.mk(Ty::Result(Box::new(v.ty), Box::new(x)), BTreeSet::new());
            }
            // Lane 342 (D1): `classify(x)` wraps an `Int` or a `Str`; the value is the same at run time (the wrapper is erased).
            "classify" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], false);
                let inner = self.strip_borrow(&v.ty);
                self.classified_payload(&inner, line);
                return self.mk(Ty::Named("Classified".to_string(), vec![inner]), BTreeSet::new());
            }
            // Lane 342 (D1, D4): the raw unwrap; pkg.rs confines it to std/classified.cm.
            "__cls_unwrap" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], false);
                let inner = self.strip_borrow(&v.ty);
                return match self.resolve(&inner) {
                    Ty::Named(n, a) if n == "Classified" && a.len() == 1 => self.mk(a[0].clone(), BTreeSet::new()),
                    _ => {
                        let shown = self.show(&v.ty);
                        self.err(line, Some("E1401"), format!("`__cls_unwrap` takes a Classified wrapper, found `{}`", shown));
                        self.fresh_v()
                    }
                };
            }
            "own" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], true);
                // Lane 035c (A2): `own` is not a way out of an arena: the value would keep its arena buffers without saying so.
                if let Some(r) = self.arena_in(&v.ty) {
                    self.err_help(
                        line,
                        "E0106",
                        format!("`own` of a value of arena `{}` would hide the arena; the buffer is freed with the arena (R-OWN-6, R-REG-2)", self.arena_name(r)),
                        "copy the bytes into a buffer made outside the arena with `bytes_new` and `bytes_copy`",
                    );
                }
                let shares = "`own` on a borrowed value that holds a unique buffer would share the owner's buffers and both would free them; a unique value is moved, not converted from a borrow (R-OWN-6)";
                let owned = match self.resolve(&v.ty) {
                    Ty::Borrow(x) => {
                        // A borrowed Bytes buffer has no counted form: `own` would share the owner's buffer and both
                        // would free it (double free in C). A copy is `bytes_copy`.
                        let inner = match self.resolve(&x) {
                            Ty::Unique(y) => self.base(&y),
                            other => other,
                        };
                        // Lane 035b (B2, B-648) and 035c (A2): the same holds for any value that holds a unique buffer anywhere (a
                        // `unique` type, a `unique dyn`, a `Result` with a unique payload).
                        if self.holds_unique(&x) {
                            self.err(
                                line,
                                Some("E0106"),
                                shares.to_string(),
                            );
                        } else if self.holds_handle(&x) {
                            // Lane 460b (B-859, validator 460a): a borrowed join handle has no counted form either; `own` would copy
                            // it, and the copy and the owner could both join one riverflow. No inferred twin: only a written `borrow`
                            // can hold a handle.
                            self.err(
                                line,
                                Some("E0106"),
                                "`own` on a borrowed join handle (or a value that holds one) would copy it, and the copy and the owner could both join one riverflow; a handle is moved, not converted from a borrow (R-OWN-6)".to_string(),
                            );
                        } else if matches!(&inner, Ty::Named(n, _) if n == "Bytes") {
                            self.err(
                                line,
                                Some("E0106"),
                                "`own` on a borrowed `Bytes` would share the owner's buffer; copy it into a new buffer with `bytes_new` and `bytes_copy` (R-OWN-6)".to_string(),
                            );
                        }
                        *x
                    }
                    // Lane 295 (B-648): a field read is a borrow (R-OWN-11), but `fn field` gives a field that is not `unique` (a
                    // `Result` or `Option` with a unique payload) its declared type, so the test above does not see it.
                    other if Self::reads_a_field(&args[0]) && self.holds_unique(&other) => {
                        self.err(line, Some("E0106"), shares.to_string());
                        other
                    }
                    other => other,
                };
                let as_value = self.mk(owned.clone(), BTreeSet::new());
                if self.is_resource(&owned) {
                    self.err(
                        line,
                        Some("E0107"),
                        "a resource cannot become a counted value: reference counting never owns an OS resource (R-OWN-7)"
                            .to_string(),
                    );
                }
                return as_value;
            }
            n if n.starts_with("__rt_ctx_") || n.starts_with("__rt_drain_") || n.starts_with("__syncx_") => {
                return self.check_runtime_syncx_intrinsic(n, args, line);
            }
            "__range" => {
                if !self.arity(name, args, 2, line) {
                    return self.fresh_v();
                }
                let lo = self.expr(&args[0], false);
                let hi = self.expr(&args[1], false);
                self.unify_or_err(&lo.ty, &Ty::Int, args[0].line);
                self.unify_or_err(&hi.ty, &Ty::Int, args[1].line);
                return self.mk(iter_ty(Ty::Int), BTreeSet::new());
            }
            "Pair" if !self.adts.contains_key("Pair") => {
                if !self.arity(name, args, 2, line) {
                    return self.fresh_v();
                }
                let a = self.expr(&args[0], true);
                let b = self.expr(&args[1], true);
                if self.is_iter_ty(&a.ty) {
                    self.err_e1417(args[0].line);
                }
                if self.is_iter_ty(&b.ty) {
                    self.err_e1417(args[1].line);
                }
                return self.mk(pair_ty(a.ty, b.ty), BTreeSet::new());
            }
            n if n.starts_with("__for_cond#") => {
                if args.len() == 1 {
                    self.expr(&args[0], false);
                }
                return self.mk(Ty::Bool, BTreeSet::new());
            }
            n if n.starts_with("__for_idx#") => {
                if let Some(Expr { kind: ExprKind::Var(vn), .. }) = args.first() {
                    if let Some(info) = self.for_srcs.get_mut(vn) {
                        info.used_idx = true;
                        let info = info.clone();
                        let ret = if let Some(a) = &info.idx2_ty {
                            a.clone()
                        } else if let Ty::Named(pn, pargs) = self.resolve(&info.elem_ty) {
                            if pn == "Pair" && pargs.len() == 2 {
                                pargs[0].clone()
                            } else {
                                Ty::Int
                            }
                        } else {
                            Ty::Int
                        };
                        let mut out = self.mk(ret, info.srcs);
                        out.roots = info.roots.into_iter().map(|(id, _)| id).collect();
                        return out;
                    }
                }
                return self.mk(Ty::Int, BTreeSet::new());
            }
            n if n.starts_with("__for_elem#") => {
                if let Some(Expr { kind: ExprKind::Var(vn), .. }) = args.first() {
                    if let Some(info) = self.for_srcs.get(vn).cloned() {
                        let ret = if info.idx2_ty.is_some() {
                            info.elem_ty
                        } else if info.used_idx {
                            if let Ty::Named(pn, pargs) = self.resolve(&info.elem_ty) {
                                if pn == "Pair" && pargs.len() == 2 {
                                    pargs[1].clone()
                                } else {
                                    info.elem_ty
                                }
                            } else {
                                info.elem_ty
                            }
                        } else {
                            info.elem_ty
                        };
                        let mut out = self.mk(ret, info.srcs);
                        out.roots = info.roots.iter().map(|(id, _)| *id).collect();
                        return out;
                    }
                }
                return self.fresh_v();
            }
            "__arvec_new_in" => {
                if args.len() == 1 {
                    let rid = match &args[0].kind {
                        ExprKind::Var(rn) => self.arena_or_closed(rn, line),
                        _ => 0,
                    };
                    let elem = self.fresh();
                    return self.mk(Ty::Unique(Box::new(Ty::At(Box::new(Ty::Vec(Box::new(elem))), rid))), BTreeSet::new());
                }
                return self.fresh_v();
            }
            "__arvec_charge" => {
                if args.len() == 2 {
                    if let ExprKind::Var(rn) = &args[0].kind {
                        self.arena_or_closed(rn, line);
                    }
                    let nv = self.expr(&args[1], false);
                    self.unify_or_err(&nv.ty, &Ty::Int, args[1].line);
                }
                return self.mk(Ty::Unit, BTreeSet::new());
            }
            "__arvec_fill_in" => {
                if args.len() == 3 {
                    let rid = match &args[0].kind {
                        ExprKind::Var(rn) => self.arena_or_closed(rn, line),
                        _ => 0,
                    };
                    let nv = self.expr(&args[1], false);
                    self.unify_or_err(&nv.ty, &Ty::Int, args[1].line);
                    let xv = self.expr(&args[2], true);
                    return self.mk(Ty::Unique(Box::new(Ty::At(Box::new(Ty::Vec(Box::new(xv.ty))), rid))), BTreeSet::new());
                }
                return self.fresh_v();
            }
            "__arvec_push_in" => {
                if args.len() == 3 {
                    if let ExprKind::Var(rn) = &args[0].kind {
                        self.arena_or_closed(rn, line);
                    }
                    let vv = self.expr(&args[1], false);
                    let elem = self.vec_elem_of(&vv.ty, line);
                    let xv = self.expr(&args[2], true);
                    self.coerce_v(&xv, &elem, args[2].line);
                }
                return self.mk(Ty::Unit, BTreeSet::new());
            }
            _ => {}
        }

        if name == "ctx_detach" || name.ends_with("::ctx_detach") {
            let bad = args.len() != 2 || !matches!(&args[1].kind, ExprKind::Str(s) if !s.trim().is_empty());
            if bad {
                self.err_help(
                    line,
                    "E1401",
                    "`ctx_detach` requires a non-empty string literal `reason` so every detachment boundary can be audited (R-CTX-DROP-1)".to_string(),
                    "pass a non-empty string literal as the second argument, e.g. `ctx_detach(ctx, \"outbox\")`",
                );
            }
        }

        if let Some(fn_var) = self.vars.iter().rev().find(|v| v.name == name).cloned() {
            if let Ty::Fn { params, param_vars, ret, effects: _ } = self.resolve(&fn_var.ty) {
                return self.call_fn_var(name, params, param_vars, *ret, args, line);
            }
        }

        let sig = match self.sigs.get(name).cloned() {
            Some(s) => s,
            None => {
                for a in args {
                    self.expr(a, false);
                }
                return self.fresh_v();
            }
        };
        // Lane 111: a generic function with a trait bound may pass its argument on to a trait call (105.12).
        let bounded_generic = sig.tparams.iter().any(|(_, b)| !b.is_empty());
        // A generic function (lane 035 S1): each type parameter becomes a fresh variable, fixed at the end of the body.
        let wrote_types = !explicit.is_empty();
        let mut count_mismatch = false;
        let (sig, inst_vars) = if sig.tparams.is_empty() {
            (sig, None)
        } else {
            let vars: Vec<Ty> = sig.tparams.iter().map(|_| self.fresh()).collect();
            let map: HashMap<String, Ty> = sig.tparams.iter().map(|(n, _)| n.clone()).zip(vars.iter().cloned()).collect();
            let params: Vec<(String, Ty)> = sig.params.iter().map(|(n, t)| (n.clone(), subst_ty(t, &map))).collect();
            // Lane 459 (B-1044, D2): the types written fix the type variables before the arguments are checked, so a clash with an
            // argument is E1401 at the call, and `check_insts` applies the bound, the arena and the `unique` rules to them as to inferred ones.
            if !explicit.is_empty() {
                if explicit.len() != vars.len() {
                    count_mismatch = true;
                    self.err_help(
                        line,
                        "E1403",
                        format!("`{}` takes {} type argument(s), found {}", name, vars.len(), explicit.len()),
                        &format!("write exactly {} type argument(s), or none to let the arguments decide", vars.len()),
                    );
                } else {
                    for (v, t) in vars.iter().zip(&explicit) {
                        // Lane 473 (B-1695, D1): `check_written_regions` already checked the explicit type arguments above;
                        // `conv` reads no region, and the region is not compared with the argument's region.
                        let mut ty = self.conv(&Type { source: crate::parser::strip_explicit_marker(t.source.as_deref()), ..t.clone() }, false, line);
                        // A type parameter met only by `borrow` parameters is bound to the type under the `unique`, as inference does
                        // (`coerce` strips it): `rd[U1](u)` names the instance `rd(u)` finds.
                        let seen: Vec<&Ty> = params.iter().map(|(_, pt)| pt).filter(|pt| vars_in(pt).iter().any(|w| matches!(v, Ty::Var(i) if i == w))).collect();
                        if !seen.is_empty() && seen.iter().all(|pt| matches!(pt, Ty::Borrow(b) if **b == *v)) {
                            if let Ty::Unique(x) = ty {
                                ty = *x;
                            }
                        }
                        self.unify_or_err(v, &ty, line);
                    }
                }
            }
            let ret = subst_ty(&sig.ret, &map);
            let tparams = sig.tparams.clone();
            (Sig { params, ret, tparams: Vec::new(), ..sig }, Some((vars, tparams)))
        };
        if sig.params.len() != args.len() {
            self.err_help(
                line,
                "E1403",
                format!("`{}` takes {} argument(s), found {}", name, sig.params.len(), args.len()),
                &format!("give `{}` exactly {} value(s)", name, sig.params.len()),
            );
        }
        let mut result_srcs = BTreeSet::new();
        let mut result_roots = BTreeSet::new();
        let mut starts = Vec::with_capacity(args.len() + 1);
        // Bytes buffers moved into a `unique` parameter, by argument index and binding id (E0118).
        let mut moved = Vec::new();
        // Buffers changed through a `var` parameter, by argument index and binding id (E0118, R-VAR-4).
        let mut changed = Vec::new();
        // Arguments that are a pure scalar read, evaluated before a `var` argument is changed (R-VAR-4, lane 126).
        let mut pure_args = vec![false; args.len()];
        // lane 129 (U1, U2), lane 294: unique roots lent by an earlier argument (binding id, name); a later argument that moves, changes or assigns one is E0118 (R-VAR-4, nested).
        let vl_mark = self.view_lent.len();
        let mut lent: Vec<(usize, String)> = Vec::new();
        let mut lent_fields: Vec<(Option<usize>, String)> = Vec::new();
        // Lane 504 (B-1294): the roots of the argument values, and the bindings that are arguments by their bare name.
        let mut arg_roots: BTreeSet<usize> = BTreeSet::new();
        let mut arg_heads: Vec<usize> = Vec::new();
        let mut arg_info: Vec<(BTreeSet<usize>, bool)> = Vec::new();
        // Lane 515 (DECISIONS 117.515 D2, D3): the parameters this callee sets a cell through, and the holders given by a bare name so far
        // (argument index, binding id, name).
        let sets_idx: Vec<bool> = self.cell_set_params.get(name).cloned().unwrap_or_default();
        let mut bare_holders: Vec<(usize, usize, String)> = Vec::new();
        // The roots that a lent check already reported in this call: each gets one E0118, so the alias checks below skip them.
        let mut reported: Vec<usize> = Vec::new();
        let mut trait_escape = false;
        // The innermost region of the arguments: a result that can hold a pointer is typed in it (R-REG-2; the callee cannot
        // name a region, so this is the shortest lifetime the result may have).
        let mut arg_region: Option<usize> = None;
        // The type variables of a generic call's type parameters: an argument whose parameter mentions one keeps its regions,
        // so a region type as a type argument is E0202 (`check_insts`).
        let inst_ids: Vec<usize> = inst_vars.as_ref().map(|(vs, _)| vs.iter().filter_map(|v| if let Ty::Var(i) = v { Some(*i) } else { None }).collect()).unwrap_or_default();
        for (i, a) in args.iter().enumerate() {
            starts.push(self.reads.len());
            let from = self.changes.len();
            let errs_before = self.errs.len();
            let pty = sig.params.get(i).map(|p| p.1.clone());
            let var_param = sig.var_params.get(i).copied().unwrap_or(false);
            let borrow_param = matches!(pty, Some(Ty::Borrow(_))) || var_param;
            if var_param {
                // R-VAR-3: a `var` argument is a bare name of a `var` binding or `var` parameter, nothing else.
                let found = match &a.kind {
                    ExprKind::Var(n) => self.vars.iter().rev().find(|v| &v.name == n).map(|v| (v.id, v.is_var || v.is_varparam, v.is_let)),
                    _ => None,
                };
                match found {
                    Some((vid, true, _)) => {
                        changed.push((i, vid));
                        self.note_outer_mutation(vid, a.line);
                    }
                    // A name made with `let` (layer 3 vocabulary): the same E0112 as assigning to it.
                    Some((_, false, true)) => self.err_help(
                        a.line,
                        "E0112",
                        format!("`{}` changes its argument, but that name was made with `let`; only a `var` may be changed (R-VAR-2)", name),
                        "make the name with `var` instead of `let`",
                    ),
                    _ => match &a.kind {
                        ExprKind::Var(n) if self.vars.iter().rev().any(|v| &v.name == n && v.read) => self.err_help(
                            a.line,
                            "E0113",
                            format!("`{n}` is read-only; write `var {n}`"),
                            &format!("write `var {n}`"),
                        ),
                        _ => self.err(
                            a.line,
                            Some("E0113"),
                            format!("`{}` takes a `var` parameter, so the argument must be a bare `var` binding or `var` parameter (R-VAR-3)", name),
                        ),
                    },
                }
            }
            if !borrow_param {
                // A Bytes variable passed by value is moved into the helper (R-OWN-2): remember it for the help line.
                // lane 129: a `dyn` coercion wrapper (`dyn(x)`) hides the name; the moved root is the operand.
                let moved_arg = match &a.kind {
                    ExprKind::Call { name: dn, args: da, .. } if dn == "dyn" && da.len() == 1 => &da[0],
                    _ => a,
                };
                if let ExprKind::Var(n) = &moved_arg.kind {
                    if let Some(v) = self.vars.iter().rev().find(|v| v.name == *n) {
                        let (vid, vty) = (v.id, v.ty.clone());
                        if self.is_bytes_owned(&vty) {
                            self.moved_to_arg.insert(vid);
                            if matches!(pty, Some(Ty::Unique(_))) {
                                moved.push((i, vid));
                            }
                        } else if self.holds_unique(&vty) && matches!(pty, Some(Ty::Unique(_))) {
                            // lane 129 (U2, B-656): a moved unique record or `dyn` is a moved root as a Bytes buffer is (R-VAR-4).
                            moved.push((i, vid));
                        }
                    }
                }
            }
            // The root of a lent argument: a bare name, or the operand of a `dyn` coercion, that holds a unique value (a `unique`
            // record or `dyn`, a Bytes buffer) and is not moved yet, plus any `var` parameter root (B-1325, restrict_08).
            let lends = if borrow_param {
                let mut ls = self.lent_roots(a);
                if var_param {
                    if let ExprKind::Var(n) = &a.kind {
                        if let Some(&(_, vid)) = changed.last().filter(|(ci, _)| *ci == i) {
                            if !self.moved.contains_key(&vid) && !ls.iter().any(|(id, _)| *id == vid) {
                                ls.push((vid, n.clone()));
                            }
                        }
                    }
                }
                ls
            } else {
                Vec::new()
            };
            self.lend_arg = borrow_param && matches!(&a.kind, ExprKind::Call { name: dn, args: da, .. } if dn == "dyn" && da.len() == 1);
            if !borrow_param {
                self.at_field(a, "passing");
            }
            let ps_from = self.param_sets.len();
            let resolved_pty = pty.as_ref().map(|t| self.resolve(t));
            let is_fn_param = self.non_escaping_params.contains(&(name.to_string(), i));
            let v = if is_fn_param {
                let prev_non_esc = self.in_non_escaping_arg;
                let prev_exp = self.expected_fn.take();
                self.in_non_escaping_arg = true;
                if let Some(Ty::Fn { params, param_vars, ret, effects }) = resolved_pty.clone() {
                    self.expected_fn = Some((params, param_vars, *ret, effects));
                }
                let out = self.expr(a, !borrow_param);
                self.in_non_escaping_arg = prev_non_esc;
                self.expected_fn = prev_exp;
                out
            } else {
                let prev_non_esc = self.in_non_escaping_arg;
                let prev_exp = self.expected_fn.take();
                self.in_non_escaping_arg = false;
                if let Some(Ty::Fn { params, param_vars, ret, effects }) = resolved_pty {
                    self.expected_fn = Some((params, param_vars, *ret, effects));
                }
                let out = self.expr(a, !borrow_param);
                self.in_non_escaping_arg = prev_non_esc;
                self.expected_fn = prev_exp;
                out
            };
            if self.spawned_fn_params.contains(&(name.to_string(), i)) {
                if let Some(reason) = &v.fn_not_send {
                    self.err(
                        a.line,
                        Some("E0403"),
                        format!("{} is not Send, so it cannot be passed to `{}`: {} (R-SND-3)", self.show(&v.ty), name, reason),
                    );
                }
            }
            if sig.idempotent_fn_params.get(i).copied().unwrap_or(false) && !v.fn_is_idemp {
                if let Some((bad_line, msg)) = &v.fn_non_idemp {
                    self.err(*bad_line, Some("E0408"), msg.clone());
                } else {
                    let pname = sig.params.get(i).map(|p| p.0.as_str()).unwrap_or("callback");
                    self.err(
                        a.line,
                        Some("E0408"),
                        format!("argument to `idempotent fn` parameter `{}` of `{}` cannot be verified idempotent (R-SND-8)", pname, name),
                    );
                }
            }
            let var_caps = std::mem::take(&mut self.last_lambda_var_caps);
            for (vid, _) in &var_caps {
                changed.push((i, *vid));
                self.root_check(*vid, "changed", a.line);
                self.changes.push((*vid, "changed"));
            }
            if let ExprKind::Var(vn) = &a.kind {
                if let Some(caps) = self.tmp_lam_caps.get(vn).cloned() {
                    for (vid, _) in caps {
                        changed.push((i, vid));
                        self.root_check(vid, "changed", a.line);
                        self.changes.push((vid, "changed"));
                    }
                }
            }
            // Lane 899b (B-1834): an argument that is a buffer, a string or a scalar gives the callee no `Cell` to set, so its roots are
            // not roots the callee may set through.
            if !self.no_cell_leaf(&v.ty) {
                arg_roots.extend(v.roots.iter().copied());
            }
            // An argument that can hold a `Cell` is the holder the callee may set through; any other argument with the same root is a
            // borrow of something inside it (a `get`, a field), and the callee may replace that while it runs.
            let holder_arg = self.holds_cell_in(&v.ty, &mut HashSet::new());
            arg_info.push((v.roots.clone(), holder_arg));
            if let (ExprKind::Var(n), true) = (&a.kind, holder_arg) {
                arg_heads.extend(self.vars.iter().rev().find(|x| &x.name == n).map(|x| x.id));
                if let Some(x) = self.vars.iter().rev().find(|x| &x.name == n) {
                    bare_holders.push((i, x.id, n.clone()));
                }
            }
            // Lane 515 (D2): a holder lent by its bare name by an earlier argument, set through by a call inside this one: the callee would
            // read the holder as it was before the set (the engines would differ), so the call is refused.
            for k in ps_from..self.param_sets.len() {
                let (root, by) = self.param_sets[k].clone();
                // Lane 897 (B-1984): a holder is the same holder by its roots, so a `borrow[s]` name of `s` counts as `s`.
                if let Some((_, _, hn)) = bare_holders.iter().find(|(bi, id, _)| *bi < i && (*id == root || arg_info.get(*bi).is_some_and(|(r, _)| r.contains(&root)))) {
                    if !reported.contains(&root) {
                        reported.push(root);
                        self.emit_e0118(root, a.line, None, format!("`{}` is set through its cell by `{}` while it is passed in another argument of the same call (R-VAR-4)", hn, by));
                    }
                }
            }
            // Lane 515 (D3): a holder that the callee sets through must be a name of the caller's own: a field path, a block or a call
            // result is a copy for the engines, and the set would be lost.
            let let_borrow = match &a.kind {
                ExprKind::Var(n) => self.vars.iter().rev().find(|x| &x.name == n).is_some_and(|x| !x.is_param && matches!(self.resolve(&x.ty), Ty::Borrow(_))),
                _ => false,
            };
            if sets_idx.get(i).copied().unwrap_or(false) && let_borrow {
                self.err_help(
                    a.line,
                    "E0118",
                    format!("a `let` borrow of a holder is passed to `{}`, which sets a cell through its parameter; the argument must be a name of the caller's own holder (R-REG-5, R-VAR-4)", name),
                    "pass the holder's own name, or the `borrow` parameter itself",
                );
            }
            // Lane 917 (B-2194): a `borrow` parameter of a trait or impl method (`borrow self` included) passed to a callee that sets through
            // it: the engines do not pass a method's receiver or parameter in/out (`cell_set_params` skips methods), so the interpreter
            // and `--run-mir` lose the set and C frees what a live view reads. The direct `set` is lane 912's E1401 in `set_method`.
            let method_param = match &a.kind {
                ExprKind::Var(n) if self.cur_is_method => self.vars.iter().rev().find(|x| &x.name == n).is_some_and(|x| x.is_param && matches!(self.resolve(&x.ty), Ty::Borrow(_))),
                _ => false,
            };
            if sets_idx.get(i).copied().unwrap_or(false) && method_param {
                self.err_help(
                    a.line,
                    "E0118",
                    format!("a `borrow` parameter of a trait method is passed to `{}`, which sets a cell through its parameter; the engines do not pass it as an in/out holder, so that write would be lost (R-REG-5, R-VAR-4)", name),
                    "call the setter from a plain function that takes the holder as a `borrow` parameter",
                );
            }
            if sets_idx.get(i).copied().unwrap_or(false) && !matches!(a.kind, ExprKind::Var(_)) {
                let shown = if is_place(a) { format!("`{}`", render_field_path(a)) } else { "an argument that is not a name".to_string() };
                self.err_help(
                    a.line,
                    "E0118",
                    format!("{} is passed to `{}`, which sets a cell through its parameter; the argument must be a name of the caller's own holder (R-REG-5, R-VAR-4)", shown, name),
                    "bind the holder with `let` and pass that name, or set the cell where the holder is made",
                );
            }
            pure_args[i] = !is_fn_param && !borrow_param && matches!(self.resolve(&v.ty), Ty::Int | Ty::Float | Ty::Bool | Ty::Width(_)) && pure_scalar_read(a, &self.sigs);
            self.lend_arg = false;
            // A lent root stays borrowed for the whole call: an argument after the lend that moves, changes or assigns it is E0118.
            self.lent_check(&mut lent, &mut reported, from, name, a.line);
            if self.errs.len() == errs_before {
                // User calls allow `?` after a lent field read (e.g. `leak_576` control `tmp576_ctl_b1888`), while read builtins
                // (`bytes_call`, `host_call`) refuse `?` too; `return`/`break`/`continue` in a later arg remain E0118 (`c22c`).
                if let (Some((fid, field)), Some(exit)) = (lent_fields.first(), early_exit_in(a).filter(|e| *e != "?")) {
                    let msg = format!("`{}` in a later argument of `{}` may exit early while field read `{}` is lent (R-VAR-4)", exit, name, field);
                    let help = format!("evaluate the `{}` expression in a `let` before calling `{}`", exit, name);
                    if let Some(rid) = *fid {
                        self.emit_e0118(rid, a.line, Some(&help), msg);
                    } else {
                        self.err_help(a.line, "E0118", msg, &help);
                    }
                }
            }
            let view = if borrow_param && !var_param { self.view_lends(a, &v) } else { Vec::new() };
            lent.extend(self.lent_kept(lends));
            self.note_view_lent(&view);
            if !view.is_empty() && field_path_root(a).is_some() {
                lent_fields.push((view.first().map(|(id, _)| *id), render_field_path(a)));
            }
            lent.extend(view);
            if self.raw_use(&v, a.line, "passed to a function") {
                continue;
            }
            let vz = self.zonk(&v.ty);
            let vreg = self.arena_in(&vz);
            arg_region = arg_region.max(vreg);
            // Lane 035c (A3): an arena value is not an argument of a trait, `dyn` or registry call, whatever the parameter mode
            // (the impl may send or keep it).
            let indirect = (name.contains("::") && name.contains('[')) || name.ends_with("$call");
            let plain_ty = erase(&vz);
            if let Some(r) = vreg {
                let shown = self.arena_name(r);
                if indirect || bounded_generic {
                    trait_escape = true;
                    self.err_help(
                        a.line,
                        "E0202",
                        format!("a value of arena `{}` is an argument of a trait, `dyn` or registry call; it escapes its arena (R-REG-2, R-TRT-9)", shown),
                        ARENA_REWRITES,
                    );
                    if indirect {
                        continue;
                    }
                } else if !borrow_param && self.holds_arena_memory(&plain_ty) {
                    // R-REG-3: a value of an arena goes to a function only as `borrow` or `var` (second class), or as a copy when
                    // its type holds no arena memory; by value it could be sent, stored or returned, and no signature names it.
                    self.err_help(
                        a.line,
                        "E0202",
                        format!("a value of arena `{}` is passed by value to parameter {} of `{}`; it escapes its arena (R-REG-2)", shown, i + 1, name),
                        ARENA_REWRITES,
                    );
                }
            }
            if let Some(pt) = &pty {
                // B-1479: a `read` `unique dyn T` parameter rejects counted `dyn T` and counted implementors across
                // free functions, trait/impl methods, `dyn` methods, and `StaticCall`s.
                let rud_ok = if sig.read_unique_dyn.get(i).copied().unwrap_or(false) {
                    self.check_read_unique_dyn_arg(&v.ty, pt, a.line)
                } else {
                    true
                };
                if rud_ok {
                    // R-REG-3: the region is erased at a `borrow` or `var` parameter and at a copy; a parameter that mentions a type
                    // parameter keeps it (a region is not a type argument).
                    let generic = vars_in(pt).iter().any(|w| inst_ids.contains(w)) && self.holds_arena_memory(&plain_ty);
                    let pos = match (wrote_types, var_param) {
                        (true, true) => CoercePos::ExplicitVarParam,
                        (false, true) => CoercePos::VarParam,
                        (true, false) => CoercePos::ExplicitParam,
                        (false, false) => CoercePos::Param,
                    };
                    if vreg.is_some() && !generic {
                        let mut plain = v.clone();
                        plain.ty = plain_ty;
                        self.coerce_in(&plain, pt, a.line, pos);
                    } else {
                        self.coerce_in(&v, pt, a.line, pos);
                    }
                }
            }
            if let (Some(rs), Some((pn, _))) = (&sig.ret_src, sig.params.get(i)) {
                if rs == pn {
                    // Structural (lane 012 step 0): an argument that is not a place and has an owned type is a temporary,
                    // whatever the roots say (a block or `if` value, a call result); a later change to when temporaries
                    // are freed cannot turn it into a use-after-free.
                    // A place is a variable or a field chain that ends in one (`r.buf`); `mk().buf` and `R { .. }.buf` are not.
                    let place = is_place(a);
                    // A field read is typed as a borrow, so a field of a temporary is a temporary on its own account.
                    // Lane 571 (B-1855, D2): so is a field of a temporary that a block, `if`, `match` or `arena` argument yields.
                    // B-2203: a field read whose base is a `borrow` (e.g. `getr(r).buf`) is not a temporary (`note_temp_base` skips it).
                    let field_of_temp = !place && self.yields_temp_field(a);
                    let temp = (!place && !matches!(a.kind, ExprKind::Field { .. }) && self.is_bytes_owned(&v.ty))
                        || field_of_temp
                        || (v.roots.is_empty() && !matches!(self.resolve(&v.ty), Ty::Borrow(_)));
                    if matches!(self.resolve(&sig.ret), Ty::Borrow(_)) && temp {
                        self.err_help(
                            a.line,
                            "E0104",
                            format!("`{}` borrows from a temporary, which is freed after the call (R-OWN-3)", name),
                            "bind the buffer with `let` or `var` first",
                        );
                    }
                    result_srcs.extend(v.srcs.iter().cloned());
                    result_roots.extend(v.roots.iter().cloned());
                }
            }
        }
        starts.push(self.reads.len());
        // Lane 515 (D2): the same holder named by two arguments of a call that sets through one of them.
        for (i, root, hn) in &bare_holders {
            // Lane 897 (B-1984): compare roots, not binding ids: a `borrow[s]` name of `s` holds the root `s`, so it is the same holder.
            let holder_roots: BTreeSet<usize> = arg_info.get(*i).map_or_else(BTreeSet::new, |(r, _)| r.clone()).into_iter().chain([*root]).collect();
            let twice = arg_info.iter().enumerate().any(|(j, (r, h))| j != *i && *h && r.iter().any(|x| holder_roots.contains(x)));
            if sets_idx.get(*i).copied().unwrap_or(false) && twice && !reported.contains(root) {
                reported.push(*root);
                self.emit_e0118(*root, line, None, format!("`{}` is set through its cell by `{}` while it is passed in another argument of the same call (R-VAR-4)", hn, name));
            }
        }
        // Lane 515: the holders this call sets a cell through, for an enclosing call whose earlier argument lent one by its name.
        for (i, root, _) in &bare_holders {
            if sets_idx.get(*i).copied().unwrap_or(false) {
                self.param_sets.push((*root, name.to_string()));
            }
        }
        // The views an argument lent end with the call (lane 504): a later call does not inherit them.
        self.view_lent.truncate(vl_mark);
        for idx_a in 0..changed.len() {
            let (i1, r1) = changed[idx_a];
            for &(i2, r2) in &changed[idx_a + 1..] {
                if r1 == r2 && i1 != i2 && !reported.contains(&r1) {
                    reported.push(r1);
                    let rname = self.vars.iter().find(|v| v.id == r1).map(|v| v.name.clone()).unwrap_or_default();
                    self.emit_e0118(
                        r1,
                        line,
                        None,
                        format!("`{}` is captured as `var` or changed in multiple arguments of `{}` (R-VAR-4)", rname, name),
                    );
                }
            }
        }
        for &(m, root) in &changed {
            if !reported.contains(&root) {
                self.alias_check(name, "changed", root, m, &starts, &pure_args, line);
            }
        }
        // The callee changes its `var` arguments when it runs, after every argument: an enclosing call that lends one sees it (lane 294).
        self.changes.extend(changed.iter().map(|&(_, root)| (root, "changed")));
        // Lane 504 (B-1294, D1): a callee that may `set` a cell field replaces what an earlier `get` lent, as the written `set` does.
        if self.sets_a_cell(name) && !trait_escape {
            for &root in &arg_roots {
                // Only a root whose value can hold a `Cell` is one the callee can `set` through (a buffer root is not).
                let Some(root_var) = self.vars.iter().find(|v| v.id == root) else { continue };
                if !self.holds_cell_in(&root_var.ty, &mut HashSet::new()) {
                    continue;
                }
                let root_name = root_var.name.clone();
                let borrow = self.vars.iter().find(|v| v.roots.contains(&root) && !arg_heads.contains(&v.id) && self.borrow_live(v.id)).map(|v| v.name.clone());
                let live = borrow.is_some();
                let did_err = if let Some(h) = borrow.filter(|_| !reported.contains(&root)) {
                    let before = self.errs.len();
                    self.emit_e0118(root, line, None, format!("`{}` is set through its cell by `{}` while the borrow `{}` of it is in scope (R-VAR-4)", root_name, name, h));
                    self.errs.len() > before
                } else if !live && !reported.contains(&root) && arg_info.iter().any(|(r, h)| *h && r.contains(&root)) && arg_info.iter().any(|(r, h)| !*h && r.contains(&root)) {
                    // The borrow is an argument of this very call (`both(z, s)`, `both(s.b.get(), s)`): it is read by the callee after
                    // the callee's own `set`, and no later statement needs to read it.
                    let before = self.errs.len();
                    self.emit_e0118(root, line, None, format!("`{}` is set through its cell by `{}` while a borrow of it is passed in another argument of the same call (R-VAR-4)", root_name, name));
                    self.errs.len() > before
                } else {
                    false
                };
                let idx = self.changes.len();
                self.set_by.insert(idx, name.to_string());
                if did_err {
                    self.cell_set_reported.insert(idx);
                }
                self.changes.push((root, "set through its cell"));
            }
        }
        for (m, root) in moved {
            if !reported.contains(&root) {
                self.alias_check(name, "moved", root, m, &starts, &[], line);
            }
        }
        // A call whose type-argument count is wrong keeps the site as written, so the second check pass reports E1403 again.
        if let (Some(site), Some((vars, tparams)), false) = (inst_site, inst_vars, count_mismatch) {
            self.pending_insts.push(PendingInst { callee: name.to_string(), site, vars, tparams, line, explicit: wrote_types });
        }
        // A result that can hold a pointer is in the innermost region of its arguments (R-REG-2).
        let ret = match arg_region {
            Some(r) => self.put_region(&sig.ret, r, false),
            None => sig.ret.clone(),
        };
        if let Some(el) = self.broadcast_elem_ty(&ret) {
            if self.ty_open(&el) {
                self.bcast_sites.push((el, line));
            } else {
                self.send_check(&el, line, "sent over Broadcast");
            }
        }
        let mut out = self.mk(ret, result_srcs);
        out.roots = result_roots;
        out
    }

    fn call_fn_var(&mut self, name: &str, params: Vec<Ty>, param_vars: Vec<bool>, ret: Ty, args: &[Expr], line: usize) -> V {
        let is_once = self.vars.iter().rev().find(|v| v.name == name).is_some_and(|v| v.fn_once);
        self.var_use(name, is_once, line);
        if params.len() != args.len() {
            self.err_help(
                line,
                "E1403",
                format!("`{}` takes {} argument(s), found {}", name, params.len(), args.len()),
                &format!("give `{}` exactly {} value(s)", name, params.len()),
            );
        }
        let mut starts = Vec::with_capacity(args.len() + 1);
        let mut moved = Vec::new();
        let mut changed = Vec::new();
        let mut pure_args = vec![false; args.len()];
        let vl_mark = self.view_lent.len();
        let mut lent: Vec<(usize, String)> = Vec::new();
        let mut reported: Vec<usize> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            starts.push(self.reads.len());
            let from = self.changes.len();
            let pty = params.get(i).cloned();
            let var_param = param_vars.get(i).copied().unwrap_or(false);
            let borrow_param = matches!(pty, Some(Ty::Borrow(_))) || var_param;
            if var_param {
                let found = match &a.kind {
                    ExprKind::Var(n) => self.vars.iter().rev().find(|v| &v.name == n).map(|v| (v.id, v.is_var || v.is_varparam, v.is_let)),
                    _ => None,
                };
                match found {
                    Some((vid, true, _)) => {
                        changed.push((i, vid));
                        self.note_outer_mutation(vid, a.line);
                    }
                    Some((_, false, true)) => self.err_help(
                        a.line,
                        "E0112",
                        format!("`{}` changes its argument, but that name was made with `let`; only a `var` may be changed (R-VAR-2)", name),
                        "make the name with `var` instead of `let`",
                    ),
                    _ => self.err(
                        a.line,
                        Some("E0113"),
                        format!("`{}` takes a `var` parameter, so the argument must be a bare `var` binding or `var` parameter (R-VAR-3)", name),
                    ),
                }
            }
            if !borrow_param {
                if let ExprKind::Var(n) = &a.kind {
                    if let Some(v) = self.vars.iter().rev().find(|v| v.name == *n) {
                        let (vid, vty) = (v.id, v.ty.clone());
                        if self.is_bytes_owned(&vty) || (self.holds_unique(&vty) && matches!(pty, Some(Ty::Unique(_)))) {
                            moved.push((i, vid));
                        }
                    }
                }
            }
            let lends = if borrow_param {
                let mut ls = self.lent_roots(a);
                if var_param {
                    if let ExprKind::Var(n) = &a.kind {
                        if let Some(&(_, vid)) = changed.last().filter(|(ci, _)| *ci == i) {
                            if !self.moved.contains_key(&vid) && !ls.iter().any(|(id, _)| *id == vid) {
                                ls.push((vid, n.clone()));
                            }
                        }
                    }
                }
                ls
            } else {
                Vec::new()
            };
            if !borrow_param {
                self.at_field(a, "passing");
            }
            let v = self.expr(a, !borrow_param);
            pure_args[i] = !borrow_param && matches!(self.resolve(&v.ty), Ty::Int | Ty::Float | Ty::Bool | Ty::Width(_)) && pure_scalar_read(a, &self.sigs);
            self.lent_check(&mut lent, &mut reported, from, name, a.line);
            let view = if borrow_param && !var_param { self.view_lends(a, &v) } else { Vec::new() };
            lent.extend(self.lent_kept(lends));
            self.note_view_lent(&view);
            lent.extend(view);
            if let Some(pt) = &pty {
                let pos = if var_param { CoercePos::VarParam } else { CoercePos::Param };
                self.coerce_in(&v, pt, a.line, pos);
            }
        }
        starts.push(self.reads.len());
        self.view_lent.truncate(vl_mark);
        for &(m, root) in &changed {
            if !reported.contains(&root) {
                self.alias_check(name, "changed", root, m, &starts, &pure_args, line);
            }
        }
        self.changes.extend(changed.iter().map(|&(_, root)| (root, "changed")));
        for (m, root) in moved {
            if !reported.contains(&root) {
                self.alias_check(name, "moved", root, m, &starts, &[], line);
            }
        }
        self.mk(ret, BTreeSet::new())
    }

    fn note_outer_mutation(&mut self, id: usize, _line: usize) {
        let var_info = self.vars.iter().rev().find(|v| v.id == id).map(|v| (v.name.clone(), v.ty.clone(), v.is_var || v.is_varparam));
        let Some((name, ty, is_var)) = var_info else { return };
        for scope in &mut self.capture_stack {
            if id <= scope.outer_fn_id_max {
                if let Some(entry) = scope.captures.get_mut(&id) {
                    entry.mutated = true;
                } else {
                    scope.captures.insert(
                        id,
                        CaptureEntry {
                            id,
                            name: name.clone(),
                            ty: ty.clone(),
                            is_var,
                            moved: false,
                            mutated: true,
                            once_fn: false,
                            consumed_in_body: false,
                        },
                    );
                }
            }
        }
    }

    fn is_unique_kind_ty(&self, t: &Ty) -> bool {
        self.is_moved_ty(t) || self.holds_unique(t) || matches!(self.resolve(t), Ty::Dyn(_))
    }

    fn check_lambda(&mut self, _lam_name: &str, args: &[Expr], inst: &InstSite, line: usize) -> V {
        let escaping = !self.in_non_escaping_arg;
        let Some(Expr { kind: ExprKind::Block(b), .. }) = args.first() else {
            return self.fresh_v();
        };
        let mut param_info: Vec<(String, Option<Type>, usize)> = Vec::new();
        for s in &b.stmts {
            if let Stmt::Let { name, ty, value, line: pline } = s {
                if let ExprKind::Call { name: pn, .. } = &value.kind {
                    if pn.starts_with("__lam_param#") {
                        param_info.push((name.clone(), ty.clone(), *pline));
                    }
                }
            }
        }
        let exp_fn = self.expected_fn.take().or_else(|| {
            inst.borrow()
                .as_ref()
                .and_then(|v| v.first())
                .filter(|t| t.name == "fn")
                .map(|ft| {
                    if let Ty::Fn { params, param_vars, ret, effects } = self.conv(ft, true, line) {
                        (params, param_vars, *ret, effects)
                    } else {
                        (Vec::new(), Vec::new(), self.fresh(), Vec::new())
                    }
                })
        });
        let mut param_tys = Vec::with_capacity(param_info.len());
        let mut param_vars = Vec::with_capacity(param_info.len());
        let ret_ty;
        let effs;
        if let Some((ep, epv, er, ee)) = exp_fn {
            if ep.len() != param_info.len() {
                self.err_help(
                    line,
                    "E1403",
                    format!("closure has {} parameter(s), expected {}", param_info.len(), ep.len()),
                    &format!("write {} closure parameter(s)", ep.len()),
                );
            }
            for (i, (_, p_ast, pline)) in param_info.iter().enumerate() {
                let exp_p = ep.get(i).cloned().unwrap_or_else(|| self.fresh());
                let exp_pv = epv.get(i).copied().unwrap_or(false);
                if let Some(t) = p_ast {
                    if t.name == "var" {
                        param_vars.push(true);
                        let inner = t.args.first().cloned().unwrap_or(Type { name: String::new(), args: vec![], source: None, region: None });
                        let pt = if inner.name == "Slice" && !inner.args.is_empty() {
                            self.conv_typed_slice(&inner, *pline, true)
                        } else {
                            self.conv(&inner, true, *pline)
                        };
                        if !exp_pv && i < ep.len() {
                            self.err(*pline, Some("E0106"), "closure parameter written as `var`, but expected function type is not `var`".to_string());
                        }
                        self.unify_or_err(&pt, &exp_p, *pline);
                        param_tys.push(exp_p);
                    } else {
                        param_vars.push(false);
                        let mut pt = self.conv(t, true, *pline);
                        if matches!(self.resolve(&exp_p), Ty::Borrow(_))
                            && !matches!(self.resolve(&pt), Ty::Borrow(_))
                            && t.name != "own"
                            && self.is_unique_kind_ty(&pt)
                        {
                            pt = Ty::Borrow(Box::new(pt));
                        }
                        if exp_pv && i < ep.len() {
                            self.err(*pline, Some("E0106"), "expected closure parameter to be `var`".to_string());
                        }
                        self.unify_or_err(&pt, &exp_p, *pline);
                        param_tys.push(exp_p);
                    }
                } else {
                    param_vars.push(exp_pv);
                    param_tys.push(exp_p);
                }
            }
            ret_ty = er;
            effs = ee;
        } else {
            for (_, p_ast, pline) in &param_info {
                if let Some(t) = p_ast {
                    if t.name == "var" {
                        param_vars.push(true);
                        let inner = t.args.first().cloned().unwrap_or(Type { name: String::new(), args: vec![], source: None, region: None });
                        let pt = if inner.name == "Slice" && !inner.args.is_empty() {
                            self.conv_typed_slice(&inner, *pline, true)
                        } else {
                            self.conv(&inner, true, *pline)
                        };
                        param_tys.push(pt);
                    } else {
                        param_vars.push(false);
                        param_tys.push(self.conv(t, true, *pline));
                    }
                } else {
                    param_vars.push(false);
                    param_tys.push(self.fresh());
                }
            }
            ret_ty = self.fresh();
            effs = Vec::new();
        }
        let body_expr = b.tail.as_deref();
        let body_has_try = body_expr.is_some_and(expr_has_top_level_try);
        let saved_ret = std::mem::replace(&mut self.cur_ret, ret_ty.clone());
        let saved_ret_src = self.cur_ret_src.take();
        let saved_is_result = self.cur_is_result;
        let saved_try_stack = std::mem::take(&mut self.try_stack);
        let saved_try_scope = std::mem::take(&mut self.try_scope);
        let saved_try_moves = std::mem::take(&mut self.try_moves);
        let saved_try_open_moves = std::mem::take(&mut self.try_open_moves);
        let saved_hold = std::mem::replace(&mut self.hold, 0);
        let saved_lift = std::mem::replace(&mut self.lift, 0);
        let saved_temps = std::mem::take(&mut self.temps);
        let saved_held = std::mem::take(&mut self.held);
        let var_mark = self.vars.len();
        let mut pushed_try = false;
        let resolved_ret = self.resolve(&ret_ty);
        if matches!(resolved_ret, Ty::Result(..)) {
            self.cur_is_result = true;
            self.try_stack.push((ret_ty.clone(), var_mark));
            self.try_scope.push(self.regions.last().copied());
            self.try_moves.push(Vec::new());
            self.try_open_moves.push(Vec::new());
            pushed_try = true;
        } else if body_has_try && matches!(resolved_ret, Ty::Var(_)) {
            let rt = Ty::Result(Box::new(self.fresh()), Box::new(self.fresh()));
            self.unify(&ret_ty, &rt);
            self.cur_ret = rt.clone();
            self.cur_is_result = true;
            self.try_stack.push((rt, var_mark));
            self.try_scope.push(self.regions.last().copied());
            self.try_moves.push(Vec::new());
            self.try_open_moves.push(Vec::new());
            pushed_try = true;
        } else {
            self.cur_is_result = false;
        }
        let outer_fn_id_max = self.next_id;
        self.capture_stack.push(LambdaCaptureScope {
            outer_fn_id_max,
            escaping,
            captures: BTreeMap::new(),
            line,
        });
        let log_mark = self.move_log.len();
        for (i, ((pname, _, pline), pty)) in param_info.iter().zip(&param_tys).enumerate() {
            let srcs = if matches!(self.resolve(pty), Ty::Borrow(_)) {
                BTreeSet::from([pname.clone()])
            } else {
                BTreeSet::new()
            };
            self.push_var(pname, pty.clone(), srcs, false, *pline);
            if let Some(v) = self.vars.last_mut() {
                v.is_param = true;
                if param_vars.get(i).copied().unwrap_or(false) {
                    v.is_varparam = true;
                    v.is_var = false;
                }
            }
        }
        let body_v = if let Some(be) = body_expr {
            self.expr(be, true)
        } else {
            self.mk(Ty::Unit, BTreeSet::new())
        };
        self.pop_to(var_mark);
        if pushed_try {
            self.try_stack.pop();
            self.try_scope.pop();
            self.promote_open_moves();
            let exits = self.try_moves.pop().unwrap_or_default();
            let open_exits = self.try_open_moves.pop().unwrap_or_default();
            let mut joined: Option<HashMap<usize, usize>> = (self.resolve(&body_v.ty) != Ty::Never).then(|| self.moved.clone());
            let mut open_joined: Option<HashMap<usize, usize>> = (self.resolve(&body_v.ty) != Ty::Never).then(|| self.open_moved.clone());
            if let Some(first) = joined.clone().or_else(|| exits.first().cloned()) {
                for m in &exits {
                    self.one_path_closes(&first, m, line, "path of this closure");
                }
            }
            for m in exits {
                let acc = joined.get_or_insert_with(HashMap::new);
                for (k, val) in m {
                    acc.entry(k).or_insert(val);
                }
            }
            for m in open_exits {
                let acc = open_joined.get_or_insert_with(HashMap::new);
                for (k, val) in m {
                    acc.entry(k).or_insert(val);
                }
            }
            if let Some(j) = joined {
                let prev = std::mem::replace(&mut self.moved, j);
                self.sync_moved_from(log_mark, &prev);
            }
            if let Some(j) = open_joined {
                self.open_moved = j;
            }
        }
        self.cur_ret = saved_ret;
        self.cur_ret_src = saved_ret_src;
        self.cur_is_result = saved_is_result;
        self.try_stack = saved_try_stack;
        self.try_scope = saved_try_scope;
        self.try_moves = saved_try_moves;
        self.try_open_moves = saved_try_open_moves;
        self.hold = saved_hold;
        self.lift = saved_lift;
        self.temps = saved_temps;
        self.held = saved_held;
        let scope = self.capture_stack.pop().unwrap();
        if matches!(self.resolve(&body_v.ty), Ty::Borrow(_)) {
            self.err(line, Some("E0104"), "a closure cannot return a borrow; return an owned value instead (R-OWN-3)".to_string());
        } else if body_v.lent_field && !body_v.lent_roots.is_empty() {
            self.err(line, Some("E0104"), "a closure cannot return a borrowed unique field; return an owned value instead (R-OWN-3)".to_string());
        } else if let Some(r) = self.arena_in(&body_v.ty) {
            self.err_help(
                line,
                "E0202",
                format!("a value of arena `{}` leaves the closure (R-REG-2)", self.arena_name(r)),
                ARENA_REWRITES,
            );
        } else {
            self.coerce_v(&body_v, &ret_ty, line);
        }
        let captures: Vec<CaptureEntry> = scope.captures.into_values().collect();
        let mut is_once = false;
        let mut not_send_reason: Option<String> = None;
        for cap in &captures {
            let cty = self.zonk(&cap.ty);
            if not_send_reason.is_none() {
                not_send_reason = self.not_send(&cty, &mut HashSet::new());
            }
            if not_send_reason.is_none() {
                if let Some(vr) = self.vars.iter().rev().find(|v| v.id == cap.id) {
                    not_send_reason = vr.fn_not_send.clone();
                }
            }
            if escaping && (cap.moved || cap.once_fn) {
                is_once = true;
                if cap.moved && !self.moved.contains_key(&cap.id) {
                    self.root_check(cap.id, "moved", line);
                    self.mark_moved(cap.id, line);
                    let cap_is_var = self.vars.iter().rev().find(|v| v.id == cap.id).is_some_and(|v| v.is_var);
                    for lm in self.loop_moves.iter_mut().filter(|lm| cap.id <= lm.start_id) {
                        lm.sites.insert((cap.id, line));
                        if !cap_is_var {
                            lm.flagged.insert((cap.id, line));
                        }
                    }
                }
            } else if cap.once_fn {
                is_once = true;
            }
        }
        let non_idemp = self.lambda_non_idemp_reason(b);
        self.last_lambda_var_caps = captures
            .iter()
            .filter(|c| c.mutated && c.is_var)
            .map(|c| (c.id, c.name.clone()))
            .collect();
        self.pending_lambdas.push(PendingLambda {
            inst: inst.clone(),
            line,
            escaping,
            body_has_try,
            param_tys: param_tys.clone(),
            param_vars: param_vars.clone(),
            ret_ty: ret_ty.clone(),
            effects: effs.clone(),
            captures,
        });
        let fn_ty = Ty::Fn {
            params: param_tys,
            param_vars,
            ret: Box::new(ret_ty),
            effects: effs,
        };
        let mut out = self.mk(fn_ty, BTreeSet::new());
        out.fn_once = is_once;
        out.fn_not_send = not_send_reason;
        out.fn_is_idemp = non_idemp.is_none();
        out.fn_non_idemp = non_idemp;
        out
    }

    fn lambda_non_idemp_reason(&self, b: &Block) -> Option<(usize, String)> {
        let out: Option<(usize, String)> = None;
        let mut stack_blocks: Vec<&Block> = vec![b];
        let mut stack_exprs: Vec<&Expr> = Vec::new();
        while !stack_blocks.is_empty() || !stack_exprs.is_empty() {
            if let Some(blk) = stack_blocks.pop() {
                for s in &blk.stmts {
                    match s {
                        Stmt::Let { value, .. }
                        | Stmt::LetPair { value, .. }
                        | Stmt::Var { value, .. }
                        | Stmt::LetFields { value, .. }
                        | Stmt::Assign { value, .. }
                        | Stmt::SetVar { value, .. }
                        | Stmt::Expr(value)
                        | Stmt::Discard(value)
                        | Stmt::Return(value, _) => stack_exprs.push(value),
                        Stmt::IndexAssign { index, value, .. } => {
                            stack_exprs.push(index);
                            stack_exprs.push(value);
                        }
                        Stmt::While { cond, body, .. } => {
                            stack_exprs.push(cond);
                            stack_blocks.push(body);
                        }
                        Stmt::Break(_) | Stmt::Continue(_) => {}
                    }
                }
                if let Some(t) = blk.tail.as_deref() {
                    stack_exprs.push(t);
                }
                continue;
            }
            if let Some(e) = stack_exprs.pop() {
                match &e.kind {
                    ExprKind::Call { name, args, .. } if name.starts_with("__lam#") => {
                        let _ = args;
                    }
                    ExprKind::Call { name, args, .. } => {
                        if let Some(marker) = builtin_marker(name).filter(|_| !self.sigs.contains_key(name)) {
                            if !marker {
                                return Some((e.line, format!("closure calls the builtin `{}`, which is not Idempotent (R-SND-8)", name)));
                            }
                        } else if let Some(vr) = self.vars.iter().rev().find(|v| v.name == *name) {
                            if !vr.fn_is_idemp {
                                return vr.fn_non_idemp.clone().or_else(|| {
                                    Some((e.line, format!("closure calls function value `{}`, which cannot be verified idempotent (R-SND-8)", name)))
                                });
                            }
                        } else if self.sigs.contains_key(name) && !self.idempotent.contains(name) {
                            return Some((e.line, format!("closure calls `{}`, which is not idempotent (R-SND-8)", name)));
                        }
                        for a in args {
                            stack_exprs.push(a);
                        }
                    }
                    ExprKind::Spawn { name, args } => {
                        if self.sigs.contains_key(name) && !self.idempotent.contains(name) {
                            return Some((e.line, format!("closure spawns `{}`, which is not idempotent (R-SND-8)", name)));
                        }
                        for a in args {
                            stack_exprs.push(a);
                        }
                    }
                    ExprKind::Method { recv, name, args, site } => {
                        if let Some(target) = site.borrow().as_ref() {
                            if self.sigs.contains_key(target) && !self.idempotent.contains(target) {
                                return Some((e.line, format!("closure calls `{}`, which is not idempotent (R-SND-8)", target)));
                            }
                        } else if name == "set" || name == "close" || name == "clone" || name == "join" {
                            return Some((e.line, format!("closure calls `.{}()`, which is not idempotent (R-SND-8)", name)));
                        }
                        stack_exprs.push(recv);
                        for a in args {
                            stack_exprs.push(a);
                        }
                    }
                    ExprKind::StaticCall { site, args, .. } => {
                        if let Some(target) = site.borrow().as_ref() {
                            if self.sigs.contains_key(target) && !self.idempotent.contains(target) {
                                return Some((e.line, format!("closure calls `{}`, which is not idempotent (R-SND-8)", target)));
                            }
                        }
                        for a in args {
                            stack_exprs.push(a);
                        }
                    }
                    ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => {
                        for a in args {
                            stack_exprs.push(a);
                        }
                    }
                    ExprKind::Binary { lhs, rhs, .. } => {
                        stack_exprs.push(lhs);
                        stack_exprs.push(rhs);
                    }
                    ExprKind::Neg(x, _)
                    | ExprKind::Not(x)
                    | ExprKind::BitNot(x, _)
                    | ExprKind::Try(x, _)
                    | ExprKind::Field { base: x, .. }
                    | ExprKind::Decode { arg: x, .. } => stack_exprs.push(x),
                    ExprKind::Index { base, index } => {
                        stack_exprs.push(base);
                        stack_exprs.push(index);
                    }
                    ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                        for (_, fe) in fields {
                            stack_exprs.push(fe);
                        }
                    }
                    ExprKind::If { cond, then, els } => {
                        stack_exprs.push(cond);
                        stack_blocks.push(then);
                        if let Some(el) = els {
                            stack_blocks.push(el);
                        }
                    }
                    ExprKind::Match { scrut, arms } => {
                        stack_exprs.push(scrut);
                        for arm in arms {
                            stack_exprs.push(&arm.body);
                        }
                    }
                    ExprKind::Select { .. } => {
                        return Some((e.line, "closure uses `select`, which is not Idempotent (R-SND-8)".to_string()));
                    }
                    ExprKind::Block(inner) | ExprKind::TryBlock(inner) | ExprKind::Arena { block: inner, .. } => {
                        stack_blocks.push(inner);
                    }
                    ExprKind::With { value, body, .. } => {
                        stack_exprs.push(value);
                        stack_blocks.push(body);
                    }
                    _ => {}
                }
            }
        }
        out
    }

    fn finalize_lambdas(&mut self) {
        let pending = std::mem::take(&mut self.pending_lambdas);
        for pl in pending {
            let param_tys: Vec<Ty> = pl.param_tys.iter().map(|t| self.zonk(t)).collect();
            let ret_ty = self.zonk(&pl.ret_ty);
            let fn_ast = self.ty_to_ast_type(&Ty::Fn {
                params: param_tys,
                param_vars: pl.param_vars,
                ret: Box::new(ret_ty),
                effects: pl.effects,
            });
            let mut meta = vec![
                fn_ast,
                Type {
                    name: if pl.body_has_try { "__lam_try".to_string() } else { "__lam_plain".to_string() },
                    args: Vec::new(),
                    source: Some(self.cur_fn.clone()),
                    region: None,
                },
            ];
            let mut rec_caps = Vec::new();
            let mut all_send = true;
            for cap in &pl.captures {
                let cty = self.zonk(&cap.ty);
                if self.not_send(&cty, &mut HashSet::new()).is_some() {
                    all_send = false;
                }
                if all_send {
                    if let Some(vr) = self.vars.iter().rev().find(|v| v.id == cap.id) {
                        if vr.fn_not_send.is_some() {
                            all_send = false;
                        }
                    }
                }
                if pl.escaping && cap.mutated && cap.is_var {
                    self.err(
                        pl.line,
                        Some("E0112"),
                        format!("cannot capture mutable `var` `{}` by reference in an escaping closure (R-VAR-2)", cap.name),
                    );
                }
                let mode_str = if pl.escaping {
                    if cap.moved || cap.once_fn {
                        "move"
                    } else {
                        "copy"
                    }
                } else if cap.mutated && cap.is_var {
                    "var"
                } else if self.plain(&cty) {
                    "copy"
                } else {
                    "borrow"
                };
                rec_caps.push((cap.name.clone(), mode_str.to_string()));
                let inner_ast = self.ty_to_inst_ast_type(&cty);
                let param_ast = match mode_str {
                    "var" => {
                        let base = if inner_ast.name == "var" && inner_ast.args.len() == 1 {
                            inner_ast.args.into_iter().next().unwrap()
                        } else {
                            inner_ast
                        };
                        Type { name: "var".to_string(), args: vec![base], source: Some(mode_str.to_string()), region: None }
                    }
                    "borrow" => {
                        let base = if matches!(inner_ast.name.as_str(), "borrow" | "unique") && inner_ast.args.len() == 1 {
                            inner_ast.args.into_iter().next().unwrap()
                        } else {
                            inner_ast
                        };
                        Type { name: "borrow".to_string(), args: vec![base], source: Some(mode_str.to_string()), region: None }
                    }
                    _ => Type { source: Some(mode_str.to_string()), ..inner_ast },
                };
                meta.push(Type {
                    name: cap.name.clone(),
                    args: vec![param_ast],
                    source: Some(mode_str.to_string()),
                    region: None,
                });
            }
            self.capture_records.push(CaptureRecord {
                line: pl.line,
                escaping: pl.escaping,
                captures: rec_caps,
                is_send: all_send,
            });
            *pl.inst.borrow_mut() = Some(meta);
        }
    }

    /// Lane 571 (B-1855, D2): whether `e` is a field read whose base was recorded as a temporary (`temp_facts.temp_bases`)
    /// or a block, `if`, `match` or `arena` block one of whose values is one, so a wrapper that yields a temporary's field is a
    /// temporary too. B-2203: a field read through a `borrow` call (`getr(r).buf`) is not recorded in `temp_bases` and is accepted.
    fn yields_temp_field(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Field { base, .. } => {
                self.temp_facts.temp_bases.contains(&crate::tailcall::key(base)) || self.yields_temp_field(base)
            }
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } => b.tail.as_deref().is_some_and(|t| self.yields_temp_field(t)),
            ExprKind::If { then, els, .. } => {
                then.tail.as_deref().is_some_and(|t| self.yields_temp_field(t))
                    || els.as_ref().and_then(|b| b.tail.as_deref()).is_some_and(|t| self.yields_temp_field(t))
            }
            ExprKind::Match { arms, .. } => arms.iter().any(|a| self.yields_temp_field(&a.body)),
            ExprKind::Select { arms, .. } => arms.iter().any(|a| self.yields_temp_field(&a.body)),
            _ => false,
        }
    }

    /// Whether `e` is a field read (`x.a`, `self.a.b`, `f(x).a`, a field of a temporary) or a block, `if` or `match` one
    /// of whose values is one (lane 295, B-648): the value `own` would convert is then a part of its owner.
    fn reads_a_field(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Field { .. } => true,
            ExprKind::Block(b) => b.tail.as_deref().is_some_and(Self::reads_a_field),
            ExprKind::If { then, els, .. } => {
                then.tail.as_deref().is_some_and(Self::reads_a_field)
                    || els.as_ref().and_then(|b| b.tail.as_deref()).is_some_and(Self::reads_a_field)
            }
            ExprKind::Match { arms, .. } => arms.iter().any(|a| Self::reads_a_field(&a.body)),
            ExprKind::Select { arms, .. } => arms.iter().any(|a| Self::reads_a_field(&a.body)),
            _ => false,
        }
    }

    /// Whether a value of this type can hold a pointer to an arena buffer: a buffer, a `dyn`, a cell, a borrow, a holder
    /// field, a type variable (unknown is conservative), or a type with one of those inside. A struct or enum whose fields
    /// are all scalars cannot (lane 035c, A5).
    fn holds_pointer(&self, t: &Ty) -> bool {
        self.holds_pointer_in(t, &mut HashSet::new())
    }

    /// Whether a value of this type holds a `Bytes` buffer or a `unique` value anywhere inside (lane 035c, A2).
    fn holds_unique(&self, t: &Ty) -> bool {
        self.holds_unique_in(t, &mut HashSet::new())
    }

    /// Whether a value of this type can hold arena memory or an arena handle (DECISIONS 103.79, 106.3): `holds_unique`,
    /// or an `arena` handle, a `dyn`, a type parameter or an unresolved type anywhere inside (unknown is conservative).
    fn holds_arena_memory(&self, t: &Ty) -> bool {
        self.holds_unique(t) || self.holds_arena_in(t, &mut HashSet::new())
    }

    fn holds_arena_in(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Int | Ty::Float | Ty::Width(_) | Ty::Bool | Ty::Str | Ty::Unit | Ty::Never => false,
            Ty::Var(_) | Ty::Param(_) | Ty::Dyn(_) | Ty::Cell(_) | Ty::Fn { .. } => true,
            Ty::Unique(x) | Ty::Borrow(x) | Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::At(x, _) => self.holds_arena_in(&x, seen),
            Ty::Result(e, x) => self.holds_arena_in(&e, seen) || self.holds_arena_in(&x, seen),
            Ty::Named(n, args) => {
                if n == "arena" || args.iter().any(|a| self.holds_arena_in(a, seen)) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                self.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| self.holds_arena_in(ft, seen)))
                    || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_arena_in(p, seen))))
            }
        }
    }

    /// Whether a value of this type holds a join handle anywhere inside (lane 460b). Kept apart from `holds_unique`, which
    /// decides regions, moves and owning results for every user of it; only `own` of a borrow asks this.
    fn holds_handle(&self, t: &Ty) -> bool {
        self.holds_handle_in(t, &mut HashSet::new())
    }

    /// Whether a value of this type holds a `Cell` anywhere inside (lane 504): a `set` through a root of this type is possible.
    fn holds_cell_in(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Cell(_) => true,
            Ty::At(x, _) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) => self.holds_cell_in(&x, seen),
            Ty::Result(e, x) => self.holds_cell_in(&e, seen) || self.holds_cell_in(&x, seen),
            Ty::Named(n, args) => {
                if args.iter().any(|a| self.holds_cell_in(a, seen)) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                self.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| self.holds_cell_in(ft, seen)))
                    || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_cell_in(p, seen))))
            }
            _ => false,
        }
    }

    fn holds_handle_in(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Handle(_) => true,
            Ty::At(x, _) | Ty::Unique(x) | Ty::Borrow(x) | Ty::Cell(x) | Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) => self.holds_handle_in(&x, seen),
            Ty::Result(e, x) => self.holds_handle_in(&e, seen) || self.holds_handle_in(&x, seen),
            Ty::Named(n, args) => {
                if args.iter().any(|a| self.holds_handle_in(a, seen)) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                self.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| self.holds_handle_in(ft, seen)))
                    || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_handle_in(p, seen))))
            }
            _ => false,
        }
    }

    fn holds_unique_in(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Unique(_) => true,
            Ty::At(x, _) => self.holds_unique_in(&x, seen),
            // lane 129 (U1): a `borrow dyn` may be lent from a `unique dyn` any number of times now, so `own(d)` of one would
            // share the implementor's buffers with a counted copy (the type does not say which mode it was lent from).
            Ty::Dyn(_) => true,
            Ty::Borrow(x) | Ty::Cell(x) | Ty::Channel(x) | Ty::Sender(x) | Ty::Receiver(x) | Ty::Handle(x) => self.holds_unique_in(&x, seen),
            Ty::Result(e, x) => self.holds_unique_in(&e, seen) || self.holds_unique_in(&x, seen),
            Ty::Option(x) => self.holds_unique_in(&x, seen),
            Ty::Vec(_) | Ty::Slice(_) => true,
            Ty::Named(n, args) => {
                if n == "Bytes" || self.is_unique_name(&n) || args.iter().any(|a| self.holds_unique_in(a, seen)) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                self.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| self.holds_unique_in(ft, seen)))
                    || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_unique_in(p, seen))))
            }
            _ => false,
        }
    }

    fn holds_pointer_in(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Int | Ty::Float | Ty::Width(_) | Ty::Bool | Ty::Str | Ty::Unit | Ty::Never => false,
            Ty::At(x, _) => self.holds_pointer_in(&x, seen),
            Ty::Named(n, args) => {
                if n == "arena" {
                    return true;
                }
                if args.iter().any(|a| self.holds_pointer_in(a, seen)) {
                    return true;
                }
                if n == "Bytes" || !seen.insert(n.clone()) {
                    return n == "Bytes";
                }
                match self.adts.get(&n) {
                    Some(d) => d.fields.iter().any(|(_, ft)| self.holds_pointer_in(ft, seen)) || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_pointer_in(p, seen)))),
                    None => true,
                }
            }
            Ty::Result(e, x) => self.holds_pointer_in(&e, seen) || self.holds_pointer_in(&x, seen),
            Ty::Option(x) => self.holds_pointer_in(&x, seen),
            Ty::Unique(x) => self.holds_pointer_in(&x, seen),
            _ => true,
        }
    }

    fn spawn(&mut self, name: &str, args: &[Expr], line: usize) -> V {
        if let Some(fn_var) = self.vars.iter().rev().find(|v| v.name == name).cloned() {
            if let Ty::Fn { params, param_vars, ret, effects: _ } = self.resolve(&fn_var.ty) {
                return self.call_fn_var(name, params, param_vars, *ret, args, line);
            }
        }

        let sig = match self.sigs.get(name).cloned() {
            Some(s) => s,
            None => {
                for a in args {
                    self.expr(a, false);
                }
                return self.mk(Ty::Unit, BTreeSet::new());
            }
        };
        let (sig, spawn_inst_vars) = if sig.tparams.is_empty() {
            (sig, None)
        } else {
            let uninferable = sig
                .tparams
                .iter()
                .any(|(tp, _)| !sig.params.iter().any(|(_, pt)| vars_or_params_mention(pt, tp)));
            if uninferable {
                self.err(
                    line,
                    Some("E1402"),
                    format!("`{}` has generic type parameters not inferable from its spawn arguments", name),
                );
                (sig, None)
            } else {
                let vars: Vec<Ty> = sig.tparams.iter().map(|_| self.fresh()).collect();
                let map: HashMap<String, Ty> = sig.tparams.iter().map(|(n, _)| n.clone()).zip(vars.iter().cloned()).collect();
                let params: Vec<(String, Ty)> = sig.params.iter().map(|(n, t)| (n.clone(), subst_ty(t, &map))).collect();
                let ret = subst_ty(&sig.ret, &map);
                let tparams = sig.tparams.clone();
                (Sig { params, ret, tparams: Vec::new(), ..sig }, Some((vars, tparams)))
            }
        };
        if sig.params.len() != args.len() {
            self.err_help(
                line,
                "E1403",
                format!("`{}` takes {} argument(s), found {}", name, sig.params.len(), args.len()),
                &format!("give `{}` exactly {} value(s)", name, sig.params.len()),
            );
        }
        for (i, a) in args.iter().enumerate() {
            let pty = sig.params.get(i).map(|p| p.1.clone());
            let var_param = sig.var_params.get(i).copied().unwrap_or(false);
            let borrow_param = matches!(pty, Some(Ty::Borrow(_))) || var_param;
            let prev_exp = self.expected_fn.take();
            if let Some(Ty::Fn { params, param_vars, ret, effects }) = pty.as_ref().map(|t| self.resolve(t)) {
                self.expected_fn = Some((params, param_vars, *ret, effects));
            }
            let v = self.expr(a, !borrow_param);
            self.expected_fn = prev_exp;
            if let Some(reason) = &v.fn_not_send {
                self.err(
                    a.line,
                    Some("E0403"),
                    format!("{} is not Send, so it cannot be captured by spawn: {} (R-SND-3)", self.show(&v.ty), reason),
                );
            }
            if sig.idempotent_fn_params.get(i).copied().unwrap_or(false) && !v.fn_is_idemp {
                if let Some((bad_line, msg)) = &v.fn_non_idemp {
                    self.err(*bad_line, Some("E0408"), msg.clone());
                } else {
                    let pname = sig.params.get(i).map(|p| p.0.as_str()).unwrap_or("callback");
                    self.err(
                        a.line,
                        Some("E0408"),
                        format!("argument to `idempotent fn` parameter `{}` of `{}` cannot be verified idempotent (R-SND-8)", pname, name),
                    );
                }
            }
            if self.raw_use(&v, a.line, "captured by spawn") {
                continue;
            }
            if let Some(r) = self.arena_in(&v.ty) {
                self.err_help(a.line, "E0202", format!("a value of arena `{}` is captured by spawn (R-REG-2)", self.arena_name(r)), ARENA_REWRITES);
                continue;
            }
            // Lane 035c: the arena itself is not captured by a riverflow either; it is freed at the end of its block.
            if matches!(self.resolve(&v.ty), Ty::Named(ref n, _) if n == "arena") {
                self.err_help(a.line, "E0202", "an arena is captured by spawn; the riverflow may outlive its block (R-REG-2)".to_string(), "pass the buffers the riverflow needs, copied out of the arena");
                continue;
            }
            // A function with a borrow parameter is never spawned, whatever the argument is (R-OWN-3).
            if borrow_param {
                if sig.reads.get(i).copied().unwrap_or(false) {
                    let pn = sig.params[i].0.clone();
                    self.err_help(
                        a.line,
                        "E0103",
                        format!("`{pn}` is only read here; write `own {pn}` to keep it (R-OWN-3)"),
                        &format!("write `own {pn}`"),
                    );
                    continue;
                }
                let what = if var_param { "a var parameter (R-VAR-3)" } else { "a borrow parameter (R-OWN-3)" };
                self.err(a.line, Some("E0103"), format!("spawned `{}` takes {}; a riverflow may outlive the call", name, what));
                continue;
            }
            let vt = self.resolve(&v.ty);
            if matches!(vt, Ty::Borrow(_)) {
                match self.read_src(&v) {
                    Some(n) => self.err_help(
                        a.line,
                        "E0103",
                        format!("`{n}` is only read here; write `own {n}` to keep it (R-OWN-3)"),
                        &format!("write `own {n}`"),
                    ),
                    None => self.err(a.line, Some("E0103"), "a borrow is captured by spawn (R-OWN-3)".to_string()),
                }
            } else if !self.send_check(&v.ty, a.line, "captured by spawn") {
                // reported
            } else if let Some(pt) = &pty {
                self.coerce_in(&v, pt, a.line, CoercePos::Param);
            }
        }
        if let Some((vars, tparams)) = spawn_inst_vars {
            self.pending_spawn_insts.push((name.to_string(), vars, tparams, line));
        }
        // The handle has the spawned function's result type (R-SCP-1).
        let ret = sig.ret.clone();
        self.mk(Ty::Handle(Box::new(ret)), BTreeSet::new())
    }

    /// `race(f, g, ...)` (R-SCP-2): each branch is a function of no arguments, all with one result
    /// type. The result is the first branch to finish; the others are cancelled (R-CAN-1).
    fn race_call(&mut self, args: &[Expr], line: usize) -> V {
        if args.is_empty() {
            self.err(line, Some("E1403"), "`race` takes at least one branch".to_string());
            return self.fresh_v();
        }
        let mut ret: Option<Ty> = None;
        let mut sent_back_bad = false;
        for a in args {
            let sig = match &a.kind {
                ExprKind::Var(f) => self.sigs.get(f).cloned(),
                _ => None,
            };
            let sig = match sig {
                Some(s) => s,
                None => {
                    self.err(a.line, Some("E1402"), "a `race` branch must be a function name".to_string());
                    continue;
                }
            };
            // lane 035 review (B3): a generic function is instantiated only at a direct call, so it is not a branch.
            if !sig.tparams.is_empty() {
                self.err(a.line, Some("E1402"), "a generic function cannot be a `race` branch (lane 035 S1)".to_string());
                continue;
            }
            if !sig.params.is_empty() {
                self.err(a.line, Some("E1403"), "a `race` branch takes no arguments".to_string());
            }
            // Lane 506 (B-1030, R-SND-3): the winner's value crosses back to the caller like a `join` result does.
            if !sent_back_bad {
                sent_back_bad = !self.send_check(&sig.ret, a.line, "returned by a race branch");
            }
            match ret.clone() {
                None => ret = Some(sig.ret.clone()),
                Some(r) => {
                    if !self.unify(&r, &sig.ret) {
                        let (shown, theirs) = (self.show(&r), self.show(&sig.ret));
                        self.err(
                            a.line,
                            Some("E1302"),
                            format!("`race` branches differ in type: {} and {} (R-SCP-2)", shown, theirs),
                        );
                    }
                }
            }
        }
        match ret {
            Some(t) => self.mk(t, BTreeSet::new()),
            None => self.fresh_v(),
        }
    }

    /// `retry(f)` (R-SND-5): only an `idempotent fn` may be retried. It runs `f` once here; the
    /// subset has no failure to retry from (RULE_FINDINGS finding 39).
    /// A generic trait method is called only through its instance, which the monomorphizer makes for free functions
    /// only (lane 035 review, B3): the call is E0601 instead of an unknown function at run time.
    fn generic_trait_method(&mut self, fname: &str, name: &str, line: usize) -> bool {
        let generic = self.sigs.get(fname).is_some_and(|s| !s.tparams.is_empty());
        if generic {
            self.err(line, Some("E0601"), format!("`{}` is a generic trait method, and a generic method cannot be called in this subset (lane 035 S1)", name));
        }
        generic
    }

    fn retry_call(&mut self, args: &[Expr], line: usize) -> V {
        if !self.arity("retry", args, 1, line) {
            return self.fresh_v();
        }
        let f = match &args[0].kind {
            ExprKind::Var(f) => f.clone(),
            _ => {
                self.err(args[0].line, Some("E1402"), "`retry` takes a function name".to_string());
                return self.fresh_v();
            }
        };
        let sig = match self.sigs.get(&f).cloned() {
            Some(s) => s,
            None => {
                self.err(args[0].line, Some("E1402"), format!("unknown function `{}`", f));
                return self.fresh_v();
            }
        };
        if !sig.tparams.is_empty() {
            self.err(args[0].line, Some("E1402"), format!("`{}` is generic, and a generic function cannot be retried (lane 035 S1)", f));
            return self.fresh_v();
        }
        if !self.idempotent.contains(&f) {
            self.err(args[0].line, Some("E0405"), format!("`{}` is not Idempotent, so it cannot be retried (R-SND-5)", f));
        }
        if !sig.params.is_empty() {
            self.err(args[0].line, Some("E1403"), format!("`retry` takes a function of no arguments; `{}` takes {}", f, sig.params.len()));
        }
        self.mk(sig.ret.clone(), BTreeSet::new())
    }

    fn syncx_borrow_from(&mut self, arg_expr: &Expr, v: &V, callee: &str, inner_ty: Ty) -> V {
        let mut out = self.mk(Ty::Borrow(Box::new(inner_ty)), v.srcs.clone());
        let place = is_place(arg_expr);
        let field_of_temp = !place && self.yields_temp_field(arg_expr);
        let temp = (!place && !matches!(arg_expr.kind, ExprKind::Field { .. }) && self.is_bytes_owned(&v.ty))
            || field_of_temp
            || (v.roots.is_empty() && !matches!(self.resolve(&v.ty), Ty::Borrow(_)));
        if temp {
            self.err_help(
                arg_expr.line,
                "E0104",
                format!("`{}` borrows from a temporary, which is freed after the call (R-OWN-3)", callee),
                "bind the value with `let` or `var` first",
            );
        }
        out.roots = v.roots.clone();
        out
    }

    fn check_runtime_syncx_intrinsic(&mut self, name: &str, args: &[Expr], line: usize) -> V {
        let syncx_err = || Ty::Named("SyncxErr".to_string(), Vec::new());
        let syncx_res = |ok: Ty| Ty::Result(Box::new(Ty::Named("SyncxErr".to_string(), Vec::new())), Box::new(ok));
        let strip_named = |this: &Self, t: &Ty, expected: &str| -> Option<Vec<Ty>> {
            match this.without_modes(t) {
                Ty::Named(n, a) if n == expected => Some(a),
                _ => None,
            }
        };
        let expect_named = |this: &mut Self, arg: &V, expected: &str, arity: usize, arg_line: usize| -> Vec<Ty> {
            match strip_named(this, &arg.ty, expected) {
                Some(a) if a.len() == arity => a,
                _ => {
                    let targs: Vec<Ty> = (0..arity).map(|_| this.fresh()).collect();
                    let want = Ty::Named(expected.to_string(), targs.clone());
                    this.unify_or_err(&this.without_modes(&arg.ty), &want, arg_line);
                    targs
                }
            }
        };
        match name {
            "__rt_ctx_clock_ns" | "__rt_ctx_cur_rf_num" | "__rt_drain_state" | "__rt_drain_sig"
            | "__rt_drain_dl_ns" | "__rt_drain_accept_tok" | "__rt_drain_inflight_tok" => {
                let _ = self.arity(name, args, 0, line);
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__rt_ctx_was_canceled" => {
                let _ = self.arity(name, args, 0, line);
                self.mk(Ty::Bool, BTreeSet::new())
            }
            "__rt_drain_wait_chan" => {
                let _ = self.arity(name, args, 0, line);
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__rt_ctx_cancel_new" | "__rt_drain_install" => {
                if self.arity(name, args, 1, line) {
                    let v = self.expr(&args[0], false);
                    self.unify_or_err(&v.ty, &Ty::Int, args[0].line);
                }
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__rt_ctx_cancel_is_fired" => {
                if self.arity(name, args, 1, line) {
                    let v = self.expr(&args[0], false);
                    self.unify_or_err(&v.ty, &Ty::Int, args[0].line);
                }
                self.mk(Ty::Bool, BTreeSet::new())
            }
            "__rt_ctx_cancel_fire" | "__rt_drain_trigger" => {
                if self.arity(name, args, 1, line) {
                    let v = self.expr(&args[0], false);
                    self.unify_or_err(&v.ty, &Ty::Int, args[0].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__rt_ctx_scope_enter" => {
                if self.arity(name, args, 2, line) {
                    for a in args {
                        let v = self.expr(a, false);
                        self.unify_or_err(&v.ty, &Ty::Int, a.line);
                    }
                }
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__rt_ctx_scope_exit" | "__rt_drain_sim_schedule" => {
                if self.arity(name, args, 2, line) {
                    for a in args {
                        let v = self.expr(a, false);
                        self.unify_or_err(&v.ty, &Ty::Int, a.line);
                    }
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__rt_ctx_siphash" => {
                if self.arity(name, args, 4, line) {
                    for a in args {
                        let v = self.expr(a, false);
                        self.unify_or_err(&v.ty, &Ty::Int, a.line);
                    }
                }
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__syncx_vault_new" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], true);
                if let Some(r) = self.arena_in(&v.ty) {
                    self.err_help(args[0].line, "E0202", format!("a value of arena `{}` is stored in `Mutex` (R-REG-2)", self.arena_name(r)), ARENA_REWRITES);
                }
                self.mk(Ty::Named("Mutex".to_string(), vec![v.ty]), BTreeSet::new())
            }
            "__syncx_vault_take" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let m = self.expr(&args[0], false);
                let targs = expect_named(self, &m, "Mutex", 1, args[0].line);
                self.mk(Ty::Option(Box::new(targs[0].clone())), BTreeSet::new())
            }
            "__syncx_vault_put" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(Ty::Unit, BTreeSet::new());
                }
                let m = self.expr(&args[0], false);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &m, "Mutex", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_vault_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let m = self.expr(&args[0], false);
                    let _ = expect_named(self, &m, "Mutex", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_guard_make" => {
                if !self.arity(name, args, 2, line) {
                    return self.fresh_v();
                }
                let m = self.expr(&args[0], false);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &m, "Mutex", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(Ty::Unique(Box::new(Ty::Named("MutexGuard".to_string(), vec![targs[0].clone()]))), BTreeSet::new())
            }
            "__syncx_guard_get" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let g = self.expr(&args[0], false);
                let targs = expect_named(self, &g, "MutexGuard", 1, args[0].line);
                self.syncx_borrow_from(&args[0], &g, name, targs[0].clone())
            }
            "__syncx_guard_set" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(Ty::Unit, BTreeSet::new());
                }
                let g = self.expr(&args[0], false);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &g, "MutexGuard", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_guard_release" => {
                if !self.arity(name, args, 1, line) {
                    return self.mk(syncx_res(Ty::Unit), BTreeSet::new());
                }
                let g = self.expr(&args[0], true);
                let _ = expect_named(self, &g, "MutexGuard", 1, args[0].line);
                self.mk(syncx_res(Ty::Unit), BTreeSet::new())
            }
            "__syncx_rcu_new" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let v = self.expr(&args[0], true);
                self.mk(Ty::Named("WatchPair".to_string(), vec![v.ty]), BTreeSet::new())
            }
            "__syncx_rcu_load" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let rx = self.expr(&args[0], false);
                let targs = if let Some(a) = strip_named(self, &rx.ty, "RwSnapshot").filter(|a| a.len() == 1) {
                    a
                } else {
                    expect_named(self, &rx, "WatchRx", 1, args[0].line)
                };
                self.mk(targs[0].clone(), BTreeSet::new())
            }
            "__syncx_rcu_snap" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let w = self.expr(&args[0], false);
                let targs = if let Some(a) = strip_named(self, &w.ty, "WatchRx").filter(|a| a.len() == 1) {
                    a
                } else {
                    expect_named(self, &w, "Watch", 1, args[0].line)
                };
                self.mk(Ty::Named("RwSnapshot".to_string(), vec![targs[0].clone()]), BTreeSet::new())
            }
            "__syncx_rcu_sub" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let tx = self.expr(&args[0], false);
                let targs = expect_named(self, &tx, "WatchTx", 1, args[0].line);
                self.mk(Ty::Named("WatchRx".to_string(), vec![targs[0].clone()]), BTreeSet::new())
            }
            "__syncx_rcu_publish" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(Ty::Int, BTreeSet::new());
                }
                let tx = self.expr(&args[0], false);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &tx, "WatchTx", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__syncx_rcu_seq" | "__syncx_rcu_seen_seq" => {
                if self.arity(name, args, 1, line) {
                    let rx = self.expr(&args[0], false);
                    let _ = expect_named(self, &rx, "WatchRx", 1, args[0].line);
                }
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__syncx_rcu_mark_seen" => {
                if self.arity(name, args, 2, line) {
                    let rx = self.expr(&args[0], false);
                    let seq = self.expr(&args[1], false);
                    let _ = expect_named(self, &rx, "WatchRx", 1, args[0].line);
                    self.unify_or_err(&seq.ty, &Ty::Int, args[1].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_rcu_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let rx = self.expr(&args[0], false);
                    let _ = expect_named(self, &rx, "WatchRx", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_oneshot_new" => {
                let _ = self.arity(name, args, 0, line);
                let t = self.fresh();
                self.mk(Ty::Unique(Box::new(Ty::Named("OneshotPair".to_string(), vec![t]))), BTreeSet::new())
            }
            "__syncx_oneshot_send" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(Ty::Bool, BTreeSet::new());
                }
                let tx = self.expr(&args[0], true);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &tx, "OneshotTx", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(Ty::Bool, BTreeSet::new())
            }
            "__syncx_oneshot_abort" => {
                if self.arity(name, args, 1, line) {
                    let tx = self.expr(&args[0], true);
                    let _ = expect_named(self, &tx, "OneshotTx", 1, args[0].line);
                }
                self.mk(Ty::Bool, BTreeSet::new())
            }
            "__syncx_oneshot_try_recv" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let rx = self.expr(&args[0], false);
                let targs = expect_named(self, &rx, "OneshotRx", 1, args[0].line);
                self.mk(syncx_res(targs[0].clone()), BTreeSet::new())
            }
            "__syncx_oneshot_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let rx = self.expr(&args[0], false);
                    let _ = expect_named(self, &rx, "OneshotRx", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_oneshot_close_rx" => {
                if self.arity(name, args, 1, line) {
                    let rx = self.expr(&args[0], true);
                    let _ = expect_named(self, &rx, "OneshotRx", 1, args[0].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_once_new" => {
                let _ = self.arity(name, args, 0, line);
                let t = self.fresh();
                self.mk(Ty::Named("OnceCell".to_string(), vec![t]), BTreeSet::new())
            }
            "__syncx_once_get" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let c = self.expr(&args[0], false);
                let targs = expect_named(self, &c, "OnceCell", 1, args[0].line);
                self.mk(Ty::Option(Box::new(targs[0].clone())), BTreeSet::new())
            }
            "__syncx_once_start" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let c = self.expr(&args[0], false);
                let targs = expect_named(self, &c, "OnceCell", 1, args[0].line);
                self.mk(Ty::Option(Box::new(Ty::Named("OnceAcquire".to_string(), vec![targs[0].clone()]))), BTreeSet::new())
            }
            "__syncx_once_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let c = self.expr(&args[0], false);
                    let _ = expect_named(self, &c, "OnceCell", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_once_commit" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(syncx_res(Ty::Unit), BTreeSet::new());
                }
                let tk = self.expr(&args[0], true);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &tk, "OnceTicket", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(syncx_res(Ty::Unit), BTreeSet::new())
            }
            "__syncx_once_abort" => {
                if self.arity(name, args, 1, line) {
                    let tk = self.expr(&args[0], true);
                    let _ = expect_named(self, &tk, "OnceTicket", 1, args[0].line);
                }
                self.mk(syncx_res(Ty::Unit), BTreeSet::new())
            }
            "__syncx_bcast_new" => {
                if self.arity(name, args, 1, line) {
                    let cap = self.expr(&args[0], false);
                    self.unify_or_err(&cap.ty, &Ty::Int, args[0].line);
                }
                let t = self.fresh();
                if self.ty_open(&t) {
                    self.bcast_sites.push((t.clone(), line));
                } else {
                    self.send_check(&t, line, "sent over Broadcast");
                }
                self.mk(Ty::Unique(Box::new(Ty::Named("BroadcastPair".to_string(), vec![t]))), BTreeSet::new())
            }
            "__syncx_bcast_sub" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let tx = self.expr(&args[0], false);
                let targs = expect_named(self, &tx, "BroadcastTx", 1, args[0].line);
                self.mk(Ty::Unique(Box::new(Ty::Named("BroadcastRx".to_string(), vec![targs[0].clone()]))), BTreeSet::new())
            }
            "__syncx_bcast_send" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(Ty::Int, BTreeSet::new());
                }
                let tx = self.expr(&args[0], false);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &tx, "BroadcastTx", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(Ty::Int, BTreeSet::new())
            }
            "__syncx_bcast_close" => {
                if self.arity(name, args, 1, line) {
                    let tx = self.expr(&args[0], false);
                    let _ = expect_named(self, &tx, "BroadcastTx", 1, args[0].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_bcast_try_recv" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let rx = self.expr(&args[0], false);
                let targs = expect_named(self, &rx, "BroadcastRx", 1, args[0].line);
                self.mk(syncx_res(targs[0].clone()), BTreeSet::new())
            }
            "__syncx_bcast_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let rx = self.expr(&args[0], false);
                    let _ = expect_named(self, &rx, "BroadcastRx", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_pool_new" => {
                if self.arity(name, args, 3, line) {
                    let cap = self.expr(&args[0], false);
                    self.unify_or_err(&cap.ty, &Ty::Int, args[0].line);
                    let ttl = self.expr(&args[1], false);
                    self.unify_or_err(&ttl.ty, &Ty::Int, args[1].line);
                    let clean = self.expr(&args[2], false);
                    self.unify_or_err(&clean.ty, &Ty::Bool, args[2].line);
                }
                let t = self.fresh();
                self.mk(Ty::Named("Pool".to_string(), vec![t]), BTreeSet::new())
            }
            "__syncx_pool_acquire" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let p = self.expr(&args[0], false);
                let targs = expect_named(self, &p, "Pool", 1, args[0].line);
                self.mk(syncx_res(Ty::Named("PoolAcquire".to_string(), vec![targs[0].clone()])), BTreeSet::new())
            }
            "__syncx_pool_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let p = self.expr(&args[0], false);
                    let _ = expect_named(self, &p, "Pool", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_pool_commit" => {
                if !self.arity(name, args, 2, line) {
                    return self.fresh_v();
                }
                let tk = self.expr(&args[0], true);
                let val = self.expr(&args[1], true);
                let targs = expect_named(self, &tk, "PoolInitTicket", 1, args[0].line);
                self.unify_or_err(&val.ty, &targs[0], args[1].line);
                self.mk(syncx_res(Ty::Unique(Box::new(Ty::Named("Lease".to_string(), vec![targs[0].clone()])))), BTreeSet::new())
            }
            "__syncx_pool_abort" => {
                if self.arity(name, args, 1, line) {
                    let tk = self.expr(&args[0], true);
                    let _ = expect_named(self, &tk, "PoolInitTicket", 1, args[0].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_lease_get" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let l = self.expr(&args[0], false);
                let targs = expect_named(self, &l, "Lease", 1, args[0].line);
                self.syncx_borrow_from(&args[0], &l, name, targs[0].clone())
            }
            "__syncx_lease_return" | "__syncx_lease_evict" => {
                if self.arity(name, args, 1, line) {
                    let l = self.expr(&args[0], true);
                    let _ = expect_named(self, &l, "Lease", 1, args[0].line);
                }
                self.mk(syncx_res(Ty::Unit), BTreeSet::new())
            }
            "__syncx_sf_new" => {
                if args.len() > 1 {
                    let _ = self.arity(name, args, 1, line);
                } else if let Some(a0) = args.first() {
                    let mf = self.expr(a0, false);
                    self.unify_or_err(&mf.ty, &Ty::Int, a0.line);
                }
                let (v, e) = (self.fresh(), self.fresh());
                self.mk(Ty::Named("Singleflight".to_string(), vec![v, e]), BTreeSet::new())
            }
            "__syncx_sf_enter_int" | "__syncx_sf_enter_bytes" => {
                if !self.arity(name, args, 3, line) {
                    return self.fresh_v();
                }
                let sf = self.expr(&args[0], false);
                let k = self.expr(&args[1], false);
                let wtx = self.expr(&args[2], true);
                let sf_args = expect_named(self, &sf, "Singleflight", 2, args[0].line);
                if name == "__syncx_sf_enter_int" {
                    self.unify_or_err(&k.ty, &Ty::Int, args[1].line);
                } else {
                    self.unify_or_err(&self.without_modes(&k.ty), &Ty::Named("Bytes".to_string(), Vec::new()), args[1].line);
                }
                let outcome = Ty::Named("SfOutcome".to_string(), sf_args.clone());
                let want_wtx = Ty::Named("OneshotTx".to_string(), vec![outcome]);
                self.unify_or_err(&self.without_modes(&wtx.ty), &want_wtx, args[2].line);
                let leader = Ty::Unique(Box::new(Ty::Named("SfLeader".to_string(), sf_args)));
                self.mk(syncx_res(leader), BTreeSet::new())
            }
            "__syncx_sf_finish" => {
                if !self.arity(name, args, 2, line) {
                    return self.mk(syncx_res(Ty::Int), BTreeSet::new());
                }
                let l = self.expr(&args[0], true);
                let res = self.expr(&args[1], true);
                let sf_args = expect_named(self, &l, "SfLeader", 2, args[0].line);
                let want_res = Ty::Result(Box::new(sf_args[1].clone()), Box::new(sf_args[0].clone()));
                self.unify_or_err(&res.ty, &want_res, args[1].line);
                self.mk(syncx_res(Ty::Int), BTreeSet::new())
            }
            "__syncx_sf_forget_int" | "__syncx_sf_forget_bytes" => {
                if self.arity(name, args, 2, line) {
                    let sf = self.expr(&args[0], false);
                    let k = self.expr(&args[1], false);
                    let _ = expect_named(self, &sf, "Singleflight", 2, args[0].line);
                    if name == "__syncx_sf_forget_int" {
                        self.unify_or_err(&k.ty, &Ty::Int, args[1].line);
                    } else {
                        self.unify_or_err(&self.without_modes(&k.ty), &Ty::Named("Bytes".to_string(), Vec::new()), args[1].line);
                    }
                }
                self.mk(Ty::Bool, BTreeSet::new())
            }
            "__syncx_eg_new" => {
                if !self.arity(name, args, 2, line) {
                    return self.fresh_v();
                }
                let c = self.expr(&args[0], false);
                let lim = self.expr(&args[1], false);
                let _ = expect_named(self, &c, "Context", 0, args[0].line);
                self.unify_or_err(&lim.ty, &Ty::Int, args[1].line);
                let e = self.fresh();
                self.mk(Ty::Named("ErrGroup".to_string(), vec![e]), BTreeSet::new())
            }
            "__syncx_eg_ctx" => {
                if self.arity(name, args, 1, line) {
                    let eg = self.expr(&args[0], false);
                    let _ = expect_named(self, &eg, "ErrGroup", 1, args[0].line);
                }
                self.mk(Ty::Named("Context".to_string(), Vec::new()), BTreeSet::new())
            }
            "__syncx_eg_checkout" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let eg = self.expr(&args[0], false);
                let eargs = expect_named(self, &eg, "ErrGroup", 1, args[0].line);
                let worker = Ty::Unique(Box::new(Ty::Named("EgWorker".to_string(), vec![eargs[0].clone()])));
                self.mk(syncx_res(worker), BTreeSet::new())
            }
            "__syncx_eg_sem_chan" | "__syncx_eg_wait_chan" => {
                if self.arity(name, args, 1, line) {
                    let eg = self.expr(&args[0], false);
                    let _ = expect_named(self, &eg, "ErrGroup", 1, args[0].line);
                }
                self.mk(Ty::Channel(Box::new(Ty::Int)), BTreeSet::new())
            }
            "__syncx_eg_ok" => {
                if self.arity(name, args, 1, line) {
                    let w = self.expr(&args[0], true);
                    let _ = expect_named(self, &w, "EgWorker", 1, args[0].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_eg_fail" => {
                if self.arity(name, args, 2, line) {
                    let w = self.expr(&args[0], true);
                    let err = self.expr(&args[1], true);
                    let eargs = expect_named(self, &w, "EgWorker", 1, args[0].line);
                    self.unify_or_err(&err.ty, &eargs[0], args[1].line);
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
            "__syncx_eg_wait" => {
                if !self.arity(name, args, 1, line) {
                    return self.fresh_v();
                }
                let eg = self.expr(&args[0], false);
                let eargs = expect_named(self, &eg, "ErrGroup", 1, args[0].line);
                let _ = syncx_err();
                self.mk(Ty::Result(Box::new(eargs[0].clone()), Box::new(Ty::Unit)), BTreeSet::new())
            }
            _ => {
                self.err(line, Some("E1402"), format!("unknown compiler intrinsic `{}`", name));
                for a in args {
                    self.expr(a, false);
                }
                self.fresh_v()
            }
        }
    }

    fn check_ctx_drops(&mut self, prog: &Program, effects: &HashMap<&str, Vec<String>>) {
        let is_ctx_ty = |t: &Type| -> Option<&'static str> {
            let mut cur = t;
            while matches!(cur.name.as_str(), "borrow" | "var" | "own" | "unique") && cur.args.len() == 1 {
                cur = &cur.args[0];
            }
            let plain = cur.name.rsplit("::").next().unwrap_or(&cur.name);
            match plain {
                "Context" => Some("Context"),
                "DeadlineScope" => Some("DeadlineScope"),
                "CancelScope" => Some("CancelScope"),
                _ => None,
            }
        };
        let fn_has_io_effect = |name: &str| -> Option<&'static str> {
            if let Some(effs) = effects.get(name) {
                for tag in ["Net", "Disk", "Suspend", "Spawn"] {
                    if effs.iter().any(|e| e == tag) {
                        return Some(tag);
                    }
                }
                None
            } else if let Some(effs) = crate::checker::builtin_effects(name) {
                for tag in ["Net", "Disk", "Suspend", "Spawn"] {
                    if effs.contains(&tag) {
                        return Some(tag);
                    }
                }
                None
            } else {
                None
            }
        };

        let mut peer_ctx: HashSet<String> = HashSet::new();
        for f in &prog.fns {
            if f.name.ends_with("_ctx") {
                peer_ctx.insert(f.name.clone());
                if let Some(plain) = f.name.rsplit("::").next() {
                    peer_ctx.insert(plain.to_string());
                }
            }
        }
        let has_peer_ctx = |callee: &str| -> Option<String> {
            if callee.ends_with("_ctx") || callee == "ctx_detach" || callee.ends_with("::ctx_detach") {
                return None;
            }
            let exact = format!("{}_ctx", callee);
            if peer_ctx.contains(&exact) {
                return Some(exact);
            }
            let plain = callee.rsplit("::").next().unwrap_or(callee);
            let pexact = format!("{}_ctx", plain);
            if peer_ctx.contains(&pexact) {
                return Some(pexact);
            }
            None
        };

        struct Scan<'a> {
            fn_has_io_effect: &'a dyn Fn(&str) -> Option<&'static str>,
            has_peer_ctx: &'a dyn Fn(&str) -> Option<String>,
            ctx_bg_lines: Vec<usize>,
            has_detach: bool,
            io_sites: Vec<(usize, String)>,
            peer_sites: Vec<(usize, String, String)>,
        }
        impl<'a> Scan<'a> {
            fn block(&mut self, b: &Block) {
                for s in &b.stmts {
                    match s {
                        Stmt::Let { value, .. }
                        | Stmt::Var { value, .. }
                        | Stmt::LetFields { value, .. }
                        | Stmt::LetPair { value, .. }
                        | Stmt::Assign { value, .. }
                        | Stmt::SetVar { value, .. }
                        | Stmt::Expr(value)
                        | Stmt::Discard(value)
                        | Stmt::Return(value, ..) => self.expr(value),
                        Stmt::IndexAssign { index, value, .. } => {
                            self.expr(index);
                            self.expr(value);
                        }
                        Stmt::While { cond, body, .. } => {
                            self.expr(cond);
                            self.block(body);
                        }
                        Stmt::Break(_) | Stmt::Continue(_) => {}
                    }
                }
                if let Some(t) = &b.tail {
                    self.expr(t);
                }
            }
            fn expr(&mut self, e: &Expr) {
                use crate::parser::SelectArmKind;
                match &e.kind {
                    ExprKind::Call { name, args, .. } => {
                        let plain = name.rsplit("::").next().unwrap_or(name);
                        if plain == "ctx_background" {
                            self.ctx_bg_lines.push(e.line);
                        }
                        if plain == "ctx_detach" {
                            self.has_detach = true;
                        }
                        if let Some(peer) = (self.has_peer_ctx)(name) {
                            self.peer_sites.push((e.line, plain.to_string(), peer));
                        }
                        if (self.fn_has_io_effect)(name).is_some() {
                            self.io_sites.push((e.line, plain.to_string()));
                        }
                        for a in args {
                            self.expr(a);
                        }
                    }
                    ExprKind::Spawn { name, args } => {
                        self.io_sites.push((e.line, format!("spawn {}", name)));
                        for a in args {
                            self.expr(a);
                        }
                    }
                    ExprKind::Select { arms, .. } => {
                        if !arms.iter().any(|a| matches!(a.kind, SelectArmKind::Default)) {
                            self.io_sites.push((e.line, "select".to_string()));
                        }
                        for a in arms {
                            match &a.kind {
                                SelectArmKind::Recv { chan, .. }
                                | SelectArmKind::CtxDone { ctx: chan, .. }
                                | SelectArmKind::After(chan) => self.expr(chan),
                                SelectArmKind::Send { chan, val } => {
                                    self.expr(chan);
                                    self.expr(val);
                                }
                                SelectArmKind::Default => {}
                            }
                            self.expr(&a.body);
                        }
                    }
                    ExprKind::Method { recv, args, .. } => {
                        self.expr(recv);
                        for a in args {
                            self.expr(a);
                        }
                    }
                    ExprKind::StaticCall { args, .. } | ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => {
                        for a in args {
                            self.expr(a);
                        }
                    }
                    ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
                        self.expr(lhs);
                        self.expr(rhs);
                    }
                    ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => self.expr(x),
                    ExprKind::If { cond, then, els } => {
                        self.expr(cond);
                        self.block(then);
                        if let Some(b) = els {
                            self.block(b);
                        }
                    }
                    ExprKind::Block(b) | ExprKind::TryBlock(b) => self.block(b),
                    ExprKind::Arena { budget, block: b, .. } => {
                        if let Some(x) = budget {
                            self.expr(x);
                        }
                        self.block(b);
                    }
                    ExprKind::With { value, body, .. } => {
                        self.expr(value);
                        self.block(body);
                    }
                    ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                        for (_, x) in fields {
                            self.expr(x);
                        }
                    }
                    ExprKind::Match { scrut, arms } => {
                        self.expr(scrut);
                        for a in arms {
                            self.expr(&a.body);
                        }
                    }
                    ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
                }
            }
        }

        for f in &prog.fns {
            if f.name.starts_with("__") {
                continue;
            }
            let ctx_params: Vec<(String, &'static str)> = f
                .params
                .iter()
                .filter_map(|p| is_ctx_ty(&p.ty).map(|ty_name| (p.name.clone(), ty_name)))
                .collect();
            if ctx_params.is_empty() {
                continue;
            }
            let mut scan = Scan {
                fn_has_io_effect: &fn_has_io_effect,
                has_peer_ctx: &has_peer_ctx,
                ctx_bg_lines: Vec::new(),
                has_detach: false,
                io_sites: Vec::new(),
                peer_sites: Vec::new(),
            };
            scan.block(&f.body);
            if scan.has_detach {
                continue;
            }
            let fn_shown = f.name.rsplit("::").next().unwrap_or(&f.name).split('[').next().unwrap_or(&f.name).to_string();
            for line in scan.ctx_bg_lines {
                self.pkg_facts.ctx_drops.push(CtxDropFact {
                    fn_name: fn_shown.clone(),
                    line,
                    trigger: "`ctx_background()` discards incoming `Context` lineage".to_string(),
                });
            }
            for (line, callee, peer) in &scan.peer_sites {
                self.pkg_facts.ctx_drops.push(CtxDropFact {
                    fn_name: fn_shown.clone(),
                    line: *line,
                    trigger: format!("calls `{}` across effectful work instead of `{}`", callee, peer),
                });
            }
            fn block_uses_ctx(b: &Block, n: &str) -> bool {
                b.stmts.iter().any(|s| match s {
                    Stmt::Let { name, value, .. } => !(name == "_" && matches!(&value.kind, ExprKind::Var(v) if v == n)) && mentions_name(value, n),
                    Stmt::LetPair { value, .. } | Stmt::Var { value, .. } | Stmt::LetFields { value, .. } => mentions_name(value, n),
                    Stmt::Discard(e) => !matches!(&e.kind, ExprKind::Var(v) if v == n) && mentions_name(e, n),
                    Stmt::Expr(e) | Stmt::Return(e, _) => mentions_name(e, n),
                    Stmt::Assign { base, value, .. } => base == n || mentions_name(value, n),
                    Stmt::IndexAssign { base, index, value, .. } => base == n || mentions_name(index, n) || mentions_name(value, n),
                    Stmt::SetVar { name, value, .. } => name == n || mentions_name(value, n),
                    Stmt::While { cond, body, .. } => mentions_name(cond, n) || block_uses_ctx(body, n),
                    Stmt::Break(_) | Stmt::Continue(_) => false,
                }) || b.tail.as_ref().is_some_and(|t| !matches!(&t.kind, ExprKind::Var(v) if v == n) && mentions_name(t, n))
            }
            if scan.peer_sites.is_empty() && !scan.io_sites.is_empty() {
                for (pname, pty) in ctx_params {
                    if !block_uses_ctx(&f.body, &pname) {
                        self.pkg_facts.ctx_drops.push(CtxDropFact {
                            fn_name: fn_shown.clone(),
                            line: scan.io_sites[0].0,
                            trigger: format!("parameter `{}: {}` is unused across `{}` effect", pname, pty, scan.io_sites[0].1),
                        });
                    }
                }
            }
        }
    }

    /// Whether a type reaches a log sink (R-SND-6). A `Classified` wrapper is never Loggable; a struct
    /// is Loggable when its fields are.
    /// Lane 342 (D2): the payload of a `Classified` wrapper is `Int` or `Str`, the two values that need no drop and that
    /// `std/classified.cm` can mask, compare and reveal. Anything else is E1401 at the place the payload is written.
    fn classified_payload(&mut self, payload: &Ty, line: usize) {
        let ok = match self.resolve(payload) {
            Ty::Int | Ty::Str => true,
            Ty::Var(v) if self.int_vars.contains(&v) => {
                // A whole-number literal is `Int` here, not a fixed width.
                self.unify_or_err(payload, &Ty::Int, line);
                true
            }
            _ => false,
        };
        if !ok {
            let shown = self.show(payload);
            self.err_help(
                line,
                "E1401",
                format!("`Classified[{}]`: the payload of a Classified wrapper is `Int` or `Str` (R-SND-6)", shown),
                "use `Classified[Int]` or `Classified[Str]`; other payloads (a struct, `Bytes`, `Bool`, `Float`, a type parameter) are not supported yet",
            );
        }
    }

    /// Lane 342 (D3): whether a value of this type holds a `Classified` wrapper anywhere a copy of it could be shown or compared:
    /// in a struct field, an enum payload, an `Option`, a `Result`, a `Vec`, a `Cell`, a `unique`, a `borrow` or an arena region.
    fn holds_wrapper(&self, t: &Ty) -> bool {
        self.holds_wrapper_in(t, &mut HashSet::new())
    }

    fn holds_wrapper_in(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match self.resolve(t) {
            Ty::Named(n, args) => {
                if n == "Classified" || args.iter().any(|a| self.holds_wrapper_in(a, seen)) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                self.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| self.holds_wrapper_in(ft, seen)))
                    || self.variants.get(&n).is_some_and(|vs| vs.iter().any(|(_, ps)| ps.iter().any(|p| self.holds_wrapper_in(p, seen))))
            }
            Ty::Unique(x) | Ty::Borrow(x) | Ty::Cell(x) | Ty::Option(x) | Ty::Vec(x) | Ty::Slice(x) | Ty::At(x, _) => self.holds_wrapper_in(&x, seen),
            Ty::Result(e, x) => self.holds_wrapper_in(&e, seen) || self.holds_wrapper_in(&x, seen),
            // A `dyn` of a sealed trait is one of its implementors, so it holds what any implementor holds (Opus validation, B2).
            Ty::Dyn(tr) => {
                let keys: Vec<String> = self.trait_impls.iter().filter(|(t, _)| *t == tr).map(|(_, k)| k.clone()).collect();
                keys.iter().any(|k| self.holds_wrapper_in(&Ty::Named(k.clone(), Vec::new()), seen))
            }
            _ => false,
        }
    }

    fn not_loggable(&self, t: &Ty, seen: &mut HashSet<String>) -> Option<String> {
        match self.resolve(t) {
            Ty::Named(n, args) if n == "Classified" => {
                let _ = args;
                Some("a Classified wrapper".to_string())
            }
            // Lane 520 (D2, B-1844, R-SND-6, R-DER-7): untyped input is not Loggable; `Raw` is no declared record, so it is named here.
            Ty::Named(n, _) if n == "Raw" => Some("untyped `Raw` input".to_string()),
            // A Bytes buffer is not Loggable, like Raw input (R-BYT-5).
            Ty::Named(n, _) if n == "Bytes" => Some("a Bytes buffer".to_string()),
            Ty::Named(n, _) => {
                if !seen.insert(n.clone()) {
                    return None;
                }
                let fields = self.adts.get(&n)?.fields.clone();
                for (f, ft) in fields {
                    if let Some(r) = self.not_loggable(&ft, seen) {
                        return Some(format!("field `{}` of `{}` is {}", f, n, r));
                    }
                }
                None
            }
            // lane 325 (B-804, R-SND-6): a value in an arena (`Ty::At`) is checked as the same value outside the arena is.
            Ty::Unique(x) | Ty::Borrow(x) | Ty::At(x, _) => self.not_loggable(&x, seen),
            Ty::Result(e, x) => self.not_loggable(&e, seen).or_else(|| self.not_loggable(&x, seen)),
            Ty::Option(x) => self.not_loggable(&x, seen),
            // Lane 506 (B-1296, R-SND-6): a Cell and a Vec are Loggable as what they hold is, and a `dyn` of a sealed trait is one of its
            // implementors, so it is Loggable only when every implementor is (the order is sorted so the reason is the same every run).
            Ty::Cell(x) | Ty::Vec(x) | Ty::Slice(x) => self.not_loggable(&x, seen),
            Ty::Dyn(tr) => {
                let mut keys: Vec<String> = self.trait_impls.iter().filter(|(t, _)| *t == tr).map(|(_, k)| k.clone()).collect();
                keys.sort();
                keys.iter().find_map(|k| {
                    self.not_loggable(&Ty::Named(k.clone(), Vec::new()), seen)
                        .map(|r| format!("implementor `{}` of `dyn {}`: {}", k, tr, r))
                })
            }
            Ty::Fn { .. } => Some("a function value".to_string()),
            _ => None,
        }
    }

    /// A value sent on a channel of element type `el` (R-SND-2). A `unique` element takes only a
    /// moved `unique` value (E0402 for a counted one). A counted element takes a counted value; a
    /// `unique` value there needs `own(x)` first (E0106). The first send fixes an unknown element.
    fn send_value(&mut self, el: &Ty, v: &Ty, line: usize) {
        let el = el.clone();
        let er = self.resolve(&el);
        let vr = self.resolve(v);
        let v_unique = matches!(vr, Ty::Unique(_));
        match er {
            Ty::Var(_) => self.unify_or_err(&el, v, line),
            Ty::Unique(_) if !v_unique && !matches!(vr, Ty::Var(_)) => {
                let msg = format!(
                    "counted value of type `{}` sent where `{}` is expected; a channel of unique elements takes moved values (R-SND-2)",
                    self.show(v),
                    self.show(&el)
                );
                self.err(line, Some("E0402"), msg);
            }
            _ if v_unique && !matches!(er, Ty::Unique(_)) => {
                let shown = self.show(&el);
                let msg = format!(
                    "unique value sent where a counted `{shown}` is expected; declare the channel with `unique {shown}` or send a counted value (R-OWN-6)"
                );
                self.err(line, Some("E0106"), msg);
            }
            _ => self.unify_or_err(&el, v, line),
        }
    }

    fn try_expr(&mut self, inner: &Expr, site: &ConvSite, line: usize) -> V {
        // `r?` takes the payload out of a named `Result` that owns one: the name is consumed (lane 038).
        let mv_inner = self.consumes_scrutinee(inner)
            || matches!(&inner.kind, ExprKind::Var(n) if self.vars.iter().rposition(|v| &v.name == n).is_some_and(|i| self.handle_result(&self.vars[i].ty)));
        self.at_field(inner, "`?` on");
        let v = self.expr(inner, mv_inner);
        let t = self.resolve(&v.ty);
        // The target is the innermost `try` block, else the function.
        let (in_result, target, base) = match self.try_stack.last().cloned() {
            Some((rt, base)) => (true, rt, base),
            None => (self.cur_is_result, self.cur_ret.clone(), 0),
        };
        // `?` is a sink like `return` (R-REG-2): the early exit carries the `Err` payload out of the function, where no region
        // may go, or into a `try` block, whose type sees only the regions open where it starts.
        let mut leaves = false;
        if let Ty::Result(e, _) = &t {
            let scope = if self.try_stack.is_empty() { None } else { self.try_scope.last().copied().flatten() };
            if let Some(r) = self.regions_in(e).into_iter().rev().find(|r| !self.sees(scope, *r)) {
                let name = self.arena_name(r);
                let msg = if self.try_stack.is_empty() {
                    format!("a value of arena `{}` leaves the function through `?` (R-REG-2)", name)
                } else {
                    format!("a value of arena `{}` leaves its block through `?` into a `try` (R-REG-2)", name)
                };
                self.err_help(line, "E0202", msg, ARENA_REWRITES);
                leaves = true;
            }
        }
        if !in_result {
            self.err(line, Some("E0502"), "`?` used in a function that does not return Result (R-RES-2)".to_string());
        } else {
            // The early exit drops every resource in scope above the exit point (R-OWN-7).
            self.check_leaks(line, base);
            // Inside a `try` block the exit leaves the block with the current move state (R-LOP-3).
            self.promote_open_moves();
            let state = self.moved.clone();
            if let Some(exits) = self.try_moves.last_mut() {
                exits.push(state);
            }
            let open_state = self.open_moved.clone();
            if let Some(exits) = self.try_open_moves.last_mut() {
                exits.push(open_state);
            }
        }
        match t {
            Ty::Result(e, ok) => {
                if let Ty::Result(ce, _) = target {
                    let (ee, cc) = (erase(&self.zonk(&e)), self.resolve(&ce));
                    let key = match (conv_key(&ee), conv_key(&cc)) {
                        (Some(a), Some(b)) => self.converts.get(&(a, b)).cloned(),
                        _ => None,
                    };
                    // R-REG-3: `convert` takes the error by value (a copy only when it holds no arena memory), and its result names no region.
                    if let (Some(_), Some(r), false, true) = (&key, self.arena_in(&e), leaves, self.holds_arena_memory(&ee)) {
                        let name = self.arena_name(r);
                        self.err_help(line, "E0202", format!("a value of arena `{}` is passed by value to `convert` by `?`; it escapes its arena (R-REG-2, R-RES-3)", name), ARENA_REWRITES);
                    }
                    if let Some(conv) = key {
                        // The error goes through the `convert` method at run time (R-RES-3).
                        *site.borrow_mut() = Some(conv);
                    } else if leaves {
                        let plain = erase(&self.zonk(&e));
                        self.unify(&plain, &ce);
                    } else if !self.unify(&e, &ce) {
                        let msg = format!(
                            "no Convert[{}, {}] for `?` (R-RES-3)",
                            self.show(&e),
                            self.show(&ce)
                        );
                        self.err(line, Some("E0503"), msg);
                    }
                }
                self.mk(*ok, BTreeSet::new())
            }
            Ty::Var(_) => {
                let e = self.fresh();
                let x = self.fresh();
                self.unify_or_err(&t, &Ty::Result(Box::new(e.clone()), Box::new(x.clone())), line);
                // Lane 112 (review finding A): the error type of an operand not known yet is the target's (no `convert` can be
                // chosen for it), so a region or another error type that reaches it later is a type error, not a laundering.
                if let Ty::Result(ce, _) = &self.resolve(&target) {
                    if !self.unify(&e, ce) {
                        let msg = format!("no Convert[{}, {}] for `?` (R-RES-3)", self.show(&e), self.show(ce));
                        self.err(line, Some("E0503"), msg);
                    }
                }
                self.mk(x, BTreeSet::new())
            }
            _ => {
                let shown = self.show(&t);
                self.err(line, Some("E1401"), format!("`?` applied to a value of type `{}`, which is not a Result (R-TYP-1)", shown));
                self.fresh_v()
            }
        }
    }

    fn if_expr(&mut self, cond: &Expr, then: &Block, els: Option<&Block>, mv: bool, line: usize) -> V {
        // `is` bindings (R-MAT-7): the `&&` chain's bind in the then-block; those of `x is not p` in the `else` block,
        // or after the `if` when there is no `else` and the then-block diverges.
        let narrow_pos = std::mem::take(&mut self.narrow_pos);
        let mark = self.vars.len();
        self.lift += 1;
        let (c, neg) = self.cond(cond, true);
        let neg_owned = self.scrut_owned;
        let neg_e0109 = self.scrut_e0109;
        self.lift -= 1;
        self.unify_or_err(&c.ty, &Ty::Bool, line);
        self.promote_open_moves();
        let before = self.moved.clone();
        let log_mark = self.move_log.len();
        let open_before = self.open_moved.clone();
        let branch = self.new_branch();
        self.enter_arm(branch, 0);
        let tv = self.block(then, mv);
        self.leave_arm();
        self.check_binder_borrow(&tv, mark, line);
        self.check_owned_field_yield(&tv, then.tail.as_deref(), mv, mark, line);
        self.pop_to(mark);
        let moved_then = std::mem::replace(&mut self.moved, before);
        self.sync_moved_from(log_mark, &moved_then);
        let open_then = std::mem::replace(&mut self.open_moved, open_before);
        match els {
            Some(eb) => {
                for (n, t) in &neg {
                    self.push_var(n, t.clone(), BTreeSet::new(), true, line);
                    self.vars.last_mut().map(|v| v.from_owned = neg_owned);
                    if neg_e0109 {
                        if let Some(v) = self.vars.last() {
                            self.poisoned_e0118_vars.insert(v.id);
                        }
                    }
                }
                self.enter_arm(branch, 1);
                let ev = self.block(eb, mv);
                self.leave_arm();
                self.check_binder_borrow(&ev, mark, line);
                self.check_owned_field_yield(&ev, eb.tail.as_deref(), mv, mark, line);
                self.pop_to(mark);
                let tt = self.resolve(&tv.ty);
                let et = self.resolve(&ev.ty);
                if tt != Ty::Never && et != Ty::Never {
                    let moved_else = self.moved.clone();
                    self.one_branch_closes(&moved_then, &moved_else, line);
                }
                // A branch that diverges (return, break) does not reach the code after the `if`, so its moves do not count there.
                if tt != Ty::Never && et == Ty::Never {
                    let prev = std::mem::replace(&mut self.moved, moved_then);
                    self.sync_moved_from(log_mark, &prev);
                    self.open_moved = open_then;
                } else if tt != Ty::Never {
                    for (k, v) in moved_then {
                        if !self.moved.contains_key(&k) {
                            self.mark_moved(k, v);
                        }
                    }
                    for (k, v) in open_then {
                        self.open_moved.entry(k).or_insert(v);
                    }
                }
                if tt == Ty::Never {
                    return ev;
                }
                if et == Ty::Never {
                    return tv;
                }
                // An `if` value of two regions, one inside the other, is of the inner one (R-REG-4).
                let joined = self.join_regions(&[tt, et]);
                let (tt, et) = (joined[0].clone(), joined[1].clone());
                if tv.tail_spawn && matches!(tt, Ty::Unit) && !matches!(et, Ty::Unit | Ty::Never | Ty::Var(_)) {
                    self.report_tail_spawn_mismatch(&et, line);
                } else if ev.tail_spawn && matches!(et, Ty::Unit) && !matches!(tt, Ty::Unit | Ty::Never | Ty::Var(_)) {
                    self.report_tail_spawn_mismatch(&tt, line);
                } else {
                    self.unify_or_err(&et, &tt, line);
                }
                let mut srcs = tv.srcs;
                srcs.extend(ev.srcs);
                let mut out = self.mk(tt, srcs);
                out.roots = tv.roots;
                out.roots.extend(ev.roots);
                out.lent_field = tv.lent_field || ev.lent_field;
                out.lent_roots = tv.lent_roots;
                out.lent_roots.extend(ev.lent_roots);
                out.tail_spawn = tv.tail_spawn || ev.tail_spawn;
                out.fn_once = tv.fn_once || ev.fn_once;
                out.fn_not_send = tv.fn_not_send.or(ev.fn_not_send);
                out.fn_non_idemp = tv.fn_non_idemp.or(ev.fn_non_idemp);
                out.fn_is_idemp = tv.fn_is_idemp && ev.fn_is_idemp;
                out
            }
            None => {
                if self.resolve(&tv.ty) != Ty::Never {
                    let before_then = self.moved.clone();
                    self.one_branch_closes(&moved_then, &before_then, line);
                }
                if self.resolve(&tv.ty) != Ty::Never {
                    for (k, v) in moved_then {
                        if !self.moved.contains_key(&k) {
                            self.mark_moved(k, v);
                        }
                    }
                    for (k, v) in open_then {
                        self.open_moved.entry(k).or_insert(v);
                    }
                }
                self.unify_or_err(&tv.ty, &Ty::Unit, line);
                if !neg.is_empty() {
                    if self.resolve(&tv.ty) == Ty::Never && !narrow_pos {
                        let names: Vec<String> = neg.iter().map(|(n, _)| format!("`{}`", n)).collect();
                        self.err(
                            line,
                            Some("E1414"),
                            format!(
                                "the names {} of `is not` are bound after the `if` only when it is a statement of a block, so here they would be another binding at run time; write the `if` as its own statement, add an `else`, or write `_` (R-MAT-7)",
                                names.join(", ")
                            ),
                        );
                    } else if self.resolve(&tv.ty) == Ty::Never {
                        for (n, t) in &neg {
                            self.push_var(n, t.clone(), BTreeSet::new(), true, line);
                            if neg_e0109 {
                                if let Some(v) = self.vars.last() {
                                    self.poisoned_e0118_vars.insert(v.id);
                                }
                            }
                        }
                    } else {
                        let names: Vec<String> = neg.iter().map(|(n, _)| format!("`{}`", n)).collect();
                        self.err(
                            line,
                            Some("E1414"),
                            format!(
                                "the block after `is not` may fall through, so {} would not be bound after it; end the block with `return`, `break` or `continue`, add an `else`, or write `_` (R-MAT-7)",
                                names.join(", ")
                            ),
                        );
                    }
                }
                self.mk(Ty::Unit, BTreeSet::new())
            }
        }
    }

    /// A condition of `if`, `while` or `&&` (R-MAT-7): the bindings of its `x is p` conjuncts are pushed as variables,
    /// each in scope for the conjuncts to its right; the caller pops them after its then-block or body. With `top`, a
    /// `x is not p` that is the whole condition returns its bindings instead (for the `else` block or the rest of the
    /// block); anywhere else its bindings are E1414.
    fn cond(&mut self, e: &Expr, top: bool) -> (V, Vec<(String, Ty)>) {
        match &e.kind {
            ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
                let before = self.vars.len();
                let (l, _) = self.cond(lhs, false);
                // A resource bound left of `&&` is bound only when the whole chain is true: when the right side is false
                // the binder is never closed (R-OWN-7, lane 038 review F2). A constant `true` right side cannot fail.
                let always_true = matches!(&rhs.kind, ExprKind::Bool(true));
                if !always_true {
                    if let Some(v) = self.vars[before..].iter().find(|v| self.linear(&v.ty)) {
                        let name = v.name.clone();
                        self.err_help(
                            e.line,
                            "E0107",
                            format!("`{}` is bound left of `&&`; when the right side is false it is not closed on that path (R-OWN-7)", name),
                            "test the resource in its own `if` or `match`, or close it on every path",
                        );
                    }
                }
                let (r, _) = self.cond(rhs, false);
                self.unify_or_err(&l.ty, &Ty::Bool, e.line);
                self.unify_or_err(&r.ty, &Ty::Bool, e.line);
                (self.mk(Ty::Bool, BTreeSet::new()), Vec::new())
            }
            ExprKind::Is { scrut, pat, negated } if !*negated || top => {
                let binds = self.is_pattern(scrut, pat, e.line).unwrap_or_default();
                if *negated {
                    return (self.mk(Ty::Bool, BTreeSet::new()), binds);
                }
                let owned = self.scrut_owned;
                let e0109 = self.scrut_e0109;
                for (n, t) in binds {
                    self.push_var(&n, t, BTreeSet::new(), true, e.line);
                    self.vars.last_mut().map(|v| v.from_owned = owned);
                    if e0109 {
                        if let Some(v) = self.vars.last() {
                            self.poisoned_e0118_vars.insert(v.id);
                        }
                    }
                }
                (self.mk(Ty::Bool, BTreeSet::new()), Vec::new())
            }
            _ => (self.expr(e, false), Vec::new()),
        }
    }

    /// `x is p` outside a condition: a Bool. Its bindings would be in scope nowhere, so a non-`_` binder is E1414.
    fn is_expr(&mut self, scrut: &Expr, pat: &Pat, _negated: bool, line: usize) -> V {
        let binds = self.is_pattern(scrut, pat, line).unwrap_or_default();
        let names: Vec<String> = binds.into_iter().map(|(n, _)| n).collect();
        self.unscoped_binders(&names, line);
        self.mk(Ty::Bool, BTreeSet::new())
    }

    /// E1414 for the names an `is` would bind where nothing can read them (R-MAT-7).
    fn unscoped_binders(&mut self, names: &[String], line: usize) {
        if names.is_empty() {
            return;
        }
        let shown: Vec<String> = names.iter().map(|n| format!("`{}`", n)).collect();
        self.err(
            line,
            Some("E1414"),
            format!(
                "{} bound by `is` would be in scope nowhere here; `is` binds only in the then-block of an `if` or `while` and to the right of `&&`, or after `is not` plus a diverging block; write `_` to test the tag only (R-MAT-7)",
                shown.join(", ")
            ),
        );
    }

    /// B-934 / B-1689: a chain `a && b is p` in a value position, not the condition of an `if` or `while`, has no
    /// then-block, and no conjunct to the right of its last user `is` expression; the binders of that last `is` (including
    /// any binder followed by synthetic `p#N` sub-checks, as in `o is Outer::W(k, Msg::Stop)` or `p is Pair::Two(k, 5)`)
    /// are in scope nowhere, as in the flat `r is Err(k)` (E1414). `mark` is the variable stack before the chain was checked.
    fn last_conjunct_binders(&mut self, chain: &Expr, mark: usize) {
        fn flatten_and<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
            match &e.kind {
                ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
                    flatten_and(lhs, out);
                    flatten_and(rhs, out);
                }
                _ => out.push(e),
            }
        }
        fn is_synth_conjunct(e: &Expr) -> bool {
            match &e.kind {
                ExprKind::Is { scrut, .. } => matches!(&scrut.kind, ExprKind::Var(n) if n.contains('#')),
                ExprKind::Binary { op: BinOp::Eq, lhs, .. } => matches!(&lhs.kind, ExprKind::Var(n) if n.contains('#')),
                _ => false,
            }
        }
        fn collect_user_binders(e: &Expr, out: &mut Vec<String>) {
            if let ExprKind::Is { pat, negated: false, .. } = &e.kind {
                match pat {
                    Pat::Variant { binds, .. } => out.extend(binds.iter().filter(|b| *b != "_" && !b.contains('#')).cloned()),
                    Pat::Bind(n) if !n.contains('#') => out.push(n.clone()),
                    _ => {}
                }
            }
        }
        let mut leaves = Vec::new();
        flatten_and(chain, &mut leaves);
        let Some(mut start) = leaves.len().checked_sub(1) else { return };
        while start > 0 && is_synth_conjunct(leaves[start]) {
            start -= 1;
        }
        let ExprKind::Is { negated: false, .. } = &leaves[start].kind else { return };
        let mut names = Vec::new();
        for leaf in &leaves[start..] {
            collect_user_binders(leaf, &mut names);
        }
        // A pattern the checker refused pushed nothing; its error is already reported.
        let user_vars: Vec<&str> = self.vars[mark..].iter().filter(|v| !v.name.contains('#')).map(|v| v.name.as_str()).collect();
        if names.is_empty() || user_vars.len() < names.len() || user_vars[user_vars.len() - names.len()..].iter().copied().ne(names.iter().map(String::as_str)) {
            return;
        }
        self.unscoped_binders(&names, leaves[start].line);
    }

    /// The pattern of `x is p` checked against `x` as the arm `p =>` of `match x` would be (R-MAT-6); its bindings with
    /// their types. With no binder the test moves nothing, so the scrutinee may be of any type (E0115 does not apply).
    fn is_pattern(&mut self, scrut: &Expr, pat: &Pat, line: usize) -> Option<Vec<(String, Ty)>> {
        let names_bound = match pat {
            Pat::Wild | Pat::Lit(..) => false,
            Pat::Bind(_) => true,
            Pat::Variant { binds, .. } => binds.iter().any(|b| b != "_"),
            Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
        };
        // A binder on an owning `Result` consumes the scrutinee, as the `match` arm does (R-MAT-6, R-MAT-3).
        let mv_scrut = names_bound && self.consumes_scrutinee(scrut);
        self.at_field(scrut, IS_AT);
        let mut s = self.expr(scrut, mv_scrut);
        // Lane 894: the binders of an owned scrutinee (not a `borrow`) die at the end of their scope (`from_owned`).
        self.scrut_owned = !matches!(self.resolve(&s.ty), Ty::Borrow(_));
        self.scrut_e0109 = self.mentions_e0109(&s.ty);
        // Lane 507 (B-1474, D1, D2): the same reading of a `borrow` of a plain type as the `match` arm has.
        if let Some(inner) = self.borrow_copy(&s.ty).or_else(|| self.read_dyn_copy(&s.ty, &[pat])) {
            s.ty = inner;
        }
        let owning = self.owning_result(&s.ty) || self.owning_enum(&s.ty);
        if names_bound && !self.plain(&s.ty) && !owning {
            if let Some(n) = self.read_holder(scrut, &s.ty) {
                self.err_help(
                    line,
                    "E0115",
                    format!("`{n}` is only read here; write `own {n}` to bind its payloads (R-OWN-3, R-MAT-3)"),
                    &format!("write `own {n}`"),
                );
                return None;
            }
            let shown = self.show(&s.ty);
            let is_nested = matches!(pat, Pat::Variant { binds, .. } if binds.iter().any(|b| b.contains('#')));
            let help = if is_nested {
                "use a `match` to inspect nested payloads without moving a binder, or write `_` in place of the nested pattern to test the tag only"
            } else {
                "use a `match` instead, or write `_` in place of each binder to test the tag only"
            };
            self.err_help(
                line,
                "E0115",
                format!(
                    "`is` binds a payload of a value of type `{}`: only a `Result` that holds unique payloads can be matched; a bare resource, unique, handle or channel value cannot (R-MAT-3); test the tag only, with `_` in place of each binder",
                    shown
                ),
                help,
            );
            return None;
        }
        if names_bound && owning && s.from_field {
            self.err(line, Some("E0110"), "`is` on a field that holds a unique payload would move it out of its owner; a field read is a borrow (R-OWN-11, R-MAT-3)".to_string());
            return None;
        }
        if let (Ty::Var(_), Pat::Variant { ty, name, .. }) = (self.resolve(&s.ty), pat) {
            // `Ok` and `Err` with no `Result::` keep the prelude meaning while the type is unknown (lane 153, P3).
            let ty = if ty.is_empty() && (name == "Ok" || name == "Err") { &"Result".to_string() } else { ty };
            if ty == "Result" {
                let (e, x) = (self.fresh(), self.fresh());
                self.unify_or_err(&s.ty, &Ty::Result(Box::new(e), Box::new(x)), line);
            } else if !ty.is_empty() {
                self.unify_or_err(&s.ty, &Ty::Named(ty.clone(), Vec::new()), line);
            }
        }
        let sty = self.resolve(&s.ty);
        // The payloads of an enum value of region `r` are in `r` (R-REG-5).
        let sreg = self.leaf(&sty).1;
        let (enum_name, variants) = self.enum_of(&self.base(&sty));
        let variants: Vec<(String, Vec<Ty>)> = variants.into_iter().map(|(n, ps)| (n, ps.iter().map(|p| self.lift(p, sreg)).collect())).collect();
        let pat = match pat {
            Pat::Variant { ty, .. } if ty.is_empty() => self.qualify_pat(pat, &enum_name, &variants, &sty, line)?,
            p => p.clone(),
        };
        match &pat {
            Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
            Pat::Wild => Some(Vec::new()),
            // The parser reads a literal pattern only in a `match` arm, never after `is`.
            Pat::Lit(..) => None,
            Pat::Bind(n) => {
                self.commit_whole(&sty);
                Some(vec![(n.clone(), sty)])
            }
            Pat::Variant { ty, name, binds } => {
                let user_ty = ty.strip_suffix("$dyn").unwrap_or(ty);
                if enum_name.as_deref() != Some(ty.as_str()) {
                    let want = match &enum_name {
                        Some(w) => w.strip_suffix("$dyn").unwrap_or(w).to_string(),
                        None => self.show(&sty),
                    };
                    self.err(line, Some("E1406"), format!("pattern `{}::{}` does not match a scrutinee of type `{}` (R-MAT-1)", user_ty, name, want));
                    return None;
                }
                let Some((_, payload)) = variants.iter().find(|(v, _)| v == name) else {
                    self.err(line, Some("E1402"), format!("unknown variant `{}::{}`", user_ty, name));
                    return None;
                };
                self.type_use(line, ty, "a pattern of variant", &format!("`{}`", name));
                if payload.len() != binds.len() {
                    self.err(line, Some("E1403"), format!("`{}::{}` has {} payload value(s), the pattern binds {}", user_ty, name, payload.len(), binds.len()));
                    return None;
                }
                let mut seen_binds: HashSet<&str> = HashSet::new();
                for b in binds {
                    if b != "_" && !seen_binds.insert(b.as_str()) {
                        self.err(line, Some("E1403"), format!("binder `{}` is bound more than once in this pattern (R-TYP-4)", b));
                        return None;
                    }
                }
                if names_bound && owning {
                    // The test consumes the value; when it fails, the other variants' payloads are dropped (R-MAT-3).
                    let covered: HashSet<String> = HashSet::from([name.clone()]);
                    self.discard_check(&variants, &covered, line, "the failing branch of this `is` test");
                    for (b, t) in binds.iter().zip(payload.iter()) {
                        if b == "_" && self.is_resource(t) {
                            self.err(line, Some("E0107"), format!("`{}::{}(_)` would drop a resource without closing it; bind it and close it (R-OWN-7, R-MAT-3)", user_ty, name));
                        }
                    }
                }
                Some(binds.iter().zip(payload.iter()).filter(|(b, _)| *b != "_").map(|(b, t)| (b.clone(), t.clone())).collect())
            }
        }
    }

    /// The enum (or `Result`) a scrutinee type names, with its variants and their payload types.
    fn enum_of(&self, sty: &Ty) -> (Option<String>, Vec<(String, Vec<Ty>)>) {
        match sty {
            Ty::Result(e, x) => (Some("Result".to_string()), vec![("Ok".to_string(), vec![(**x).clone()]), ("Err".to_string(), vec![(**e).clone()])]),
            Ty::Option(x) => (Some("Option".to_string()), vec![("Some".to_string(), vec![(**x).clone()]), ("None".to_string(), vec![])]),
            Ty::Named(n, _) if self.adts.get(n).map_or(false, |d| d.is_enum) => (Some(n.clone()), self.variants.get(n).cloned().unwrap_or_default()),
            // Lane 299 (A3): the variants of a `unique enum` are read under its mode.
            Ty::Unique(x) if matches!(self.resolve(x), Ty::Named(n, _) if self.adts.get(&n).is_some_and(|d| d.is_enum && d.unique)) => {
                let Ty::Named(n, _) = self.resolve(x) else { unreachable!() };
                (Some(n.clone()), self.variants.get(&n).cloned().unwrap_or_default())
            }
            _ => match self.dyn_scrutinee(sty) {
                Some((tr, unique)) => (Some(tr.clone()), self.dyn_variants(&tr, unique)),
                None => (None, Vec::new()),
            },
        }
    }

    // ----- riverflow recursion (R-RVR-1) -----

    fn check_recursion(&mut self, prog: &Program, effects: &HashMap<&str, Vec<String>>) {
        let names = CallNames::new(prog, true);
        let mut edges: HashMap<&str, Vec<(String, usize)>> = HashMap::new();
        for f in &prog.fns {
            let mut calls = Vec::new();
            calls_in_block(&f.body, &names, &mut calls);
            edges.insert(f.name.as_str(), calls);
        }
        // Populate synthetic method nodes (`$method::<m>` and `$method::<tr >::m`) once per referenced node (B-1042).
        let mut synth_edges: Vec<(String, Vec<(String, usize)>)> = Vec::new();
        let mut seen_nodes: HashSet<String> = HashSet::new();
        for out in edges.values() {
            for (c, _) in out {
                if let Some(rest) = c.strip_prefix("$method::") {
                    if !seen_nodes.insert(c.clone()) {
                        continue;
                    }
                    let list = if let Some((tr, m)) = rest.split_once("::") {
                        names
                            .methods
                            .get(m)
                            .into_iter()
                            .flatten()
                            .filter(|f| impl_method_parts(f).is_some_and(|(ftr, _)| ftr == tr))
                            .map(|s| (s.clone(), 0))
                            .collect()
                    } else {
                        names.methods.get(rest).into_iter().flatten().map(|s| (s.clone(), 0)).collect()
                    };
                    synth_edges.push((c.clone(), list));
                }
            }
        }
        for (node, list) in &synth_edges {
            edges.insert(node.as_str(), list.clone());
        }
        for f in &prog.fns {
            let suspends = effects
                .get(f.name.as_str())
                .map_or(false, |e| e.iter().any(|x| x == "Suspend"));
            if !suspends {
                continue;
            }
            let mut checked: HashSet<&str> = HashSet::new();
            for (callee, line) in &edges[f.name.as_str()] {
                if !checked.insert(callee.as_str()) {
                    continue;
                }
                if reaches(&edges, callee, &f.name) {
                    let display = if callee.starts_with("$method::") {
                        edges
                            .get(callee.as_str())
                            .and_then(|impls| impls.iter().find(|(imp, _)| reaches(&edges, imp, &f.name)).map(|(imp, _)| imp.as_str()))
                            .unwrap_or(callee.as_str())
                    } else {
                        callee.as_str()
                    };
                    self.err(
                        *line,
                        Some("E1101"),
                        format!(
                            "`{}` can suspend and recurses through a call to `{}`; its riverflow state would be unbounded (R-RVR-1)",
                            f.name, display
                        ),
                    );
                    break;
                }
            }
        }
    }
}

/// Whether `target` is reachable from `from` through call edges (zero or more calls).
fn reaches(edges: &HashMap<&str, Vec<(String, usize)>>, from: &str, target: &str) -> bool {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut stack = vec![from];
    while let Some(n) = stack.pop() {
        if n == target {
            return true;
        }
        if !seen.insert(n) {
            continue;
        }
        if let Some(out) = edges.get(n) {
            for (c, _) in out {
                stack.push(c.as_str());
            }
        }
    }
    false
}

/// The names a call may reach: the user functions, and for riverflow recursion (R-RVR-1) the impl methods by method name.
struct CallNames<'a> {
    fns: HashSet<&'a str>,
    methods: HashMap<&'a str, Vec<String>>,
    with_methods: bool,
    for_idem: bool,
}

impl<'a> CallNames<'a> {
    fn new(prog: &'a Program, with_methods: bool) -> Self {
        let fns: HashSet<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
        let mut methods: HashMap<&str, Vec<String>> = HashMap::new();
        for f in &prog.fns {
            // An impl method is named `Trait::m[Type]`.
            if let (Some(a), Some(b)) = (f.name.find("::"), f.name.find('[')) {
                if a + 2 <= b {
                    methods.entry(&f.name[a + 2..b]).or_default().push(f.name.clone());
                }
            }
        }
        CallNames { fns, methods, with_methods, for_idem: false }
    }

    fn for_idempotence(prog: &'a Program) -> Self {
        let mut cn = Self::new(prog, true);
        cn.for_idem = true;
        cn
    }
}

/// Calls to user functions in a block. Spawned calls are not edges (spawn is an indirection).
fn calls_in_block(b: &Block, names: &CallNames, out: &mut Vec<(String, usize)>) {
    for s in &b.stmts {
        match s {
            Stmt::IndexAssign { index, value, .. } => {
                calls_in_expr(index, names, out);
                calls_in_expr(value, names, out);
            }
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::LetPair { value, .. } => calls_in_expr(value, names, out),
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => calls_in_expr(e, names, out),
            Stmt::While { cond, body, .. } => {
                calls_in_expr(cond, names, out);
                calls_in_block(body, names, out);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        calls_in_expr(t, names, out);
    }
}

/// Lane 504 (B-1294, DECISIONS 117.504 D1): the user functions that may `set` a `Cell` field when they run. A `.set(v)` on a field
/// expression is the one syntactic mark of the operation (`set_method` accepts it nowhere else), so a function may set when its body
/// holds one, or calls (by name, to a fixed point) a function that may set, or calls a trait method (a static, bound or `dyn` call:
/// `Trait::m[X]`) of a name that some impl method sets. A spawned call is no edge (spawn is an indirection, as for `self_calls`).
fn cell_setters(prog: &Program) -> HashSet<String> {
    let fns: HashSet<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
    let mut methods: HashMap<&str, Vec<&str>> = HashMap::new();
    for f in &prog.fns {
        if let (Some(a), Some(b)) = (f.name.find("::"), f.name.find('[')) {
            if a + 2 <= b {
                methods.entry(&f.name[a + 2..b]).or_default().push(f.name.as_str());
            }
        }
    }
    let mut setters: HashSet<&str> = HashSet::new();
    let mut edges: Vec<(&str, Vec<&str>)> = Vec::new();
    for f in &prog.fns {
        let mut scan = SetScan { fns: &fns, methods: &methods, sets: false, calls: Vec::new(), set_roots: Vec::new(), call_args: Vec::new(), shadow: Vec::new() };
        scan.block(&f.body);
        if scan.sets {
            setters.insert(f.name.as_str());
        }
        edges.push((f.name.as_str(), scan.calls));
    }
    loop {
        let mut grew = false;
        for (f, calls) in &edges {
            if !setters.contains(f) && calls.iter().any(|c| setters.contains(c)) {
                setters.insert(f);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    setters.into_iter().map(str::to_string).collect()
}

/// Lane 515 (DECISIONS 117.515 D1): for each user function (not an impl method: an arena value is no argument of a trait or `dyn`
/// call, E0202) the `borrow` parameters it may set a cell through: the body has `p.f.set(v)` on a path rooted at the parameter, or
/// passes the parameter (a bare name or a field path of it) as an argument that a callee sets through, to a fixed point. The
/// engines pass such a parameter as a `var` one (lower.rs `lend_cells_as_var`), so the callee's set is the caller's.
pub fn cell_set_params(prog: &Program) -> HashMap<String, Vec<bool>> {
    let fns: HashSet<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
    let methods: HashMap<&str, Vec<&str>> = HashMap::new();
    let by_name: HashMap<&str, &FnDef> = prog.fns.iter().filter(|f| !f.impl_method).map(|f| (f.name.as_str(), f)).collect();
    let mut sets: HashMap<&str, Vec<bool>> = by_name.iter().map(|(n, f)| (*n, vec![false; f.params.len()])).collect();
    let mut calls: Vec<(&str, usize, &str, usize)> = Vec::new();
    for f in by_name.values() {
        let mut scan = SetScan { fns: &fns, methods: &methods, sets: false, calls: Vec::new(), set_roots: Vec::new(), call_args: Vec::new(), shadow: Vec::new() };
        scan.block(&f.body);
        let index = |root: &str| f.params.iter().position(|p| p.name == root && p.ty.name == "borrow");
        for r in &scan.set_roots {
            if let Some(i) = index(r) {
                sets.get_mut(f.name.as_str()).expect("listed")[i] = true;
            }
        }
        for (callee, roots) in &scan.call_args {
            for (j, r) in roots.iter().enumerate() {
                if let Some(i) = r.and_then(index) {
                    calls.push((f.name.as_str(), i, callee, j));
                }
            }
        }
    }
    loop {
        let mut grew = false;
        for (f, i, callee, j) in &calls {
            if sets.get(callee).is_some_and(|v| v.get(*j).copied().unwrap_or(false)) && !sets[f][*i] {
                sets.get_mut(f).expect("listed")[*i] = true;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    sets.into_iter().filter(|(_, v)| v.iter().any(|b| *b)).map(|(n, v)| (n.to_string(), v)).collect()
}

/// One body for `cell_setters`: whether it holds a `.set(v)` on a field, and the user functions it may call.
struct SetScan<'a> {
    fns: &'a HashSet<&'a str>,
    methods: &'a HashMap<&'a str, Vec<&'a str>>,
    sets: bool,
    calls: Vec<&'a str>,
    /// Lane 515: the root name of every `root.f.set(v)` (the first name of the field path), and for every call of a user function
    /// the root name of each argument (`None` when the argument is not a bare name or a field path).
    set_roots: Vec<&'a str>,
    call_args: Vec<(&'a str, Vec<Option<&'a str>>)>,
    /// Lane 515: the names bound by a `let`, `var`, destructuring, `with` or `match` arm that are in scope here: a root of one of
    /// them is that local, not a parameter of the same name.
    shadow: Vec<&'a str>,
}

/// Lane 515: the names a pattern binds.
fn pat_names<'a>(p: &'a Pat, out: &mut Vec<&'a str>) {
    match p {
        Pat::Bind(n) => out.push(n),
        Pat::Variant { binds, .. } => out.extend(binds.iter().map(String::as_str).filter(|b| *b != "_")),
        Pat::Or(ps) => ps.iter().for_each(|q| pat_names(q, out)),
        Pat::Nest { subs, .. } => subs.iter().for_each(|q| pat_names(q, out)),
        Pat::Wild | Pat::Lit(..) => {}
    }
}

/// Lane 515: the name an argument or a `set` receiver is rooted at: `s`, `s.f` and `s.f.g` are rooted at `s`.
fn root_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Var(n) => Some(n),
        ExprKind::Field { base, .. } => root_name(base),
        _ => None,
    }
}

impl<'a> SetScan<'a> {
    fn block(&mut self, b: &'a Block) {
        let mark = self.shadow.len();
        for s in &b.stmts {
            match s {
                Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                    self.expr(value);
                    self.shadow.push(name);
                }
                Stmt::LetFields { fields, value, .. } => {
                    self.expr(value);
                    self.shadow.extend(fields.iter().map(String::as_str));
                }
                Stmt::LetPair { tx, rx, value, .. } => {
                    self.expr(value);
                    self.shadow.push(tx);
                    self.shadow.push(rx);
                }
                Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } => self.expr(value),
                Stmt::IndexAssign { index, value, .. } => {
                    self.expr(index);
                    self.expr(value);
                }
                Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => self.expr(e),
                Stmt::While { cond, body, .. } => {
                    self.expr(cond);
                    self.block(body);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
        }
        if let Some(t) = &b.tail {
            self.expr(t);
        }
        self.shadow.truncate(mark);
    }

    fn by_method(&mut self, name: &str) {
        if let Some(impls) = self.methods.get(name) {
            self.calls.extend(impls.iter().copied());
        }
    }

    fn expr(&mut self, e: &'a Expr) {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
            ExprKind::Call { name, args, .. } => {
                if let Some(f) = self.fns.get(name.as_str()) {
                    self.calls.push(f);
                    self.call_args.push((f, args.iter().map(|a| root_name(a).filter(|r| !self.shadow.contains(r))).collect()));
                }
                // `race(f, g)` and `retry(f)` run the functions they are given (R-SCP-2, R-SND-5).
                if name == "race" || name == "retry" {
                    for a in args {
                        if let ExprKind::Var(f) = &a.kind {
                            if let Some(f) = self.fns.get(f.as_str()) {
                                self.calls.push(f);
                            }
                        }
                    }
                }
                args.iter().for_each(|a| self.expr(a));
            }
            ExprKind::StaticCall { name, args, .. } => {
                self.by_method(name);
                args.iter().for_each(|a| self.expr(a));
            }
            ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => args.iter().for_each(|a| self.expr(a)),
            ExprKind::Method { recv, name, args, .. } => {
                if name == "set" && args.len() == 1 && matches!(recv.kind, ExprKind::Field { .. }) {
                    self.sets = true;
                    self.set_roots.extend(root_name(recv).filter(|r| !self.shadow.contains(r)));
                }
                if !crate::checker::builtin_method_call(name, args.len()) {
                    self.by_method(name);
                }
                self.expr(recv);
                args.iter().for_each(|a| self.expr(a));
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(index);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => self.expr(x),
            ExprKind::Field { base, .. } => self.expr(base),
            ExprKind::Decode { arg, .. } => self.expr(arg),
            ExprKind::Is { scrut, .. } => self.expr(scrut),
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                self.block(then);
                if let Some(b) = els {
                    self.block(b);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => self.block(b),
            ExprKind::With { name, value, body, .. } => {
                self.expr(value);
                self.shadow.push(name);
                self.block(body);
                self.shadow.pop();
            }
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().for_each(|(_, f)| self.expr(f)),
            ExprKind::Arena { budget, block, .. } => {
                if let Some(b) = budget {
                    self.expr(b);
                }
                self.block(block);
            }
            ExprKind::Match { scrut, arms } => {
                self.expr(scrut);
                for a in arms {
                    let mark = self.shadow.len();
                    pat_names(&a.pat, &mut self.shadow);
                    self.expr(&a.body);
                    self.shadow.truncate(mark);
                }
            }
            ExprKind::Select { arms, .. } => {
                use crate::parser::SelectArmKind;
                for a in arms {
                    let mark = self.shadow.len();
                    match &a.kind {
                        SelectArmKind::Recv { bind, chan } | SelectArmKind::CtxDone { bind, ctx: chan } => {
                            self.expr(chan);
                            if bind != "_" {
                                self.shadow.push(bind);
                            }
                        }
                        SelectArmKind::Send { chan, val } => {
                            self.expr(chan);
                            self.expr(val);
                        }
                        SelectArmKind::After(ms) => self.expr(ms),
                        SelectArmKind::Default => {}
                    }
                    self.expr(&a.body);
                    self.shadow.truncate(mark);
                }
            }
        }
    }
}

/// The Idempotent marker of a builtin (R-SND-8, DECISIONS.md 19.19): `Some(true)` when a builtin may
/// run in an idempotent body, `Some(false)` when it may not, `None` when the name is not a builtin
/// with a marker here (a user function, or a builtin whose effect is checked as a declared effect).
pub fn builtin_marker(name: &str) -> Option<bool> {
    match name {
        "print" | "__bench" | "__unit" | "log" | "own" | "classify" | "__cls_unwrap" | "Ok" | "Err" | "Some" | "None" | "decode" | "raw_input" | "channel" | "parse_int" | "int_str" | "parse_float" | "sqrt" | "abs" | "float_bits" | "float_from_bits" | "_par_threads" => Some(true),
        "raw_line" | "eprint" => Some(false),
        "net_call" | "disk_write" | "disk_sync" | "send" | "__cls_audit_send" | "recv" | "try_recv" | "cancel" | "yield" | "race" => Some(false),
        n if n.starts_with("__rt_ctx_") || n.starts_with("__rt_drain_") || n.starts_with("__syncx_") => Some(false),
        // The clocks (lane 078) read the host or the seeded virtual time: two calls differ, so not Idempotent.
        "wall_clock_ms" | "monotonic_ms" | "runtime_stat" => Some(false),
        // Host I/O is not idempotent (R-IO-6); `arg` only reads the command line.
        "arg" => Some(true),
        "file_open" | "file_open_read" | "file_create" | "file_open_append" | "file_append" | "file_sync" | "file_read_at"
        | "file_size" | "file_truncate" | "dir_create" | "dir_sync" | "dir_list" | "file_unlink" | "file_mtime" | "dir_lock" | "file_rename" | "file_replace" | "tcp_listen" | "tcp_listen_at" | "tcp_accept" | "tcp_connect" | "tcp_connect_to" | "tcp_peer_ip4" | "tcp_listener_port" | "tcp_read" | "stdin_read" | "tcp_write" | "tcp_sendfile" | "exit" | "net_deadline" | "test_clock_advance" => {
            Some(false)
        }
        n if crate::checker::is_bytes_builtin(n) || crate::checker::is_vec_builtin(n) => Some(true),
        _ => None,
    }
}

#[cfg(test)]
thread_local! {
    /// Test only (lane 126, V3): skips the "also passed in another argument" half of R-VAR-4 on this thread.
    pub static BYPASS_R_VAR_4_ARGS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Every bare name that `e` can yield (lane 466, D2, B-1578; lane 446 had the one name that every branch yields): the name itself,
/// or the names of the branches of a block, `if` (with its `else`) or `match`, recursively, in order and without repeats. A branch
/// that cannot yield (`exit(..)`, or a block that ends in `return`, `break` or `continue`) contributes nothing; so does a branch
/// that yields something other than a bare name (a call result, a literal, a field path), and it no longer hides the other
/// branches. A name that a block declares (`let`, `var`, a destructuring) or that a `match` arm binds is another variable, so
/// that branch contributes nothing for it. A `with` block yields what its body yields, without the resource name it binds (lane 466b).
fn yielded_names(e: &Expr) -> Vec<&str> {
    fn push<'a>(out: &mut Vec<&'a str>, names: Vec<&'a str>) {
        for n in names {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    fn block_yield(b: &Block) -> Vec<&str> {
        if b.stmts.iter().any(stmt_diverges) {
            return Vec::new();
        }
        let Some(tail) = b.tail.as_deref() else {
            return Vec::new();
        };
        let declared = |n: &str| {
            b.stmts.iter().any(|s| match s {
                Stmt::Let { name, .. } | Stmt::Var { name, .. } => name == n,
                Stmt::LetPair { tx, rx, .. } => tx == n || rx == n,
                Stmt::LetFields { fields, .. } => fields.iter().any(|f| f == n),
                _ => false,
            })
        };
        yields(tail).into_iter().filter(|n| !declared(n)).collect()
    }
    fn binds(p: &Pat, n: &str) -> bool {
        match p {
            Pat::Bind(b) => b == n,
            Pat::Variant { binds, .. } => binds.iter().any(|b| b == n),
            Pat::Or(ps) | Pat::Nest { subs: ps, .. } => ps.iter().any(|q| binds(q, n)),
            Pat::Wild | Pat::Lit(..) => false,
        }
    }
    fn yields(e: &Expr) -> Vec<&str> {
        match &e.kind {
            ExprKind::Var(n) => vec![n.as_str()],
            // Lane 894 (B-2070): a field path yields its root, as a `borrow` of the field is a borrow of the root.
            ExprKind::Field { .. } => field_path_root(e).into_iter().collect(),
            ExprKind::Block(b) => block_yield(b),
            ExprKind::If { then, els: Some(els), .. } => {
                let mut out = block_yield(then);
                push(&mut out, block_yield(els));
                out
            }
            ExprKind::Match { arms, .. } => {
                let mut out = Vec::new();
                for a in arms {
                    push(&mut out, yields(&a.body).into_iter().filter(|n| !binds(&a.pat, n)).collect());
                }
                out
            }
            // Lane 466b (validator 466a S1): a `with` block yields what its body yields, except the resource name it binds.
            ExprKind::With { name, body, .. } => block_yield(body).into_iter().filter(|n| *n != name.as_str()).collect(),
            ExprKind::Select { arms, .. } => {
                let mut out = Vec::new();
                for a in arms {
                    let b = a.kind.bind();
                    push(&mut out, yields(&a.body).into_iter().filter(|n| Some(*n) != b).collect());
                }
                out
            }
            _ => Vec::new(),
        }
    }
    // Lane 894: a field path is lent as a whole argument only through `view_lends`; a block, `if` or `match` yields its root.
    if matches!(e.kind, ExprKind::Field { .. }) {
        return Vec::new();
    }
    yields(e)
}

/// A pure scalar read (R-VAR-4, lane 126): a literal, a name, an operator on such, or a read builtin of a named buffer
/// with such arguments. It changes nothing and is evaluated, left to right, before the call that changes a buffer starts.
/// A program's own function of a builtin's name is the function called (DECISIONS 70.13), so it is never a builtin read
/// (B-685, DECISIONS 107.1): `sigs` holds the user functions.
fn pure_scalar_read(e: &Expr, sigs: &HashMap<String, Sig>) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Var(_) => true,
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) => pure_scalar_read(x, sigs),
        ExprKind::Binary { lhs, rhs, .. } => pure_scalar_read(lhs, sigs) && pure_scalar_read(rhs, sigs),
        ExprKind::Call { name, args, .. } => {
            let buf = matches!(name.as_str(), "bytes_len" | "bytes_get" | "bytes_get_i16" | "bytes_get_i32" | "bytes_get_i64" | "bytes_get_i8" | "bytes_get_u16" | "bytes_get_u32" | "bytes_get_u64" | "bytes_get_be" | "crc32c" | "crc32c_update" | "widen" | "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "bytes_hash64" | "str_hash64");
            buf && !sigs.contains_key(name.as_str()) && args.iter().all(|a| matches!(a.kind, ExprKind::Var(_)) || pure_scalar_read(a, sigs))
        }
        _ => false,
    }
}

/// A variable, or a field of a place.
fn is_place(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Var(_) => true,
        ExprKind::Field { base, .. } => is_place(base),
        _ => false,
    }
}

/// `x.f.g` as written, for a diagnostic.
fn render_field_path(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Field { base, name } => format!("{}.{}", render_field_path(base), name),
        ExprKind::Var(n) => n.clone(),
        _ => "..".to_string(),
    }
}

/// Fix round 324b (B-730): the local or parameter a field path `x.f`, `x.f.g` starts at. A bare name has no field path.
/// B-1682: whether `e` contains an early exit (`?`, `return`, `break`, `continue`) that leaves the enclosing call.
/// `?` inside `try { ... }` and `break`/`continue` inside a nested `while` stay inside those blocks.
/// B-1692: whether a statement unconditionally diverges (`return`, `break`, `continue`, or a diverging expression),
/// making any following statements or tail in its block unreachable.
fn stmt_diverges(s: &Stmt) -> bool {
    match s {
        Stmt::Return(..) | Stmt::Break(_) | Stmt::Continue(_) => true,
        Stmt::Expr(e) | Stmt::Discard(e) => expr_diverges(e),
        _ => false,
    }
}

fn expr_diverges(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { name, .. } => name == "exit",
        ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => {
            b.stmts.iter().any(stmt_diverges) || b.tail.as_deref().is_some_and(expr_diverges)
        }
        ExprKind::If { then, els: Some(els), .. } => {
            (then.stmts.iter().any(stmt_diverges) || then.tail.as_deref().is_some_and(expr_diverges))
                && (els.stmts.iter().any(stmt_diverges) || els.tail.as_deref().is_some_and(expr_diverges))
        }
        ExprKind::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| expr_diverges(&a.body)),
        ExprKind::Select { arms, .. } => !arms.is_empty() && arms.iter().all(|a| expr_diverges(&a.body)),
        _ => false,
    }
}

fn early_exit_in(e: &Expr) -> Option<&'static str> {
    fn block(b: &Block, in_try: bool, in_loop: bool) -> Option<&'static str> {
        for s in &b.stmts {
            if let Some(k) = stmt(s, in_try, in_loop) {
                return Some(k);
            }
        }
        b.tail.as_deref().and_then(|t| expr(t, in_try, in_loop))
    }
    fn stmt(s: &Stmt, in_try: bool, in_loop: bool) -> Option<&'static str> {
        match s {
            Stmt::Return(e, _) => expr(e, in_try, in_loop).or(Some("return")),
            Stmt::Break(_) => (!in_loop).then_some("break"),
            Stmt::Continue(_) => (!in_loop).then_some("continue"),
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value) => expr(value, in_try, in_loop),
            Stmt::IndexAssign { index, value, .. } => expr(index, in_try, in_loop).or_else(|| expr(value, in_try, in_loop)),
            Stmt::While { cond, body, .. } => expr(cond, in_try, in_loop).or_else(|| block(body, in_try, true)),
        }
    }
    fn expr(e: &Expr, in_try: bool, in_loop: bool) -> Option<&'static str> {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => None,
            ExprKind::Try(inner, _) => expr(inner, in_try, in_loop).or_else(|| (!in_try).then_some("?")),
            ExprKind::TryBlock(b) => block(b, true, in_loop),
            ExprKind::Block(b) => block(b, in_try, in_loop),
            ExprKind::Arena { budget, block: b, .. } => budget.as_deref().and_then(|x| expr(x, in_try, in_loop)).or_else(|| block(b, in_try, in_loop)),
            ExprKind::With { value, body, .. } => expr(value, in_try, in_loop).or_else(|| block(body, in_try, in_loop)),
            ExprKind::If { cond, then, els } => expr(cond, in_try, in_loop)
                .or_else(|| block(then, in_try, in_loop))
                .or_else(|| els.as_ref().and_then(|b| block(b, in_try, in_loop))),
            ExprKind::Match { scrut, arms } => expr(scrut, in_try, in_loop)
                .or_else(|| arms.iter().find_map(|a| expr(&a.body, in_try, in_loop))),
            ExprKind::Select { arms, .. } => {
                use crate::parser::SelectArmKind;
                arms.iter().find_map(|a| {
                    let hdr = match &a.kind {
                        SelectArmKind::Recv { chan, .. }
                        | SelectArmKind::CtxDone { ctx: chan, .. }
                        | SelectArmKind::After(chan) => expr(chan, in_try, in_loop),
                        SelectArmKind::Send { chan, val } => expr(chan, in_try, in_loop).or_else(|| expr(val, in_try, in_loop)),
                        SelectArmKind::Default => None,
                    };
                    hdr.or_else(|| expr(&a.body, in_try, in_loop))
                })
            }
            ExprKind::Call { args, .. }
            | ExprKind::Spawn { args, .. }
            | ExprKind::Variant { args, .. }
            | ExprKind::StaticCall { args, .. }
            | ExprKind::VecLit(args) => args.iter().find_map(|a| expr(a, in_try, in_loop)),
            ExprKind::Method { recv, args, .. } => expr(recv, in_try, in_loop).or_else(|| args.iter().find_map(|a| expr(a, in_try, in_loop))),
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().find_map(|(_, f)| expr(f, in_try, in_loop)),
            ExprKind::Binary { lhs, rhs, .. } => expr(lhs, in_try, in_loop).or_else(|| expr(rhs, in_try, in_loop)),
            ExprKind::Index { base, index } => expr(base, in_try, in_loop).or_else(|| expr(index, in_try, in_loop)),
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Is { scrut: x, .. } => {
                expr(x, in_try, in_loop)
            }
            ExprKind::Decode { arg, .. } => expr(arg, in_try, in_loop),
        }
    }
    expr(e, false, false)
}

fn field_path_root(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Field { base, .. } => match &base.kind {
            ExprKind::Var(n) => Some(n.as_str()),
            ExprKind::Field { .. } => field_path_root(base),
            _ => None,
        },
        _ => None,
    }
}

/// Fix round 324b: the name `n` occurs in `e` in any way (a read, a move, a `var` pass, an assignment, a block, a nested
/// call, a spawn). Conservative: a shadowing binding inside `e` still counts.
fn mentions_name(e: &Expr, n: &str) -> bool {
    let any = |v: &[Expr]| v.iter().any(|a| mentions_name(a, n));
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => false,
        ExprKind::Var(v) => v == n,
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => any(args),
        ExprKind::VecLit(elems) => any(elems),
        ExprKind::Binary { lhs, rhs, .. } => mentions_name(lhs, n) || mentions_name(rhs, n),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => mentions_name(x, n),
        ExprKind::Field { base, .. } => mentions_name(base, n),
        ExprKind::Index { base, index } => mentions_name(base, n) || mentions_name(index, n),
        ExprKind::If { cond, then, els } => mentions_name(cond, n) || block_mentions(then, n) || els.as_ref().is_some_and(|b| block_mentions(b, n)),
        ExprKind::Block(b) | ExprKind::TryBlock(b) => block_mentions(b, n),
        ExprKind::With { value, body, .. } => mentions_name(value, n) || block_mentions(body, n),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, f)| mentions_name(f, n)),
        ExprKind::Arena { budget, block, .. } => budget.as_ref().is_some_and(|b| mentions_name(b, n)) || block_mentions(block, n),
        ExprKind::Decode { arg, .. } => mentions_name(arg, n),
        ExprKind::Method { recv, args, .. } => mentions_name(recv, n) || any(args),
        ExprKind::Match { scrut, arms } => mentions_name(scrut, n) || arms.iter().any(|a| mentions_name(&a.body, n)),
        ExprKind::Select { arms, .. } => {
            use crate::parser::SelectArmKind;
            arms.iter().any(|a| {
                let hdr = match &a.kind {
                    SelectArmKind::Recv { chan, .. }
                    | SelectArmKind::CtxDone { ctx: chan, .. }
                    | SelectArmKind::After(chan) => mentions_name(chan, n),
                    SelectArmKind::Send { chan, val } => mentions_name(chan, n) || mentions_name(val, n),
                    SelectArmKind::Default => false,
                };
                hdr || mentions_name(&a.body, n)
            })
        }
        ExprKind::Is { scrut, .. } => mentions_name(scrut, n),
    }
}

fn block_mentions(b: &Block, n: &str) -> bool {
    b.stmts.iter().any(|s| match s {
        Stmt::Let { value, .. }
        | Stmt::LetPair { value, .. }
        | Stmt::Var { value, .. } => mentions_name(value, n),
        Stmt::LetFields { value, .. } => mentions_name(value, n),
        Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => mentions_name(e, n),
        Stmt::Assign { base, value, .. } => base == n || mentions_name(value, n),
        Stmt::IndexAssign { base, index, value, .. } => base == n || mentions_name(index, n) || mentions_name(value, n),
        Stmt::SetVar { name, value, .. } => name == n || mentions_name(value, n),
        Stmt::While { cond, body, .. } => mentions_name(cond, n) || block_mentions(body, n),
        Stmt::Break(_) | Stmt::Continue(_) => false,
    }) || b.tail.as_ref().is_some_and(|t| mentions_name(t, n))
}

/// Fix round 324b: `e` uses `n` only as the start of field reads (`n.f`, `n.f.g`), possibly inside an operator on such
/// reads. Such an expression changes and moves nothing: it is the one use of the root that may share a call with a read
/// builtin's field read (`bytes_eq(r.a, 0, r.b, 0, 4)`, `bytes_get(r.buf, r.n)`).
fn only_field_reads(e: &Expr, n: &str, sigs: &HashMap<String, Sig>) -> bool {
    if field_path_root(e) == Some(n) {
        return true;
    }
    match &e.kind {
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) => only_field_reads(x, n, sigs),
        ExprKind::Binary { lhs, rhs, .. } => only_field_reads(lhs, n, sigs) && only_field_reads(rhs, n, sigs),
        // A read builtin of such reads (`bytes_len(r.buf)`) is one more read: it changes and moves nothing. A program's own
        // function of that name is the function called (B-685), so it is not one.
        ExprKind::Call { name, args, .. }
            if matches!(name.as_str(), "bytes_len" | "bytes_get" | "bytes_get_i16" | "bytes_get_i32" | "bytes_get_i64" | "bytes_get_be" | "bytes_eq" | "bytes_eq_str" | "crc32c" | "widen" | "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "bytes_hash64" | "str_hash64")
                && !sigs.contains_key(name.as_str()) =>
        {
            args.iter().all(|a| only_field_reads(a, n, sigs))
        }
        _ => !mentions_name(e, n),
    }
}

/// The calls a function makes to itself, as (function name, line) in body order (B-479, W1612). A spawned call is not a call.
pub(crate) fn self_calls(prog: &Program) -> Vec<(String, usize)> {
    let names = CallNames::new(prog, false);
    let mut v = Vec::new();
    for f in &prog.fns {
        let mut out = Vec::new();
        calls_in_block(&f.body, &names, &mut out);
        v.extend(out.into_iter().filter(|(n, _)| *n == f.name).map(|(n, l)| (n, l)));
    }
    v
}

fn calls_in_expr(e: &Expr, names: &CallNames, out: &mut Vec<(String, usize)>) {
    match &e.kind {
        ExprKind::Index { base, index } => {
            calls_in_expr(base, names, out);
            calls_in_expr(index, names, out);
        }
        ExprKind::VecLit(elems) => {
            for a in elems {
                calls_in_expr(a, names, out);
            }
        }
        ExprKind::Call { name, args, .. } => {
            if names.fns.contains(name.as_str()) || builtin_marker(name) == Some(false) {
                out.push((name.clone(), e.line));
            }
            if names.with_methods && !names.fns.contains(name.as_str()) {
                if name == "retry" && !names.for_idem {
                    if let Some(ExprKind::Var(target)) = args.first().map(|a| &a.kind) {
                        if names.fns.contains(target.as_str()) {
                            out.push((target.clone(), e.line));
                        }
                    }
                } else if name == "race" {
                    for a in args {
                        if let ExprKind::Var(branch) = &a.kind {
                            if names.fns.contains(branch.as_str()) {
                                out.push((branch.clone(), e.line));
                            }
                        }
                    }
                }
            }
            for a in args {
                calls_in_expr(a, names, out);
            }
        }
        ExprKind::Spawn { name, args, .. } => {
            if names.for_idem && (names.fns.contains(name.as_str()) || builtin_marker(name) == Some(false)) {
                out.push((name.clone(), e.line));
            }
            for a in args {
                calls_in_expr(a, names, out);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            calls_in_expr(lhs, names, out);
            calls_in_expr(rhs, names, out);
        }
        ExprKind::Neg(inner, _) | ExprKind::BitNot(inner, _) | ExprKind::Not(inner) => {
            calls_in_expr(inner, names, out)
        }
        ExprKind::Try(inner, conv) => {
            calls_in_expr(inner, names, out);
            if names.for_idem {
                if let Some(conv_fn) = conv.borrow().as_deref() {
                    out.push((conv_fn.to_string(), e.line));
                }
            }
        }
        ExprKind::If { cond, then, els } => {
            calls_in_expr(cond, names, out);
            calls_in_block(then, names, out);
            if let Some(b) = els {
                calls_in_block(b, names, out);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => calls_in_block(b, names, out),
        ExprKind::With { value, body, conv, .. } => {
            calls_in_expr(value, names, out);
            calls_in_block(body, names, out);
            if names.for_idem {
                if let Some(conv_fn) = conv.borrow().as_deref() {
                    out.push((conv_fn.to_string(), e.line));
                }
            }
        }
        ExprKind::Decode { arg, .. } => calls_in_expr(arg, names, out),
        ExprKind::NewIn { fields, .. } => {
            for (_, a) in fields {
                calls_in_expr(a, names, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, a) in fields {
                calls_in_expr(a, names, out);
            }
        }
        ExprKind::Variant { args, .. } => {
            for a in args {
                calls_in_expr(a, names, out);
            }
        }
        ExprKind::StaticCall { name, args, site, .. } => {
            for a in args {
                calls_in_expr(a, names, out);
            }
            if names.for_idem {
                if let Some(full) = site.borrow().as_deref() {
                    out.push((full.to_string(), e.line));
                    if let Some((tr, _)) = impl_method_parts(full) {
                        for f in names.methods.get(name.as_str()).into_iter().flatten() {
                            if f != full && impl_method_parts(f).is_some_and(|(ftr, _)| ftr == tr) {
                                out.push((f.clone(), e.line));
                            }
                        }
                    }
                } else {
                    for f in names.methods.get(name.as_str()).into_iter().flatten() {
                        out.push((f.clone(), e.line));
                    }
                }
            } else if names.with_methods {
                let borrowed_site = site.borrow();
                if let Some(full) = borrowed_site.as_deref().filter(|f| names.fns.contains(*f)) {
                    out.push((full.to_string(), e.line));
                } else {
                    let node = match borrowed_site.as_deref().and_then(impl_method_parts) {
                        Some((tr, _)) => format!("$method::{}::{}", tr, name),
                        None => format!("$method::{}", name),
                    };
                    out.push((node, e.line));
                }
            }
        }
        ExprKind::Field { base, .. } => calls_in_expr(base, names, out),
        ExprKind::Method { recv, name, args, site } => {
            calls_in_expr(recv, names, out);
            for a in args {
                calls_in_expr(a, names, out);
            }
            // lane 035 review (batch A): a trait method call (static or `dyn`) may run any impl of its name, so it is an
            // edge to each of them for the riverflow check (R-RVR-1).
            if names.with_methods && !crate::checker::builtin_method_call(name, args.len()) {
                let borrowed_site = site.borrow();
                if let Some(full) = borrowed_site.as_deref().filter(|f| names.fns.contains(*f)) {
                    out.push((full.to_string(), e.line));
                } else if names.for_idem {
                    if let Some(full) = borrowed_site.as_deref() {
                        out.push((full.to_string(), e.line));
                    }
                    for f in names.methods.get(name.as_str()).into_iter().flatten() {
                        out.push((f.clone(), e.line));
                    }
                } else {
                    let node = match borrowed_site.as_deref().and_then(impl_method_parts) {
                        Some((tr, _)) => format!("$method::{}::{}", tr, name),
                        None => format!("$method::{}", name),
                    };
                    out.push((node, e.line));
                }
            }
        }
        ExprKind::Is { scrut, .. } => calls_in_expr(scrut, names, out),
        ExprKind::Match { scrut, arms } => {
            calls_in_expr(scrut, names, out);
            for arm in arms {
                calls_in_expr(&arm.body, names, out);
            }
        }
        ExprKind::Select { arms, .. } => {
            use crate::parser::SelectArmKind;
            for arm in arms {
                match &arm.kind {
                    SelectArmKind::Recv { chan, .. }
                    | SelectArmKind::CtxDone { ctx: chan, .. }
                    | SelectArmKind::After(chan) => calls_in_expr(chan, names, out),
                    SelectArmKind::Send { chan, val } => {
                        calls_in_expr(chan, names, out);
                        calls_in_expr(val, names, out);
                    }
                    SelectArmKind::Default => {}
                }
                calls_in_expr(&arm.body, names, out);
            }
        }
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
    }
}

/// Whether `a` and `b` are close spellings (equal ignoring case, or one edit apart), for "did you mean".
fn near_name(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if a == b {
        return false;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let i = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let (ra, rb) = (&a[i..], &b[i..]);
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Equal => ra[1..] == rb[1..],
        std::cmp::Ordering::Greater => ra[1..] == rb[..],
        std::cmp::Ordering::Less => ra[..] == rb[1..],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker;
    use crate::parser::parse;

    /// Explicit `impl Error` items for the error types the tests use. Appended to a source, so the
    /// line numbers the assertions name stay the same.
    const IMPLS: &str = "\nimpl Error for String { code: \"E_STR\", retryable: false, personal: false }\n\
impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\n\
impl Error for Record { code: \"E_REC\", retryable: false, personal: false }\n";

    fn with_impls(src: &str) -> String {
        format!("{}{}", src, IMPLS)
    }

    /// Effect check, then type check, as `front_end` does.
    fn errs(src: &str) -> Vec<String> {
        let prog = parse(src).expect("parses");
        let report = checker::check(&prog);
        assert!(report.errors.is_empty(), "effect errors: {:?}", report.errors);
        check(&prog, &report.inferred)
    }

    fn assert_ok(src: &str) {
        let e = errs(src);
        assert!(e.is_empty(), "expected no errors, got {:?}", e);
    }

    /// Exactly one error, with this code, at this line.
    fn assert_one(src: &str, code: &str, line: usize) {
        let e = errs(src);
        assert_eq!(e.len(), 1, "expected one error, got {:?}", e);
        let prefix = format!("error[{}]:", code);
        assert!(e[0].starts_with(&prefix), "{}", e[0]);
        assert!(e[0].lines().next().unwrap_or("").ends_with(&format!("at line {}", line)), "{}", e[0]);
    }

    // ----- lane 122 (DECISIONS 103.79): every type that can hold arena memory is unique-kind -----

    /// Whether a value of this type can hold arena memory: only `bytes_new_in` makes it, so a `Bytes` or a value with one
    /// inside. Narrower than `holds_unique` where the region check keeps arena values out: a channel or sender (a send
    /// of an arena value is E0202), a receiver, a join handle (spawn capture and return from an arena are E0202), and a
    /// name with no declaration (it has no values). A cell holds values of its holder's arena only (E0204).
    fn holds_arena_memory(ck: &Ck, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match ck.resolve(t) {
            Ty::Unique(x) | Ty::Cell(x) | Ty::Borrow(x) => holds_arena_memory(ck, &x, seen),
            Ty::Result(e, x) => holds_arena_memory(ck, &e, seen) || holds_arena_memory(ck, &x, seen),
            Ty::Named(n, _) if n == "Bytes" => true,
            Ty::Named(n, _) => seen.insert(n.clone()) && ck.adts.get(&n).is_some_and(|d| d.fields.iter().any(|(_, ft)| holds_arena_memory(ck, ft, seen))),
            _ => false,
        }
    }

    /// Unique-kind as R-OWN-10 decides it; a borrow (a parameter mode, never a field) takes the kind of what it borrows.
    fn unique_kind(ck: &Ck, t: &Ty) -> bool {
        match ck.resolve(t) {
            Ty::Borrow(x) => ck.unique_field(&x),
            other => ck.unique_field(&other),
        }
    }

    /// Lane 112 (C4): unification compares regions, and a type variable never takes a region its scope cannot see. A checker that
    /// drops the region from `unify` fails this test and the R-REG rule tests.
    #[test]
    fn unify_compares_regions_and_checks_the_level_of_a_type_variable() {
        let prog = parse("pub fn main() {\n    print(1)\n}\n").expect("parses");
        let report = checker::check(&prog);
        let mut ck = check_pass_ck(&prog, &report.inferred, None).0;
        let outer_var = ck.fresh();
        ck.arenas.push(("o".to_string(), None));
        let o = ck.arenas.len() - 1;
        ck.regions.push(o);
        ck.arenas.push(("i".to_string(), Some(o)));
        let i = ck.arenas.len() - 1;
        ck.regions.push(i);
        let inner_var = ck.fresh();
        let bytes_at = |r: usize| Ty::Unique(Box::new(Ty::At(Box::new(Ty::Named("Bytes".to_string(), Vec::new())), r)));
        assert!(!ck.unify(&bytes_at(i), &bytes_ty()), "a buffer of `i` is not a heap buffer");
        assert!(!ck.unify(&bytes_at(i), &bytes_at(o)), "two regions are two types");
        assert!(ck.unify(&bytes_at(i), &bytes_at(i)));
        assert!(!ck.unify(&outer_var, &bytes_at(i)), "a variable made outside `i` takes no type of `i`");
        assert!(ck.unify(&inner_var, &bytes_at(o)), "a variable made inside `i` may take a type of the enclosing `o`");
        assert_eq!(erase(&ck.zonk(&inner_var)), bytes_ty());
    }

    /// Lane 504 (B-1294, D1): the functions that may set a cell field are those with a `.set(..)` on a field, those that call one (to a
    /// fixed point, also through recursion), and those that call a trait method of a name that an impl method sets. A function that
    /// only reads a cell, or only calls such functions, is not one.
    #[test]
    fn cell_setters_follow_calls_and_trait_methods_by_name_b1294() {
        let src = "unique type Slot { b: Cell[Bytes], n: Int }\n\
sealed trait Rs { fn go(borrow self); }\n\
impl Rs for Slot { fn go(borrow self) { self.b.set(bytes_new(2)); } }\n\
trait Qu { fn peek(borrow self): Int; }\n\
impl Qu for Slot { fn peek(borrow self): Int { bytes_len(self.b.get()) } }\n\
fn direct(s: borrow Slot) { s.b.set(bytes_new(2)); }\n\
fn one(s: borrow Slot) { direct(s); }\n\
fn two(s: borrow Slot) { one(s); }\n\
fn ra(s: borrow Slot, n: Int) { if n > 0 { rb(s, n - 1); } }\n\
fn rb(s: borrow Slot, n: Int) { s.b.set(bytes_new(2)); ra(s, n); }\n\
fn by_method(s: borrow Slot) { s.go(); }\n\
fn in_a_while(s: borrow Slot) { var i = 0; while i < 2 { match i { 0 => direct(s), _ => print(i) }; i = i + 1; } }\n\
fn reads(s: borrow Slot): Int { bytes_len(s.b.get()) }\n\
fn reads_by_method(s: borrow Slot): Int { s.peek() }\n\
fn calls_a_reader(s: borrow Slot): Int { reads(s) + reads_by_method(s) }\n\
pub fn main() {}\n";
        let prog = parse(src).expect("parses");
        let set = cell_setters(&prog);
        let mut got: Vec<&str> = set.iter().map(|s| s.as_str()).collect();
        got.sort();
        assert_eq!(got, ["Rs::go[Slot]", "by_method", "direct", "in_a_while", "one", "ra", "rb", "two"], "{:?}", got);
    }

    /// Lane 504 (B-1294, D1): a call through a sealed `dyn` or a type parameter (`Trait::m[dyn]`, `Trait::m[T]`) reaches any implementor
    /// of `m`; a call of a concrete impl method is that method alone. A concrete type that is no implementor is not a setter.
    #[test]
    fn a_trait_call_through_dyn_or_a_bound_reaches_every_implementor_b1294() {
        let src = "unique type Slot { b: Cell[Bytes], n: Int }\n\
sealed trait Rs { fn go(borrow self); }\n\
impl Rs for Slot { fn go(borrow self) { self.b.set(bytes_new(2)); } }\n\
struct Pl { k: Int }\n\
impl Rs for Pl { fn go(borrow self) { print(self.k); } }\n\
trait Qu { fn peek(borrow self): Int; }\n\
impl Qu for Pl { fn peek(borrow self): Int { self.k } }\n\
pub fn main() {}\n";
        let prog = parse(src).expect("parses");
        let report = checker::check(&prog);
        let mut ck = check_pass_ck(&prog, &report.inferred, None).0;
        ck.tbounds = vec![("T".to_string(), vec!["Rs".to_string()])];
        assert!(ck.sets_a_cell("Rs::go[Slot]"), "the impl that sets");
        assert!(!ck.sets_a_cell("Rs::go[Pl]"), "the impl that does not set is that method alone");
        assert!(ck.sets_a_cell("Rs::go[dyn]"), "a `dyn` call reaches the implementor that sets");
        assert!(ck.sets_a_cell("Rs::go[T]"), "a bound call reaches the implementor that sets");
        assert!(!ck.sets_a_cell("Qu::peek[dyn]"), "no implementor of `peek` sets");
        assert!(!ck.sets_a_cell("Qu::peek[T]"));
        assert!(!ck.sets_a_cell("Rs::go[U]"), "a name that is neither a type parameter in scope nor an impl is no setter");
        assert!(!ck.sets_a_cell("main"));
    }

    #[test]
    fn every_type_that_can_hold_arena_memory_is_unique_kind() {
        let base = "impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\n\
struct K { n: Int, c: Cell[Int] }\nunique type U { b: Bytes, c: Cell[Bytes] }\nenum E { A(Int), B }\npub fn main() {\n    print(1)\n}\n";
        // Named structs and enums, each declared next to `base`: (source, declared names, accepted after lane 122).
        let decls: &[(&str, &[&str], bool)] = &[
            ("struct H { c: Cell[Bytes], n: Int }", &["H"], false),
            ("enum F { A(Cell[Bytes]), B }", &["F"], false),
            ("struct G { c: Cell[Option[Bytes]], n: Int }", &["G"], false),
            ("struct HU { c: Cell[U], n: Int }", &["HU"], false),
            ("struct HR { r: Result[IoError, Cell[Bytes]], n: Int }", &["HR"], false),
            ("struct HC { c: Cell[Cell[Bytes]], n: Int }", &["HC"], false),
            ("struct HN { h: HD }\nstruct HD { c: Cell[Bytes] }", &["HN", "HD"], false),
            ("struct S1 { b: Bytes }", &["S1"], false),
            ("enum E1 { A(Bytes), B }", &["E1"], false),
            ("struct HK { k: K, c: Cell[K], e: Cell[E] }", &["HK"], true),
            ("struct HCh { ch: Channel[Bytes], s: Sender[Bytes], cc: Channel[Cell[Bytes]], n: Int }", &["HCh"], true),
            ("unique type U2 { c: Cell[Bytes], r: Result[IoError, Cell[Bytes]] }", &["U2"], true),
            ("resource type R closes AppError { c: Cell[Bytes], fd: Int, on_unwind(self) { discard self.close(); } }", &["R"], true),
        ];
        let checked = |src: &str| {
            let prog = parse(src).expect("parses");
            let report = checker::check(&prog);
            assert!(report.errors.is_empty(), "effect errors: {:?}", report.errors);
            check_pass_ck(&prog, &report.inferred, None).0
        };
        let named = |ck: &mut Ck, n: &str| ck.conv(&Type { name: n.to_string(), args: Vec::new(), source: None, region: None }, true, 0);
        let (mut all, mut leaf_names) = (base.to_string(), vec!["K", "U", "E"]);
        let mut bad = Vec::new();
        for (decl, names, accepted) in decls {
            let mut c = checked(&format!("{}{}\n", base, decl));
            if !c.errs.is_empty() {
                assert!(!accepted, "`{}` is rejected: {:?}", decl, c.errs);
                continue;
            }
            for n in *names {
                let t = named(&mut c, n);
                if holds_arena_memory(&c, &t, &mut HashSet::new()) && !unique_kind(&c, &t) {
                    bad.push(format!("counted `{}` declared by `{}`", n, decl));
                }
            }
            if *accepted {
                all = format!("{}{}\n", all, decl);
                leaf_names.extend(names.iter());
            }
        }
        let mut ck = checked(&all);
        assert!(ck.errs.is_empty(), "{:?}", ck.errs);
        let mut leaves = vec![Ty::Int, Ty::Str, bytes_ty()];
        leaves.extend(leaf_names.iter().map(|n| named(&mut ck, n)));
        // The type forms, two deep over the leaves; a borrow (a parameter mode) only outermost. No arrays or tuples exist.
        let io = || Ty::Named("IoError".to_string(), Vec::new());
        let wraps: Vec<(&str, Box<dyn Fn(Ty) -> Ty>)> = vec![
            ("Cell", Box::new(|t| Ty::Cell(Box::new(t)))),
            ("Channel", Box::new(|t| Ty::Channel(Box::new(t)))),
            ("Sender", Box::new(|t| Ty::Sender(Box::new(t)))),
            ("Receiver", Box::new(|t| Ty::Unique(Box::new(Ty::Receiver(Box::new(t)))))),
            ("Handle", Box::new(|t| Ty::Handle(Box::new(t)))),
            ("Result", Box::new(move |t| Ty::Result(Box::new(io()), Box::new(t)))),
            ("Option", Box::new(|t| Ty::Named("Option".to_string(), vec![t]))),
            ("unique", Box::new(|t| match t {
                u @ Ty::Unique(_) => u,
                t => Ty::Unique(Box::new(t)),
            })),
        ];
        let mut forms = leaves.clone();
        for l in &leaves {
            for (_, w1) in &wraps {
                forms.push(w1(l.clone()));
                for (_, w2) in &wraps {
                    forms.push(w2(w1(l.clone())));
                }
            }
        }
        let borrowed: Vec<Ty> = forms.iter().map(|t| Ty::Borrow(Box::new(t.clone()))).collect();
        forms.extend(borrowed);
        for t in &forms {
            if holds_arena_memory(&ck, t, &mut HashSet::new()) && !unique_kind(&ck, t) {
                bad.push(format!("type form `{}`", ck.show(t)));
            }
        }
        assert!(forms.len() > 1000, "{} forms", forms.len());
        assert!(bad.is_empty(), "can hold arena memory but counted: {:#?}", bad);
    }

    #[test]
    fn basic_types_infer_lets_calls_and_if_branches() {
        assert_ok(
            r#"fn double(x: Int): Int { x * 2 }
pub fn main(): Int {
    let y = double(3) + 1;
    let s = "hi";
    if y > 2 { y } else { double(y) }
}"#,
        );
    }

    #[test]
    fn r14_1401_return_type_mismatch() {
        let e = errs("fn f(): Int { \"no\" }");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E1401]: type mismatch"), "{}", e[0]);
        assert!(e[0].lines().next().unwrap().ends_with("at line 1"), "{}", e[0]);
    }

    #[test]
    fn r14_1401_let_annotation_mismatch() {
        assert_one("fn f() {\n    let n: Int = true;\n    print(n)\n}", "E1401", 2);
    }

    #[test]
    fn r14_1401_mixed_widths_do_not_unify() {
        assert_one(
            "fn f(a: UInt8, b: Int): UInt8 {\n    a + b\n}",
            "E1401",
            2,
        );
    }

    #[test]
    fn r14_1403_wrong_argument_count_to_user_function() {
        assert_one("fn add(a: Int, b: Int): Int { a + b }\npub fn main(): Int { add(1) }", "E1403", 2);
    }

    #[test]
    fn r14_1403_wrong_argument_count_to_builtin() {
        assert_one("pub fn main() {\n    let c = channel(1, Block, 2);\n    print(c)\n}", "E1403", 2);
    }

    #[test]
    fn own_2_unique_moved_then_used_in_let_is_accepted_when_not_reused() {
        assert_ok(
            r#"fn consume(b: unique String) { print(b) }
pub fn run(b: unique String) {
    let c = b;
    consume(c)
}"#,
        );
    }

    #[test]
    fn own_2_use_after_move_is_rejected() {
        assert_one(
            r#"pub fn run(b: unique String) {
    let c = b;
    print(b)
}"#,
            "E0102",
            3,
        );
    }

    #[test]
    fn own_2_use_after_move_by_call_argument_is_rejected() {
        assert_one(
            r#"fn consume(b: unique String) { print(b) }
pub fn run(b: unique String) {
    consume(b);
    print(b)
}"#,
            "E0102",
            4,
        );
    }

    #[test]
    fn own_3_borrow_read_and_passed_to_borrow_parameter_is_accepted() {
        assert_ok(
            r#"fn show(b: borrow String) { print(b) }
pub fn run(s: String) { show(s) }"#,
        );
    }

    #[test]
    fn own_3_borrow_sent_on_channel_is_rejected() {
        assert_one(
            r#"fn keep(ch: Channel[String], b: borrow String) with Suspend {
    discard send(ch, b);
}"#,
            "E0103",
            2,
        );
    }

    #[test]
    fn own_3_borrow_returned_is_rejected() {
        assert_one(
            r#"fn keep(b: borrow String): String {
    b
}"#,
            "E0103",
            2,
        );
    }

    #[test]
    fn own_3_borrow_captured_by_spawn_is_rejected() {
        // The calculus fail example. E0103 is reported at the escaping argument, on line 2.
        assert_one(
            r#"fn keep(b: borrow String) with Spawn {
    spawn use(b)
}
fn use(s: String) { print(s) }"#,
            "E0103",
            2,
        );
    }

    #[test]
    fn own_3_spawning_a_borrow_parameter_is_rejected_even_for_a_counted_argument() {
        assert_one(
            r#"fn show(b: borrow String) { print(b) }
pub fn go(s: String) with Spawn {
    spawn show(s)
}"#,
            "E0103",
            3,
        );
    }

    #[test]
    fn own_6_unmarked_parameter_is_owned_and_takes_counted_values() {
        assert_ok(
            r#"fn take(s: String) { print(s) }
pub fn run(t: String) { take(t) }"#,
        );
    }

    #[test]
    fn own_6_unique_value_to_unmarked_parameter_is_rejected_as_mode_conversion() {
        assert_one(
            r#"fn take(s: String) { print(s) }
pub fn run(b: unique String) { take(b) }"#,
            "E0106",
            2,
        );
    }

    #[test]
    fn own_4_return_naming_its_source_is_accepted() {
        assert_ok(
            r#"fn head(b: borrow Bytes): borrow[b] Bytes {
    b
}"#,
        );
    }

    #[test]
    fn own_4_return_without_named_source_is_rejected() {
        // The calculus example, with a body. The body adds no second error because the
        // signature names no source.
        assert_one(
            r#"fn pick(a: borrow Bytes, b: borrow Bytes): borrow Bytes {
    a
}"#,
            "E0104",
            1,
        );
    }

    #[test]
    fn own_5_borrow_as_argument_of_owned_type_is_accepted() {
        assert_ok(
            r#"fn total(xs: borrow List): Int {
    1
}
struct List { head: Int }"#,
        );
    }

    #[test]
    fn own_5_borrow_as_type_argument_is_rejected() {
        assert_one("fn bad(xs: Channel[borrow Int]) {\n}", "E0105", 1);
    }

    #[test]
    fn own_6_explicit_own_converts_borrow_to_owned() {
        assert_ok(
            r#"struct S { x: Int }
fn take(b: borrow S): S {
    let v: S = own(b);
    v
}"#,
        );
    }

    #[test]
    fn own_6_implicit_borrow_to_owned_is_rejected() {
        assert_one(
            r#"fn take(b: borrow Bytes) {
    let v: Bytes = b;
    print(v)
}"#,
            "E0106",
            2,
        );
    }

    #[test]
    fn res_1_error_type_that_is_an_error_is_accepted() {
        assert_ok(&with_impls(
            r#"fn parse(b: borrow Bytes): Result[ParseError, Int] {
    Ok(1)
}"#,
        ));
    }

    #[test]
    fn res_1_error_type_without_an_impl_is_rejected() {
        // Named types are not Error by shape; the impl must be written (R-RES-1).
        assert_one(
            "fn parse(b: borrow Bytes): Result[ParseError, Int] {\n    Ok(1)\n}\nstruct ParseError { n: Int }",
            "E0501",
            1,
        );
    }

    #[test]
    fn res_1_impl_missing_a_required_field_is_rejected() {
        assert_one(
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false }\nfn parse(b: borrow Bytes): Result[ParseError, Int] {\n    Ok(1)\n}",
            "E0501",
            1,
        );
    }

    #[test]
    fn res_1_int_error_type_is_rejected() {
        assert_one(
            r#"fn bad(r: Result[Int, Record]) {
    print(r)
}
struct Record { n: Int }"#,
            "E0501",
            1,
        );
    }

    const PARSE_PORT: &str = "fn parse_port(s: String): Result[String, Int] {\n    Ok(1)\n}\n";

    #[test]
    fn res_2_question_mark_in_result_function_is_accepted() {
        let src = format!(
            "{}fn next(): Result[String, Int] {{\n    let p = parse_port(\"1\")?;\n    Ok(p)\n}}",
            PARSE_PORT
        );
        assert_ok(&with_impls(&src));
    }

    #[test]
    fn res_2_question_mark_in_int_function_is_rejected() {
        let src = format!("{}fn n(): Int {{\n    parse_port(\"1\")?\n}}", PARSE_PORT);
        assert_one(&with_impls(&src), "E0502", 5);
    }

    #[test]
    fn res_3_same_error_type_is_accepted() {
        let src = format!(
            "{}fn next(): Result[String, Int] {{\n    let p = parse_port(\"1\")?;\n    Ok(p)\n}}",
            PARSE_PORT
        );
        assert_ok(&with_impls(&src));
    }

    #[test]
    fn res_3_different_error_type_without_convert_is_rejected() {
        let src = format!(
            "{}fn load(): Result[Record, Int] {{\n    let r = parse_port(\"1\")?;\n    Ok(r)\n}}",
            PARSE_PORT
        );
        assert_one(&with_impls(&src), "E0503", 5);
    }

    #[test]
    fn res_4_discard_is_accepted() {
        assert_ok(&with_impls(
            r#"fn flush(): Result[String, Int] {
    Ok(1)
}
pub fn main() {
    discard flush();
    let r = flush();
    print(r)
}"#,
        ));
    }

    #[test]
    fn res_4_unused_result_statement_is_rejected() {
        assert_one(
            &with_impls(
                r#"fn flush(): Result[String, Int] {
    Ok(1)
}
pub fn main() {
    flush();
    print("done")
}"#,
            ),
            "E0504",
            5,
        );
    }

    #[test]
    fn res_4_let_underscore_gets_no_exemption() {
        // R-RES-4 (round 14): `let _ = f()` is a discard without the `discard` keyword, so it is E0504.
        assert_one(
            &with_impls(
                r#"fn flush(): Result[String, Int] {
    Ok(1)
}
pub fn main() {
    let _ = flush();
    print("done")
}"#,
            ),
            "E0504",
            5,
        );
    }

    #[test]
    fn res_4_unused_result_let_is_rejected() {
        assert_one(
            &with_impls(
                r#"fn flush(): Result[String, Int] {
    Ok(1)
}
pub fn main() {
    let r = flush();
    print("done")
}"#,
            ),
            "E0504",
            5,
        );
    }

    #[test]
    fn res_5_in_range_constant_arithmetic_is_accepted() {
        assert_ok("fn sum(): Int {\n    1 + 2 * 3\n}");
    }

    #[test]
    fn res_5_constant_overflow_is_rejected() {
        assert_one(
            "fn over(): Int {\n    let x = 9223372036854775807 + 1;\n    x\n}",
            "E0505",
            2,
        );
    }

    #[test]
    fn rvr_1_spawning_itself_is_accepted() {
        // The calculus ok example: spawn is an indirection, so the riverflow state does not nest.
        assert_ok("fn count(n: Int) with Suspend, Spawn { spawn count(n - 1) }");
    }

    #[test]
    fn rvr_1_direct_recursion_while_suspending_is_rejected() {
        // The calculus fail example: a direct call keeps the state nested.
        assert_one("fn count(n: Int) with Suspend { count(n - 1) }", "E1101", 1);
    }

    #[test]
    fn rvr_1_spawn_is_not_a_call_edge_for_mutual_recursion() {
        // ping spawns pong and pong calls ping: the cycle goes through spawn, so it is accepted.
        assert_ok(
            r#"pub fn ping(n: Int) with Suspend, Spawn {
    spawn pong(n)
}
pub fn pong(n: Int) with Suspend, Spawn {
    ping(n)
}"#,
        );
    }

    #[test]
    fn rvr_1_mutual_recursion_while_suspending_is_rejected() {
        let e = errs(
            r#"pub fn ping(n: Int) with Suspend {
    pong(n)
}
pub fn pong(n: Int) with Suspend {
    ping(n)
}"#,
        );
        assert_eq!(e.len(), 2, "{:?}", e);
        assert!(e[0].starts_with("error[E1101]:") && e[0].ends_with("at line 2"), "{}", e[0]);
        assert!(e[1].starts_with("error[E1101]:") && e[1].ends_with("at line 5"), "{}", e[1]);
    }

    #[test]
    fn snd_1_sending_an_owned_value_is_accepted() {
        assert_ok(
            r#"pub fn send_order(ch: Channel[Order], o: Order) with Suspend {
    discard send(ch, o);
}
struct Order { n: Int }"#,
        );
    }

    #[test]
    fn snd_1_sending_a_cell_on_a_channel_is_rejected() {
        assert_one(
            r#"pub fn send_cell(ch: Channel[Cell[Int]], c: Cell[Int]) with Suspend {
    discard send(ch, c);
}"#,
            "E0401",
            2,
        );
    }

    #[test]
    fn snd_1_capturing_a_cell_in_spawn_is_rejected() {
        assert_one(
            r#"pub fn go(c: Cell[Int]) with Spawn {
    spawn child(c);
}
fn child(c: Cell[Int]) { print(c) }"#,
            "E0401",
            2,
        );
    }

    #[test]
    fn snd_2_counted_value_into_counted_channel_is_accepted() {
        assert_ok(
            r#"pub fn send_table(ch: Channel[Table], table: Table) with Suspend {
    discard send(ch, table);
}
struct Table { n: Int }"#,
        );
    }

    #[test]
    fn snd_2_unique_value_into_unique_channel_is_accepted() {
        assert_ok(
            r#"pub fn send_buf(ch: Channel[unique Buf], b: unique Buf) with Suspend {
    discard send(ch, b);
}
unique type Buf { b: Bytes }"#,
        );
    }

    #[test]
    fn snd_2_counted_value_sent_as_unique_is_rejected() {
        // The calculus fail example: ch: Channel[unique Table].
        assert_one(
            r#"pub fn send_table(ch: Channel[unique Table], table: Table) with Suspend {
    discard send(ch, table);
}
struct Table { n: Int }"#,
            "E0402",
            2,
        );
    }

    #[test]
    fn snd_2_unique_value_sent_into_counted_channel_is_mode_conversion() {
        assert_one(
            r#"pub fn send_buf(ch: Channel[Buf], b: unique Buf) with Suspend {
    discard send(ch, b);
}
struct Buf { n: Int }"#,
            "E0106",
            2,
        );
    }

    #[test]
    fn r5_overflow_through_an_immutable_let_is_a_run_time_stop() {
        // DECISIONS 103.61: no constant propagation through a `let`; only an expression of literals is folded.
        assert_ok("fn f() {\n    let k = 255;\n    let x: UInt8 = k + 1;\n    print(x)\n}");
        assert_one("fn f() {\n    let x: UInt8 = 255 + 1;\n    print(x)\n}", "E0505", 2);
    }

    #[test]
    fn r5_in_range_constant_through_let_is_accepted() {
        assert_ok("fn f() {\n    let k = 254;\n    let x: UInt8 = k + 1;\n    print(x)\n}");
    }

    #[test]
    fn r5_literal_out_of_range_for_its_width_is_rejected() {
        assert_one("fn f() {\n    let x: UInt8 = 256;\n    print(x)\n}", "E0505", 2);
    }

    #[test]
    fn r5_negative_limits_of_signed_widths_are_checked() {
        assert_ok("fn f() {\n    let x: Int8 = -128;\n    print(x)\n}");
        assert_one("fn f() {\n    let x: Int8 = -129;\n    print(x)\n}", "E0505", 2);
    }

    #[test]
    fn r5_unsigned_negative_constant_is_rejected() {
        assert_one("fn f() {\n    let x: UInt8 = 0 - 1;\n    print(x)\n}", "E0505", 2);
    }

    #[test]
    fn r5_int64_and_int_are_distinct_types_with_the_same_range() {
        assert_one("fn f() {\n    let x: Int64 = 9223372036854775807 + 1;\n    print(x)\n}", "E0505", 2);
        assert_ok("fn f(): Int64 {\n    let k: Int64 = 1;\n    k + 1\n}");
        assert_one("fn f(k: Int64): Int {\n    k\n}", "E1401", 2);
    }

    #[test]
    fn r5_parameters_are_not_constants() {
        assert_ok("fn f(k: UInt8): UInt8 {\n    k + 1\n}");
    }

    #[test]
    fn r5_unconstrained_literal_defaults_to_int() {
        assert_ok("fn f() {\n    let k = 5000000000;\n    print(k * 2)\n}");
    }
}

/// Tests for the declarations, resources, cycle, Send-through-field, Convert and try rules
/// (R-OWN-1, R-OWN-7, R-OWN-8, R-OWN-9 note, R-SND-3, R-RES-2 and R-RES-3 additions).
#[cfg(test)]
mod decl_tests {
    use super::*;
    use crate::checker;
    use crate::interp;
    use crate::parser::parse;

    const IO_ERROR: &str = "impl Error for AppError { code: \"E_IO\", retryable: false, personal: false }\n";
    const PARSE_ERROR: &str = "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\n";
    const BROKER_ERROR: &str = "impl Error for BrokerError { code: \"E_BROKER\", retryable: false, personal: false }\n";
    const STR_ERROR: &str = "impl Error for String { code: \"E_STR\", retryable: false, personal: false }\n";

    fn errs(src: &str) -> Vec<String> {
        let prog = parse(src).expect("parses");
        let report = checker::check(&prog);
        assert!(report.errors.is_empty(), "effect errors: {:?}", report.errors);
        check(&prog, &report.inferred)
    }

    fn assert_ok(src: &str) {
        let e = errs(src);
        assert!(e.is_empty(), "expected no errors, got {:?}", e);
    }

    fn assert_one(src: &str, code: &str, line: usize) {
        let e = errs(src);
        assert_eq!(e.len(), 1, "expected one error, got {:?}", e);
        assert!(e[0].starts_with(&format!("error[{}]:", code)), "{}", e[0]);
        assert!(e[0].lines().next().unwrap_or("").ends_with(&format!("at line {}", line)), "{}", e[0]);
    }

    fn run(src: &str) -> interp::RunOutput {
        crate::run_source(src).expect("front end accepts the program")
    }

    // ----- R-OWN-1: assignment through an immutable value -----

    #[test]
    fn own_1_assignment_through_unique_value_is_accepted() {
        assert_ok(
            "struct Point { x: Int }\nfn set_x(p: unique Point) {\n    p.x = 2;\n    print(p.x)\n}\n\
             pub fn main() {\n    let p: unique Point = Point{x: 1};\n    set_x(p)\n}",
        );
    }

    #[test]
    fn own_1_assignment_through_counted_value_is_rejected() {
        assert_one(
            "struct Point { x: Int }\npub fn main() {\n    let p = Point{x: 1};\n    p.x = 2;\n    print(p.x)\n}",
            "E0101",
            4,
        );
    }

    #[test]
    fn own_1_assignment_through_borrow_is_rejected() {
        assert_one(
            "struct Point { x: Int }\nfn set_x(p: borrow Point) {\n    p.x = 2;\n}",
            "E0101",
            3,
        );
    }

    // ----- R-OWN-7: linear resources -----

    const FILE_HEAD: &str = "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\n";

    #[test]
    fn own_7_resource_closed_once_and_returned_is_accepted() {
        let src = format!(
            "{}{}fn done(f: unique Doc): Result[AppError, Unit] {{\n    f.close()\n}}\n\
             pub fn main() {{\n    let r = done(Doc{{fd: 3}});\n    print(r)\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_ok(&src);
    }

    #[test]
    fn own_7_unclosed_resource_parameter_is_rejected() {
        let src = format!("{}fn leak(f: unique Doc) {{\n}}\n{}", FILE_HEAD, IO_ERROR);
        assert_one(&src, "E0107", 2);
    }

    #[test]
    fn own_7_unclosed_resource_local_is_rejected_at_scope_end() {
        let src = format!(
            "resource type Doc closes AppError {{ fd: Int, on_unwind(self) {{ discard self.close(); }} }}\npub fn main() {{\n    let f = Doc{{fd: 3}};\n    print(f.fd)\n}}\n{}",
            IO_ERROR
        );
        assert_one(&src, "E0107", 3);
    }

    #[test]
    fn own_7_use_after_close_is_rejected() {
        let src = format!(
            "{}{}fn twice(f: unique Doc): Result[AppError, Unit] {{\n    discard f.close();\n    f.close()\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_one(&src, "E0107", 5);
    }

    #[test]
    fn own_7_resource_closed_on_one_branch_only_is_rejected() {
        let src = format!(
            "{}{}fn maybe(f: unique Doc, c: Bool): Int {{\n    if c {{ discard f.close(); 1 }} else {{ 2 }}\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_one(&src, "E0107", 4);
    }

    #[test]
    fn own_7_resource_cannot_become_counted_by_own() {
        let src = format!(
            "{}{}fn take(f: borrow Doc): Int {{\n    let g: Doc = own(f);\n    1\n}}",
            FILE_HEAD, IO_ERROR
        );
        let e = errs(&src);
        assert!(e.iter().any(|m| m.starts_with("error[E0107]:")), "{:?}", e);
    }

    #[test]
    fn own_7_resource_closed_by_method_runs_and_returns_ok() {
        let src = format!(
            "{}{}fn done(f: unique Doc): Result[AppError, Unit] {{\n    f.close()\n}}\n\
             pub fn main() {{\n    let r = done(Doc{{fd: 3}});\n    print(r)\n}}",
            FILE_HEAD, IO_ERROR
        );
        let out = run(&src);
        assert_eq!(out.error, None);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Ok(())")), "{:?}", out.trace);
    }

    // ----- R-OWN-8: reference cycles through a Cell -----

    #[test]
    fn own_8_cycle_through_a_cell_is_rejected() {
        assert_one("struct Node { next: Cell[Node] }", "E0108", 1);
    }

    #[test]
    fn own_8_cycle_through_counted_fields_is_accepted() {
        assert_ok("enum List { Nil, Cons(Int, List) }\npub fn main() {\n    let l = List::Cons(1, List::Nil);\n    print(l)\n}");
    }

    // ----- R-SND-3: Send derived from fields -----

    #[test]
    fn snd_3_struct_with_a_plain_field_is_sent() {
        assert_ok("struct Job { id: Int, body: String }\nfn go(ch: Channel[Job]) with Suspend {\n    discard send(ch, Job{id: 1, body: \"x\"});\n}");
    }

    #[test]
    fn snd_3_struct_with_a_cell_field_is_not_sent() {
        let src = "struct Holder { c: Cell[Int] }\nfn go(c: Cell[Int], ch: Channel[Holder]) with Suspend {\n    discard send(ch, Holder{c: c});\n}";
        assert_one(src, "E0403", 3);
    }

    #[test]
    fn snd_3_struct_with_a_cell_field_is_not_captured_by_spawn() {
        let src = "struct Holder { c: Cell[Int] }\nfn child(h: Holder) {\n    print(1)\n}\nfn go(c: Cell[Int]) with Spawn {\n    spawn child(Holder{c: c})\n}";
        assert_one(src, "E0403", 6);
    }

    // ----- R-RES-3: Convert impls -----

    fn convert_src(with_convert: bool) -> String {
        let convert = if with_convert {
            "impl Convert[ParseError, BrokerError] for ParseError {\n    fn convert(self): BrokerError {\n        BrokerError::Parse(self)\n    }\n}\n"
        } else {
            ""
        };
        format!(
            "{}{}{}{}enum BrokerError {{ Parse(ParseError) }}\nfn read(): Result[ParseError, Int] {{\n    Ok(1)\n}}\n\
             fn load(): Result[BrokerError, Int] {{\n    let r = read()?;\n    Ok(r)\n}}",
            convert, PARSE_ERROR, BROKER_ERROR, STR_ERROR
        )
    }

    #[test]
    fn res_3_convert_impl_makes_question_mark_accepted() {
        assert_ok(&convert_src(true));
    }

    #[test]
    fn res_3_without_convert_impl_question_mark_is_rejected() {
        let src = convert_src(false);
        let line = src.lines().position(|l| l.contains("read()?")).unwrap() + 1;
        assert_one(&src, "E0503", line);
    }

    // ----- R-RES-2: try blocks -----

    #[test]
    fn res_2_try_block_with_question_mark_is_accepted() {
        let src = format!(
            "{}fn parse(s: String): Result[String, Int] {{\n    Ok(1)\n}}\n\
             fn next(): Result[String, Int] {{\n    try {{\n        let p = parse(\"1\")?;\n        Ok(p + 1)\n    }}\n}}",
            STR_ERROR
        );
        assert_ok(&src);
    }

    #[test]
    fn res_2_try_block_that_is_not_a_result_is_rejected() {
        let e = errs("fn n(): Int {\n    let x: Int = try { 1 };\n    x\n}");
        assert!(!e.is_empty() && e.iter().all(|m| m.starts_with("error[E1401]:")), "{:?}", e);
    }

    #[test]
    fn res_2_try_block_exits_only_the_block_at_run_time() {
        let src = format!(
            "{}fn bad(): Result[String, Int] {{\n    Err(\"bad port\")\n}}\n\
             pub fn main() {{\n    let r = try {{\n        let v = bad()?;\n        print(\"unreachable\");\n        Ok(v + 1)\n    }};\n    print(r);\n    print(\"after the block\")\n}}",
            STR_ERROR
        );
        let out = run(&src);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Err(bad port)")), "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: after the block")), "{:?}", out.trace);
        assert!(!out.trace.iter().any(|l| l.contains("unreachable")), "{:?}", out.trace);
    }

    // ----- declarations at run time -----

    #[test]
    fn struct_field_assignment_and_read_at_run_time() {
        let src = "struct Point { x: Int, y: Int }\npub fn main() {\n    let p: unique Point = Point{y: 2, x: 1};\n    p.x = 5;\n    print(p.x, p.y)\n}";
        let out = run(src);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 5 2")), "{:?}", out.trace);
    }

    #[test]
    fn enum_variant_with_payload_at_run_time() {
        let src = "enum Shape { Dot, Circle(Int) }\npub fn main() {\n    print(Shape::Circle(3), Shape::Dot)\n}";
        let out = run(src);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: Shape::Circle(3) Shape::Dot")), "{:?}", out.trace);
    }

    #[test]
    fn struct_literal_with_a_missing_field_is_rejected() {
        assert_one("struct Point { x: Int, y: Int }\npub fn main() {\n    let p = Point{x: 1};\n    print(p.x)\n}", "E1403", 3);
    }

    #[test]
    fn field_read_of_an_unknown_field_is_rejected() {
        assert_one("struct Point { x: Int }\npub fn main() {\n    let p = Point{x: 1};\n    print(p.z)\n}", "E1402", 4);
    }

    #[test]
    fn borrow_as_field_type_is_rejected_with_e0105() {
        assert_one("struct Holder { b: borrow Bytes }", "E0105", 1);
    }

    // ----- round 15: R-OWN-8 cycles, per group, ok and fail pairs of the calculus -----

    #[test]
    fn own_8_list_with_option_tail_is_accepted() {
        assert_ok("struct List { head: Int, tail: Option[List] }\npub fn main() {\n    print(1)\n}");
    }

    #[test]
    fn own_8_unique_recursion_is_accepted() {
        assert_ok("unique type Tree { v: Int, kids: unique Option[Tree] }\npub fn main() {\n    print(1)\n}");
    }

    #[test]
    fn own_8_a_borrow_or_a_channel_of_the_type_is_not_a_recursive_type() {
        assert_ok("struct Peer { n: Int, up: Channel[Peer] }\nfn look(p: borrow Peer): Int { p.n }\npub fn main() {}");
    }

    #[test]
    fn own_8_node_through_cell_of_option_is_rejected() {
        assert_one("struct Node { next: Cell[Option[Node]] }", "E0108", 1);
    }

    #[test]
    fn own_8_mutual_group_through_a_cell_is_reported_once() {
        let e = errs("struct A { b: B }\nstruct B { a: Cell[A] }");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E0108]:") && e[0].ends_with("at line 1"), "{:?}", e);
    }

    // ----- round 15: R-OWN-10 field modes (E0109) -----

    #[test]
    fn own_10_counted_struct_with_a_unique_field_is_rejected() {
        assert_one("struct Box { p: unique Point }\nstruct Point { x: Int }", "E0109", 1);
    }

    #[test]
    fn own_10_unique_type_with_a_unique_field_is_accepted() {
        assert_ok("struct Point { x: Int }\nunique type Box { p: unique Point }\npub fn main() {\n    print(1)\n}");
    }

    #[test]
    fn own_10_unique_type_with_a_resource_field_must_be_a_resource_type() {
        let src = format!("{}{}unique type Link {{ file: unique Doc, n: Int }}", FILE_HEAD, IO_ERROR);
        assert_one(&src, "E0109", 3);
    }

    // Round 17 (R-OWN-7, 17.3): a resource with resource fields closes them in its own `on_unwind`,
    // in declared order. The outer `close()` is then allowed. (Replaces the round 15 test, which
    // rejected every such close.)
    #[test]
    fn own_10_closing_a_resource_that_holds_a_resource_is_accepted_when_unwind_closes_it() {
        let src = format!(
            "resource type Link closes AppError {{ file: unique Doc, on_unwind(self) {{ let Link{{file, ..}} = self; discard file.close(); }} }}\n{}{}fn shut(c: unique Link): Result[AppError, Unit] {{\n    c.close()\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_ok(&src);
    }

    #[test]
    fn own_10_closing_a_resource_whose_unwind_leaves_the_field_open_is_rejected() {
        let src = format!(
            "resource type Link closes AppError {{ file: unique Doc, on_unwind(self) {{ yield(); }} }}\n{}{}fn shut(c: unique Link): Result[AppError, Unit] {{\n    c.close()\n}}",
            FILE_HEAD, IO_ERROR
        );
        let e = errs(&src);
        assert!(e.iter().any(|m| m.contains("error[E0107]")), "{:?}", e);
    }

    // ----- round 15: R-OWN-1 nested field assignment -----

    #[test]
    fn own_1_nested_assignment_through_unique_path_is_accepted() {
        assert_ok(
            "struct Inner { v: Int }\nunique type Outer { inner: unique Inner }\nfn set(o: unique Outer) {\n    o.inner.v = 2;\n    print(o.inner.v)\n}\n\
             pub fn main() {\n    let o: unique Outer = Outer{inner: Inner{v: 1}};\n    set(o)\n}",
        );
    }

    #[test]
    fn own_1_nested_assignment_through_a_counted_field_is_rejected() {
        assert_one(
            "struct Inner { v: Int }\nstruct Outer { inner: Inner }\nfn set(o: unique Outer) {\n    o.inner.v = 2;\n}",
            "E0101",
            4,
        );
    }

    #[test]
    fn own_1_nested_assignment_through_a_counted_root_is_rejected() {
        assert_one(
            "struct Inner { v: Int }\nstruct Outer { inner: Inner }\npub fn main() {\n    let o = Outer{inner: Inner{v: 1}};\n    o.inner.v = 2;\n    print(o.inner.v)\n}",
            "E0101",
            5,
        );
    }

    // ----- round 15: R-OWN-6 a struct literal takes the mode of its binding -----

    #[test]
    fn own_6_literal_bound_unique_is_moved_into_a_unique_parameter() {
        assert_ok(
            "struct Point { x: Int }\nfn set_x(p: unique Point): Int {\n    p.x\n}\n\
             pub fn main() {\n    let p: unique Point = Point{x: 1};\n    print(set_x(p))\n}",
        );
    }

    #[test]
    fn own_6_literal_bound_counted_is_a_mode_conversion_when_moved() {
        assert_one(
            "struct Point { x: Int }\nfn set_x(p: unique Point): Int {\n    p.x\n}\n\
             pub fn main() {\n    let q = Point{x: 1};\n    print(set_x(q))\n}",
            "E0106",
            7,
        );
    }

    // ----- round 15: R-OWN-7 close error type and E0107 at every exit -----

    #[test]
    fn own_7_close_error_type_without_an_error_impl_is_e0501() {
        assert_one(
            "resource type Doc closes AppError { fd: Int, on_unwind(self) { discard self.close(); } }\nfn done(f: unique Doc) {\n    discard f.close();\n}\nstruct AppError { n: Int }",
            "E0501",
            1,
        );
    }

    #[test]
    fn own_7_return_with_an_open_resource_is_rejected() {
        let src = format!(
            "{}{}fn early(f: unique Doc, c: Bool): Int {{\n    if c {{\n        return 1;\n    }}\n    discard f.close();\n    2\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_one(&src, "E0107", 5);
    }

    #[test]
    fn own_7_question_mark_with_an_open_resource_is_rejected() {
        let src = format!(
            "{}{}fn parse(): Result[AppError, Int] {{\n    Ok(1)\n}}\nfn early(f: unique Doc): Result[AppError, Int] {{\n    let x = parse()?;\n    discard f.close();\n    Ok(x)\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_one(&src, "E0107", 7);
    }

    #[test]
    fn own_7_question_mark_inside_try_with_a_block_resource_is_rejected() {
        let src = format!(
            "{}{}fn parse(): Result[AppError, Int] {{\n    Ok(1)\n}}\nfn run(): Result[AppError, Int] {{\n    try {{\n        let f = Doc{{fd: 3}};\n        let x = parse()?;\n        discard f.close();\n        Ok(x)\n    }}\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_one(&src, "E0107", 9);
    }

    #[test]
    fn own_7_try_block_end_with_an_open_block_resource_is_rejected() {
        let src = format!(
            "{}{}fn run(): Result[AppError, Int] {{\n    try {{\n        let f = Doc{{fd: 3}};\n        Ok(1)\n    }}\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_one(&src, "E0107", 5);
    }

    #[test]
    fn own_7_question_mark_in_try_leaves_an_outer_resource_open() {
        let src = format!(
            "{}{}fn parse(): Result[AppError, Int] {{\n    Ok(1)\n}}\n\
             fn run(f: unique Doc): Result[AppError, Int] {{\n    let r = try {{\n        let x = parse()?;\n        Ok(x)\n    }};\n    discard f.close();\n    r\n}}",
            FILE_HEAD, IO_ERROR
        );
        assert_ok(&src);
    }

    // ----- round 15: R-OWN-9 on_unwind (E0805) -----

    #[test]
    fn own_9_resource_type_without_on_unwind_is_rejected() {
        let src = format!("resource type Doc closes AppError {{ fd: Int }}\n{}", IO_ERROR);
        assert_one(&src, "E0805", 1);
    }

    #[test]
    fn own_9_suspending_on_unwind_without_deadline_is_rejected() {
        let src = format!(
            "resource type Doc closes AppError {{ fd: Int, on_unwind(self) {{ yield(); discard self.close(); }} }}\n{}",
            IO_ERROR
        );
        assert_one(&src, "E0805", 1);
    }

    #[test]
    fn own_9_suspending_on_unwind_with_a_deadline_is_accepted() {
        let src = format!(
            "resource type Doc closes AppError {{ fd: Int, on_unwind(self) deadline 10 {{ yield(); discard self.close(); }} }}\n{}",
            IO_ERROR
        );
        assert_ok(&src);
    }

    #[test]
    fn own_9_on_unwind_on_a_counted_struct_is_a_parse_error() {
        let err = parse("struct S { x: Int, on_unwind(self) { } }").unwrap_err();
        assert!(err.contains("only written on a resource type"), "{}", err);
    }

    // ----- round 15: R-RES-3 Convert with a convert method -----

    #[test]
    fn res_3_convert_method_runs_at_question_mark() {
        let src = format!(
            "struct ParseError {{ line: Int }}\n{}enum BrokerError {{ Parse(ParseError) }}\n{}\
             impl Convert[ParseError, BrokerError] for ParseError {{\n    fn convert(self): BrokerError {{\n        BrokerError::Parse(self)\n    }}\n}}\n\
             fn read(): Result[ParseError, Int] {{\n    Err(ParseError{{line: 7}})\n}}\n\
             fn load(): Result[BrokerError, Int] {{\n    let r = read()?;\n    Ok(r)\n}}\n\
             pub fn main() {{\n    print(load())\n}}",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\n",
            BROKER_ERROR
        );
        let out = run(&src);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(
            out.trace.iter().any(|l| l.ends_with("prints: Err(BrokerError::Parse(ParseError { line: 7 }))")),
            "{:?}",
            out.trace
        );
    }

    #[test]
    fn res_3_convert_method_body_is_checked_against_the_target_type() {
        let src = format!(
            "struct ParseError {{ line: Int }}\n{}enum BrokerError {{ Parse(ParseError) }}\n{}\
             impl Convert[ParseError, BrokerError] for ParseError {{\n    fn convert(self): BrokerError {{ 1 }}\n}}",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\n",
            BROKER_ERROR
        );
        assert_one(&src, "E1401", 6);
    }

    #[test]
    fn res_3_convert_impl_without_a_convert_method_is_e0503() {
        let src = format!(
            "struct ParseError {{ line: Int }}\n{}enum BrokerError {{ Parse(ParseError) }}\n{}\
             impl Convert[ParseError, BrokerError] for ParseError {{ }}",
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\n",
            BROKER_ERROR
        );
        assert_one(&src, "E0503", 5);
    }

    // ----- round 15: R-RES-2 return inside try exits the function -----

    #[test]
    fn res_2_return_inside_try_is_checked_against_the_function_type() {
        assert_one("fn f(): Int {\n    discard try {\n        return \"x\";\n    };\n    4\n}", "E1401", 3);
    }

    #[test]
    fn res_2_return_inside_try_exits_the_function_at_run_time() {
        let src = "pub fn f(): Int {\n    discard try {\n        return 3;\n    };\n    4\n}\npub fn main() {\n    print(f())\n}";
        let out = run(src);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 3")), "{:?}", out.trace);
        assert!(!out.trace.iter().any(|l| l.ends_with("prints: 4")), "{:?}", out.trace);
    }

    #[test]
    fn nested_field_assignment_through_unique_path_at_run_time() {
        let src = "struct Inner { v: Int }\nunique type Outer { inner: unique Inner }\nfn set(o: unique Outer): Int {\n    o.inner.v = 2;\n    o.inner.v\n}\n\
                   pub fn main() {\n    let o: unique Outer = Outer{inner: Inner{v: 1}};\n    print(set(o))\n}";
        let out = run(src);
        assert_eq!(out.error, None, "{:?}", out.trace);
        assert!(out.trace.iter().any(|l| l.ends_with("prints: 2")), "{:?}", out.trace);
    }

    #[test]
    fn b1042_synthetic_method_nodes_preserve_e1101_impl_names() {
        let src = "\
            sealed trait Step { fn go(self, d: dyn Step): Int with Suspend; }\n\
            struct Calm { v: Int }\n\
            struct Rec { v: Int }\n\
            impl Step for Calm { fn go(self, d: dyn Step): Int with Suspend { self.v } }\n\
            impl Step for Rec { fn go(self, d: dyn Step): Int with Suspend { yield(); d.go(d) } }\n\
            pub fn main() {}\n";
        let e = errs(src);
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E1101]:") && e[0].contains("Step::go[Rec]") && !e[0].contains("$method"), "{:?}", e);
    }

    #[test]
    fn b2392_wrapping_and_hash_builtin_compile_fail_codes() {
        assert_one("pub fn main() { print(wrapping_add(1, true)) }", "E1401", 1);
        assert_one("pub fn main() { print(wrapping_sub(\"x\", 1)) }", "E1401", 1);
        assert_one("pub fn main() { print(wrapping_mul(1.0, 2)) }", "E1401", 1);
        assert_one("pub fn main() { print(wrapping_add(1)) }", "E1403", 1);
        assert_one("pub fn main() { print(wrapping_mul(1, 2, 3)) }", "E1403", 1);
        assert_one("pub fn main() { print(bytes_hash64(1, 0, 1)) }", "E1401", 1);
        assert_one("pub fn main() { print(str_hash64(1)) }", "E1401", 1);
        assert_one("pub fn main() { print(str_hash64(\"a\", 0)) }", "E1403", 1);
    }

    #[test]
    fn capture_report_formats_copy_borrow_var_and_send() {
        let src = "\
            // modes: new\n\
            fn apply(x: Int, f: fn(Int): Int): Int { f(x) }\n\
            fn run_unit(f: fn(): Unit): Unit { f(); }\n\
            pub fn main() {\n\
                let k = 10;\n\
                let buf = bytes_new(4);\n\
                var acc = 0;\n\
                let _ = apply(1, x => x + k);\n\
                let _ = apply(1, x => x + bytes_len(buf));\n\
                run_unit(() => { acc = acc + 1; });\n\
                print(acc);\n\
            }\n";
        let mut prog = crate::parser::parse(src).expect("parses");
        normalise_modes(&mut prog).expect("normalises");
        let lines = capture_report(&prog);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].starts_with("capture: <input>:") && lines[0].contains("non-escaping [k:copy] send"), "{}", lines[0]);
        assert!(lines[1].starts_with("capture: <input>:") && lines[1].contains("non-escaping [buf:borrow] send"), "{}", lines[1]);
        assert!(lines[2].starts_with("capture: <input>:") && lines[2].contains("non-escaping [acc:var] send"), "{}", lines[2]);
    }
}

/// Lane 342 (D2): the erased `Classified[Int]` and `Classified[Str]` are owned exactly as their payloads are. The checker's ownership
/// predicates answer the same for the wrapper, an `Option` of it and a `Result` of it as for the payload, so a copy of the wrapper
/// is a copy of a value that no drop frees, and `classify(s)` leaves a `Str` valid.
#[cfg(test)]
mod cls_342_ownership {
    use super::*;

    fn wrap(p: &Ty) -> Ty {
        Ty::Named("Classified".to_string(), vec![p.clone()])
    }

    #[test]
    fn cls_342_ownership_predicates_of_the_wrapper_equal_those_of_the_payload() {
        let ck = Ck::new();
        let err = Ty::Named("Full".to_string(), Vec::new());
        for p in [Ty::Int, Ty::Str] {
            let w = wrap(&p);
            let shapes: Vec<(Ty, Ty)> = vec![
                (w.clone(), p.clone()),
                (Ty::Option(Box::new(w.clone())), Ty::Option(Box::new(p.clone()))),
                (Ty::Result(Box::new(err.clone()), Box::new(w.clone())), Ty::Result(Box::new(err.clone()), Box::new(p.clone()))),
                (Ty::Borrow(Box::new(w.clone())), Ty::Borrow(Box::new(p.clone()))),
            ];
            for (a, b) in &shapes {
                assert_eq!(ck.linear(a), ck.linear(b), "linear {:?}", a);
                assert_eq!(ck.held_owned(a), ck.held_owned(b), "held_owned {:?}", a);
                assert_eq!(ck.owned_record(a), ck.owned_record(b), "owned_record {:?}", a);
                assert_eq!(ck.holds_unique(a), ck.holds_unique(b), "holds_unique {:?}", a);
                assert_eq!(ck.holds_arena_memory(a), ck.holds_arena_memory(b), "holds_arena_memory {:?}", a);
                assert_eq!(ck.owning_result(a), ck.owning_result(b), "owning_result {:?}", a);
                assert_eq!(ck.arena_in(a).is_some(), ck.arena_in(b).is_some(), "arena_in {:?}", a);
                assert_eq!(ck.holds_resource(a), ck.holds_resource(b), "holds_resource {:?}", a);
            }
            assert!(!ck.holds_unique(&w) && !ck.linear(&w) && !ck.held_owned(&w), "a wrapper of {:?} owns nothing", p);
            assert!(ck.holds_wrapper(&w) && !ck.holds_wrapper(&p));
        }
    }
}
