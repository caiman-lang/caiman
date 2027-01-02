//! Effect checker for Net, Clock, Suspend and Spawn.
//!
//! Rule R-EFF-1 (docs/spec/CORE_CALCULUS.md section 3): a body may perform only the effects its
//! function declares; a call performs the callee's effects. Undeclared use is
//! error E0301 ("undeclared effect").
//!
//! Rule R-EFF-2: public functions write their effects (no `with` clause means none).
//! Private functions without a `with` clause get their effects inferred; the inferred
//! set is never exported and is not checked against anything.
//!
//! Scope of this checker: effects only, plus unresolved-name detection (which has no
//! stable code in the core calculus and is reported without one). Types are not checked.

use crate::parser::{fn_type_effects, BinOp, Block, Expr, ExprKind, FnDef, Pat, Program, Stmt, Type};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The error code for "function uses an effect it did not declare" (docs/spec/CORE_CALCULUS.md, R-EFF-1).
pub const E_UNDECLARED_EFFECT: &str = "E0301";
/// The error code for undeclared or invalid effect variables / unknown effect names (R-EFF-3).
pub const E_EFFECT_VAR: &str = "E0303";

const KNOWN_EFFECTS: &[&str] = &["Net", "Disk", "Clock", "Rand", "Suspend", "Spawn"];

pub fn is_known_or_foreign_effect(e: &str) -> bool {
    KNOWN_EFFECTS.contains(&e) || is_foreign_effect(e)
}

/// Whether `e` is a foreign effect `Foreign[X]` (lane 221, DECISIONS 116.183 D1: one effect per foreign library): `X` is
/// non-empty and made of ASCII letters, digits and `_`. A bare `Foreign` is not one.
pub fn is_foreign_effect(e: &str) -> bool {
    match e.strip_prefix("Foreign[").and_then(|r| r.strip_suffix(']')) {
        Some(x) => !x.is_empty() && x.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        None => false,
    }
}

/// Whether `name` with `nargs` arguments is a builtin method call (channel and cell operations, `join` on a handle),
/// by the same arms `types.rs` matches first: `close()`, `clone()`, `join()`, `get()`, `set(x)`, and `recv_where`,
/// `select`, `is_closed` of any arity. Any other call of the name is a user trait method call.
pub fn builtin_method_call(name: &str, nargs: usize) -> bool {
    match name {
        "close" | "clone" | "join" | "get" => nargs == 0,
        "set" => nargs == 1,
        "recv_where" | "select" | "is_closed" => true,
        _ => false,
    }
}

/// Builtins and the effects each one performs (an empty list is pure). `None` means the name is not a builtin.
pub fn builtin_effects(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "print" | "eprint" | "__bench" | "__unit" | "channel" | "try_recv" | "Ok" | "Err" | "Some" | "None" | "own" | "classify" | "__cls_unwrap" | "log" | "cancel" | "raw_input" | "arg" | "exit" | "raw_line" | "__range" | "Pair" | "__arvec_new_in" | "__arvec_charge" | "__arvec_fill_in" | "__arvec_push_in" => Some(&[]),
        // Text conversions (R-CNV-1, R-CNV-2) and Float number conversions and math (R-FLT-6, R-FLT-7, R-FLT-11) are pure.
        "parse_int" | "int_str" | "len" | "float" | "to_int" | "floor" | "ceil" | "round" | "parse_float" | "sqrt" | "abs" | "float_bits" | "float_from_bits" | "_par_threads" => Some(&[]),
        "net_call" => Some(&["Net"]),
        "now" | "wall_clock_ms" | "monotonic_ms" | "test_clock_advance" | "runtime_stat" => Some(&["Clock"]),
        "send" | "__cls_audit_send" | "recv" | "yield" => Some(&["Suspend"]),
        "disk_write" | "disk_sync" => Some(&["Disk"]),
        // Host file I/O (R-IO-1): every file operation is a blocking disk call, so only Disk.
        "file_open" | "file_open_read" | "file_create" | "file_open_append" | "file_append" | "file_sync" | "file_read_at"
        | "file_size" | "file_truncate" => Some(&["Disk"]),
        // Host path operations (lane 074): directory and file names are disk calls too.
        "dir_create" | "dir_sync" | "dir_list" | "file_unlink" | "file_mtime" => Some(&["Disk"]),
        // Lane 075: the directory lock, the atomic rename and the atomic small-file replace are disk calls.
        "dir_lock" | "file_rename" | "file_replace" => Some(&["Disk"]),
        // Host socket I/O (R-IO-2): the calls that wait on a descriptor also suspend (R-IO-3).
        "tcp_listen" | "tcp_listen_at" | "net_deadline" => Some(&["Net"]),
        // Lane 372: two reads of a socket's name; one system call each, they never wait (Net only, no Suspend).
        "tcp_peer_ip4" | "tcp_listener_port" => Some(&["Net"]),
        "tcp_accept" | "tcp_connect" | "tcp_connect_to" | "tcp_read" | "tcp_write" | "tcp_sendfile" => Some(&["Net", "Suspend"]),
        // Host input (lane 303, DECISIONS 117.303): standard input is read like a file (Disk) and waits like a socket (Suspend).
        "stdin_read" => Some(&["Disk", "Suspend"]),
        "__rt_ctx_clock_ns" | "__rt_drain_install" | "__rt_drain_trigger" => Some(&["Clock"]),
        "__rt_ctx_cur_rf_num"
        | "__rt_ctx_scope_enter"
        | "__rt_ctx_cancel_new"
        | "__rt_ctx_cancel_fire"
        | "__rt_ctx_cancel_is_fired"
        | "__rt_ctx_scope_exit"
        | "__rt_ctx_was_canceled"
        | "__rt_ctx_siphash"
        | "__rt_drain_state"
        | "__rt_drain_sig"
        | "__rt_drain_dl_ns"
        | "__rt_drain_accept_tok"
        | "__rt_drain_inflight_tok"
        | "__rt_drain_wait_chan"
        | "__rt_drain_sim_schedule"
        | "__syncx_vault_new"
        | "__syncx_vault_take"
        | "__syncx_vault_put"
        | "__syncx_vault_wait_chan"
        | "__syncx_guard_make"
        | "__syncx_guard_get"
        | "__syncx_guard_set"
        | "__syncx_guard_release"
        | "__syncx_rcu_new"
        | "__syncx_rcu_load"
        | "__syncx_rcu_snap"
        | "__syncx_rcu_sub"
        | "__syncx_rcu_publish"
        | "__syncx_rcu_seq"
        | "__syncx_rcu_seen_seq"
        | "__syncx_rcu_mark_seen"
        | "__syncx_rcu_wait_chan"
        | "__syncx_oneshot_new"
        | "__syncx_oneshot_send"
        | "__syncx_oneshot_abort"
        | "__syncx_oneshot_try_recv"
        | "__syncx_oneshot_wait_chan"
        | "__syncx_oneshot_close_rx"
        | "__syncx_once_new"
        | "__syncx_once_get"
        | "__syncx_once_start"
        | "__syncx_once_wait_chan"
        | "__syncx_once_commit"
        | "__syncx_once_abort"
        | "__syncx_bcast_new"
        | "__syncx_bcast_sub"
        | "__syncx_bcast_send"
        | "__syncx_bcast_close"
        | "__syncx_bcast_try_recv"
        | "__syncx_bcast_wait_chan"
        | "__syncx_pool_new"
        | "__syncx_pool_acquire"
        | "__syncx_pool_wait_chan"
        | "__syncx_pool_commit"
        | "__syncx_pool_abort"
        | "__syncx_lease_get"
        | "__syncx_lease_return"
        | "__syncx_lease_evict"
        | "__syncx_sf_new"
        | "__syncx_sf_enter_int"
        | "__syncx_sf_enter_bytes"
        | "__syncx_sf_finish"
        | "__syncx_sf_forget_int"
        | "__syncx_sf_forget_bytes"
        | "__syncx_eg_new"
        | "__syncx_eg_ctx"
        | "__syncx_eg_checkout"
        | "__syncx_eg_sem_chan"
        | "__syncx_eg_ok"
        | "__syncx_eg_fail"
        | "__syncx_eg_wait"
        | "__syncx_eg_wait_chan" => Some(&[]),
        n if is_bytes_builtin(n) || is_vec_builtin(n) => Some(&[]),
        _ => None,
    }
}

/// Every name the compiler treats as a builtin call. A program that defines its own function with one of these
/// names gets that function instead, with the note `<name> shadows a built-in` (DECISIONS.md 70.13).
pub fn is_builtin_name(name: &str) -> bool {
    builtin_effects(name).is_some() || matches!(name, "race" | "retry")
}

/// The text conversions (R-CNV-1, R-CNV-2) and the Float conversions and math (R-FLT-6, R-FLT-7). A program may define its
/// own function with one of these names (the broker defines `parse_int(Str): Int`), and then that definition is the one called.
pub fn is_conversion(name: &str) -> bool {
    matches!(name, "parse_int" | "int_str" | "len" | "float" | "to_int" | "floor" | "ceil" | "round" | "parse_float" | "sqrt" | "abs" | "float_bits" | "float_from_bits")
}

/// The host I/O builtins (R-IO-1 to R-IO-4): effects, resource arguments and results are checked by `types.rs`.
pub fn is_host_builtin(name: &str) -> bool {
    matches!(
        name,
        "file_open"
            | "file_open_read"
            | "file_create"
            | "file_open_append"
            | "file_append"
            | "file_sync"
            | "file_read_at"
            | "file_size"
            | "file_truncate"
            | "dir_create"
            | "dir_sync"
            | "dir_list"
            | "file_unlink"
            | "file_mtime"
            | "dir_lock"
            | "file_rename"
            | "file_replace"
            | "tcp_listen"
            | "tcp_listen_at"
            | "tcp_accept"
            | "tcp_connect"
            | "tcp_connect_to"
            | "tcp_peer_ip4"
            | "tcp_listener_port"
            | "tcp_read"
            | "stdin_read"
            | "tcp_write"
            | "tcp_sendfile"
            | "arg"
            | "exit"
            | "net_deadline"
            | "test_clock_advance"
    )
}

/// The Vec builtins (Vec stage A). `vec_push`, `vec_pop`, `vec_swap` and `vec_clear` change their first argument in place.
pub fn is_vec_builtin(name: &str) -> bool {
    matches!(
        name,
        "vec_new"
            | "vec_fill"
            | "vec_len"
            | "vec_push"
            | "vec_pop"
            | "vec_swap"
            | "vec_clear"
            | "__arvec_new_in"
            | "__arvec_fill_in"
            | "__arvec_push_in"
            | "__arvec_charge"
    )
}

/// The Bytes builtins (R-BYT-1 to R-BYT-3). All are pure.
pub fn is_bytes_builtin(name: &str) -> bool {
    matches!(
        name,
        "bytes_new"
            | "slice"
            | "bytes_new_in"
            | "bytes_with_cap"
            | "bytes_cap"
            | "bytes_clear"
            | "bytes_truncate"
            | "bytes_push_be"
            | "bytes_push_copy"
            | "bytes_from_str"
            | "str_from_bytes"
            | "path_from_bytes"
            | "bytes_eq_str"
            | "bytes_len"
            | "bytes_get"
            | "bytes_set"
            | "bytes_copy"
            | "bytes_get_i16"
            | "bytes_get_i32"
            | "bytes_get_i64"
            | "bytes_get_i8"
            | "bytes_get_u16"
            | "bytes_get_u32"
            | "bytes_get_u64"
            | "bytes_put_i16"
            | "bytes_put_i32"
            | "bytes_put_i64"
            | "bytes_eq"
            | "crc32c"
            | "crc32c_update"
            | "bytes_get_be"
            | "bytes_put_be"
            | "widen"
            | "bytes_put_text_int"
            | "bytes_parse_float"
            | "wrapping_add"
            | "wrapping_sub"
            | "wrapping_mul"
            | "bytes_hash64"
            | "str_hash64"
    )
}

/// One direct effect use inside a body.
#[derive(Debug, Clone)]
struct Site {
    effect: String,
    line: usize,
    via: String,
}

#[derive(Debug, Clone, PartialEq)]
enum MethodScope {
    Any,
    Traits(Vec<String>),
    Concrete(String, Vec<String>),
}

#[derive(Debug, Clone, PartialEq)]
enum ScopeTy {
    Concrete(String),
    Dyn(String),
}

struct ScopeEntry {
    name: String,
    ty: Option<ScopeTy>,
    /// Declared effects if this binding is a function-typed parameter or local.
    fn_effs: Option<Vec<String>>,
    /// Synthetic lambda node name if this binding is a `templower` `tmp#` forwarder to a lambda.
    tmp_lam: Option<String>,
}

/// Peels mode wrappers (`borrow`, `var`, `unique`, `own`) to inspect an inner `fn(...)` AST type.
fn peel_fn_ty(mut t: &Type) -> Option<&Type> {
    while matches!(t.name.as_str(), "borrow" | "var" | "unique" | "own") && t.args.len() == 1 {
        t = &t.args[0];
    }
    (t.name == "fn" && !t.args.is_empty()).then_some(t)
}

#[derive(Debug, Clone)]
struct HofParamSpec {
    param_idx: usize,
    eff_vars: BTreeSet<String>,
    concrete: BTreeSet<String>,
}

#[derive(Debug, Clone)]
enum ArgEffSource {
    Node(String),
    Fixed(BTreeSet<String>),
}

#[derive(Debug, Clone)]
struct HofArgCall {
    line: usize,
    callee: String,
    eff_vars: BTreeSet<String>,
    concrete: BTreeSet<String>,
    arg_src: ArgEffSource,
    arg_desc: String,
}

struct TypeIndex<'a> {
    fns: &'a HashMap<&'a str, &'a FnDef>,
    fields: HashMap<&'a str, HashMap<&'a str, &'a crate::parser::Type>>,
    impls_for_method: HashMap<(&'a str, &'a str), Vec<&'a str>>,
    has_converts: bool,
    hof_params: HashMap<&'a str, Vec<HofParamSpec>>,
    fn_eff_vars: HashMap<&'a str, BTreeSet<String>>,
}

fn is_builtin_iter_recv(name: &str) -> bool {
    matches!(name, "Vec" | "Bytes" | "Slice" | "Iter" | "Iter2" | "Map" | "Pair" | "Option" | "Result")
}

fn is_builtin_iter_method(name: &str, nargs: usize) -> bool {
    match name {
        "iter" | "into_iter" | "flatten" | "enumerate" | "count" | "sum" | "product" | "min" | "max"
        | "to_vec" | "keys" | "values" | "entries" | "len" => nargs == 0,
        "map" | "filter" | "filter_map" | "flat_map" | "take" | "take_while" | "skip" | "skip_while"
        | "step_by" | "zip" | "chain" | "chunks" | "windows" | "inspect" | "reduce" | "for_each"
        | "try_reduce" | "try_for_each" | "min_by_key" | "max_by_key" | "find" | "find_map" | "any"
        | "all" | "position" | "partition" | "group_by" | "count_by" | "index_by" | "to_map"
        | "sort_by" | "sort_by_key" | "collect_in" | "get" | "has" | "at" => nargs == 1,
        "scan" | "fold" | "try_fold" | "get_or" => nargs == 2,
        "try_fold_ctx" => nargs == 3,
        _ => false,
    }
}

fn ty_to_scope_ty(t: &crate::parser::Type, tparam_bounds: &HashMap<String, Vec<String>>) -> Option<ScopeTy> {
    let mut cur = t;
    while matches!(cur.name.as_str(), "borrow" | "var" | "unique") && cur.args.len() == 1 {
        cur = &cur.args[0];
    }
    if cur.name == "dyn" && cur.args.len() == 1 {
        return Some(ScopeTy::Dyn(cur.args[0].name.clone()));
    }
    if is_builtin_iter_recv(&cur.name) {
        return Some(ScopeTy::Concrete(cur.name.clone()));
    }
    if cur.args.is_empty() && !cur.name.is_empty() && cur.name != "Self" && !tparam_bounds.contains_key(&cur.name) {
        return Some(ScopeTy::Concrete(cur.name.clone()));
    }
    None
}

fn expr_scope_ty(e: &Expr, scope: &[ScopeEntry], cx: &TypeIndex<'_>) -> Option<ScopeTy> {
    match &e.kind {
        ExprKind::StructLit { name, .. } | ExprKind::NewIn { ty: name, .. } => Some(ScopeTy::Concrete(name.clone())),
        ExprKind::Variant { ty, .. } if !ty.is_empty() => Some(ScopeTy::Concrete(ty.clone())),
        ExprKind::Str(_) => Some(ScopeTy::Concrete("Str".to_string())),
        ExprKind::Bool(_) => Some(ScopeTy::Concrete("Bool".to_string())),
        ExprKind::Float(_) => Some(ScopeTy::Concrete("Float".to_string())),
        ExprKind::VecLit(_) => Some(ScopeTy::Concrete("Vec".to_string())),
        ExprKind::Var(n) => scope.iter().rposition(|s| &s.name == n).and_then(|i| scope[i].ty.clone()),
        ExprKind::Call { name, args, .. } => {
            if name == "own" && args.len() == 1 {
                return expr_scope_ty(&args[0], scope, cx);
            }
            if name == "__range" {
                return Some(ScopeTy::Concrete("Iter".to_string()));
            }
            if matches!(name.as_str(), "vec_new" | "vec_fill") {
                return Some(ScopeTy::Concrete("Vec".to_string()));
            }
            if matches!(name.as_str(), "bytes_new" | "bytes_new_in" | "bytes_with_cap" | "bytes_from_str" | "slice") {
                return Some(ScopeTy::Concrete("Bytes".to_string()));
            }
            if matches!(name.as_str(), "Some" | "None") {
                return Some(ScopeTy::Concrete("Option".to_string()));
            }
            if matches!(name.as_str(), "Ok" | "Err") {
                return Some(ScopeTy::Concrete("Result".to_string()));
            }
            if name == "Pair" {
                return Some(ScopeTy::Concrete("Pair".to_string()));
            }
            let callee = cx.fns.get(name.as_str())?;
            if !callee.tparams.is_empty() {
                return None;
            }
            let ret = callee.ret.as_ref()?;
            ty_to_scope_ty(ret, &HashMap::new())
        }
        ExprKind::Method { name, .. } => match name.as_str() {
            "iter" | "into_iter" | "map" | "filter" | "filter_map" | "flat_map" | "flatten" | "scan"
            | "take" | "take_while" | "skip" | "skip_while" | "step_by" | "chain" | "chunks"
            | "windows" | "inspect" | "keys" | "values" | "entries" => Some(ScopeTy::Concrete("Iter".to_string())),
            "enumerate" | "zip" => Some(ScopeTy::Concrete("Iter2".to_string())),
            "group_by" | "count_by" | "index_by" | "to_map" => Some(ScopeTy::Concrete("Map".to_string())),
            "to_vec" | "collect_in" | "sort_by" | "sort_by_key" => Some(ScopeTy::Concrete("Vec".to_string())),
            "partition" => Some(ScopeTy::Concrete("Pair".to_string())),
            _ => None,
        },
        ExprKind::Field { base, name: field } => match expr_scope_ty(base, scope, cx)? {
            ScopeTy::Concrete(cname) => {
                let ft = cx.fields.get(cname.as_str())?.get(field.as_str())?;
                ty_to_scope_ty(ft, &HashMap::new())
            }
            ScopeTy::Dyn(_) => None,
        },
        ExprKind::If { then, els: Some(els), .. } => {
            let a = then.tail.as_deref().and_then(|t| expr_scope_ty(t, scope, cx))?;
            let b = els.tail.as_deref().and_then(|t| expr_scope_ty(t, scope, cx))?;
            if a == b { Some(a) } else { None }
        }
        _ => None,
    }
}

fn expr_fn_effs(e: &Expr, scope: &[ScopeEntry], cx: &TypeIndex<'_>) -> Option<Vec<String>> {
    match &e.kind {
        ExprKind::Var(n) => scope.iter().rev().find(|s| &s.name == n).and_then(|s| s.fn_effs.clone()),
        ExprKind::Field { base, name } => {
            let ScopeTy::Concrete(cname) = expr_scope_ty(base, scope, cx)? else { return None };
            let ft = cx.fields.get(cname.as_str())?.get(name.as_str())?;
            peel_fn_ty(ft).map(fn_type_effects)
        }
        ExprKind::Call { name, args, .. } => {
            if name == "own" && args.len() == 1 {
                return expr_fn_effs(&args[0], scope, cx);
            }
            if name.starts_with("__lam#") {
                return Some(Vec::new());
            }
            let callee = cx.fns.get(name.as_str())?;
            let ret = callee.ret.as_ref()?;
            peel_fn_ty(ret).map(fn_type_effects)
        }
        ExprKind::If { then, els: Some(els), .. } => {
            let a = then.tail.as_deref().and_then(|t| expr_fn_effs(t, scope, cx));
            let b = els.tail.as_deref().and_then(|t| expr_fn_effs(t, scope, cx));
            match (a, b) {
                (Some(mut x), Some(y)) => {
                    for e in y {
                        if !x.contains(&e) {
                            x.push(e);
                        }
                    }
                    Some(x)
                }
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
            b.tail.as_deref().and_then(|t| expr_fn_effs(t, scope, cx))
        }
        _ => None,
    }
}

#[derive(Debug, Default)]
struct BodyInfo {
    sites: Vec<Site>,
    /// Calls `recv.m(..)` of a method name that is not a built-in one, and static calls `T::m(..)`: (name, line, scope).
    /// Expanded in `check` (R-TRT-1). `Traits(traits)` narrows to the listed traits; `Concrete(ty, traits)` narrows to those
    /// traits and to `impl Trait for ty` (lane 449 B-1066, B-1362); `Any` takes every trait and impl of that method name.
    methods: Vec<(String, usize, MethodScope)>,
    /// Calls to user functions: (callee name, line). A started function (`spawn f(..)`, a `race` branch) is not a call
    /// edge: a call edge carries every effect of the callee, `Suspend` included, and a start does not (see `starts`).
    calls: Vec<(String, usize)>,
    /// Functions this body starts as riverflows: (callee name, line, the `via` text of the report). R-EFF-1 (lane 536,
    /// B-999): starting a riverflow performs the started function's effects except `Suspend`, which stays with the
    /// riverflow (the starter waits only at `join` or `race`, which are `Suspend` sites of their own).
    starts: Vec<(String, usize, String)>,
    /// Problems that have no effect code (unknown names).
    problems: Vec<String>,
    /// Names bound by some `x is p` in this body, so a use outside the binding's scope says why (E1414).
    is_bound: std::collections::HashSet<String>,
    /// Lane 919 (B-2191, DECISIONS 117.593): the next `if` that `walk_expr` sees is in a position where lower.rs narrows the names of
    /// `x is not p` (a statement of a block, the tail of a block, the body of a `match` arm). Set by those three callers right
    /// before the `if` and cleared after it, as `narrow_pos` of types.rs.
    narrow_pos: bool,
    /// Lane 919 (B-2191): the names of `x is not p` in an `if` with no `else` that is in none of those positions. They are not in
    /// scope after the `if`; types.rs refuses that `if` itself with E1414 (117.593 D2), so a later use of the name is left to it.
    is_deferred: std::collections::HashSet<String>,
    /// The bounds of each type parameter of the function (lane 449, D1).
    tparam_bounds: HashMap<String, Vec<String>>,
    /// The parameters whose declared type is exactly a type parameter (after one `borrow`, `var` or `unique` wrapper): name to type parameter.
    param_tparam: HashMap<String, String>,
    /// How many names at the start of the scope list are the function's parameters.
    nparams: usize,
    /// Effect variables declared on each called user HOF (empty for non-HOFs), used to strip callee-local variables at call sites.
    callee_eff_vars: HashMap<String, BTreeSet<String>>,
    /// Higher-order call-site argument bindings for effect-variable substitution and concrete callback effect checks.
    hof_args: Vec<HofArgCall>,
    /// Nested lambda bodies discovered inside this body, keyed by synthetic `__lam#<id>` name.
    lambdas: Vec<(String, BodyInfo)>,
    /// True when this BodyInfo belongs to a lambda body (allows `lam_info` to inherit `tparam_bounds` cleanly).
    is_lambda: bool,
}

impl BodyInfo {
    /// A body info that knows the type parameters of `f`.
    fn for_fn(f: &FnDef) -> BodyInfo {
        let mut info = BodyInfo::default();
        for tp in &f.tparams {
            info.tparam_bounds.insert(tp.name.clone(), tp.bounds.clone());
        }
        for p in &f.params {
            let ty = match p.ty.name.as_str() {
                "borrow" | "var" | "unique" if p.ty.args.len() == 1 => &p.ty.args[0],
                _ => &p.ty,
            };
            if ty.args.is_empty() && ty.region.is_none() && info.tparam_bounds.contains_key(&ty.name) {
                info.param_tparam.insert(p.name.clone(), ty.name.clone());
            } else {
                info.param_tparam.remove(&p.name);
            }
        }
        info.nparams = f.params.len();
        info
    }

    /// The bounds of the receiver `recv` of a method call, when it is a bare name that resolves to a parameter of a type
    /// parameter's type. The name resolves to the parameter only when its last occurrence in `scope` is in the parameter
    /// prefix: a later binder of the same name (`let`, `var`, a pattern, `with`, `arena`) or a static of that name hides it.
    fn receiver_bounds(&self, recv: &Expr, scope: &[ScopeEntry]) -> Option<Vec<String>> {
        let ExprKind::Var(n) = &recv.kind else { return None };
        if scope.iter().rposition(|s| &s.name == n)? >= self.nparams {
            return None;
        }
        self.tparam_bounds.get(self.param_tparam.get(n)?).cloned()
    }
}

pub struct Report {
    /// Formatted diagnostics, `error[E....]: <message> at line N` or `error: <message> at line N`.
    pub errors: Vec<String>,
    /// For each private function without a `with` clause: the inferred effect set.
    pub inferred: BTreeMap<String, Vec<String>>,
    /// For each private function without a `with` clause and each inferred effect: `(line, via)` of the earliest site,
    /// call or start edge in that function that carries the effect (B-1875).
    pub inferred_via: BTreeMap<(String, String), (usize, String)>,
}

/// Earliest-line `(line, via)` provenance in `info` for each effect not matched by `skip`.
fn body_effect_sites(
    info: &BodyInfo,
    eff: &HashMap<&str, BTreeSet<String>>,
    infos: &BTreeMap<&str, BodyInfo>,
    skip: impl Fn(&str) -> bool,
) -> BTreeMap<String, (usize, String)> {
    let mut reports: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for s in &info.sites {
        if !skip(s.effect.as_str()) {
            let entry = reports
                .entry(s.effect.clone())
                .or_insert((s.line, s.via.clone()));
            if s.line < entry.0 {
                *entry = (s.line, s.via.clone());
            }
        }
    }
    for (callee, line) in &info.calls {
        if let Some(set) = eff.get(callee.as_str()) {
            let evars = info.callee_eff_vars.get(callee.as_str());
            for e in set {
                if evars.is_some_and(|vs| vs.contains(e)) {
                    continue;
                }
                if !skip(e) {
                    let via_name = if callee.starts_with("$method:") {
                        infos
                            .get(callee.as_str())
                            .and_then(|node| {
                                node.calls
                                    .iter()
                                    .find(|(impl_fn, _)| eff.get(impl_fn.as_str()).is_some_and(|s| s.contains(e)))
                                    .map(|(impl_fn, _)| impl_fn.as_str())
                            })
                            .unwrap_or(callee.as_str())
                    } else {
                        callee.as_str()
                    };
                    let entry = reports
                        .entry(e.clone())
                        .or_insert((*line, format!("call to `{}`", via_name)));
                    if *line < entry.0 {
                        *entry = (*line, format!("call to `{}`", via_name));
                    }
                }
            }
        }
    }
    for h in &info.hof_args {
        if h.eff_vars.is_empty() {
            continue;
        }
        let callee_set = eff.get(h.callee.as_str());
        if !h.eff_vars.iter().any(|ev| callee_set.is_some_and(|s| s.contains(ev))) {
            continue;
        }
        let arg_effs: BTreeSet<String> = match &h.arg_src {
            ArgEffSource::Node(n) => eff.get(n.as_str()).cloned().unwrap_or_default(),
            ArgEffSource::Fixed(s) => s.clone(),
        };
        for e in arg_effs {
            if h.concrete.contains(&e) || skip(&e) {
                continue;
            }
            let via = format!("call to `{}`", h.callee);
            let entry = reports.entry(e).or_insert((h.line, via.clone()));
            if h.line < entry.0 {
                *entry = (h.line, via);
            }
        }
    }
    // Started functions (R-EFF-1, lane 536): after the sites and the calls, so an effect that a site or a call of the
    // same line also brings keeps the earlier report.
    for (callee, line, via) in &info.starts {
        if let Some(set) = eff.get(callee.as_str()) {
            let evars = info.callee_eff_vars.get(callee.as_str());
            for e in set.iter().filter(|e| e.as_str() != "Suspend" && !evars.is_some_and(|vs| vs.contains(*e))) {
                if !skip(e) {
                    let entry = reports.entry(e.clone()).or_insert((*line, via.clone()));
                    if *line < entry.0 {
                        *entry = (*line, via.clone());
                    }
                }
            }
        }
    }
    reports
}

/// Provenance map `(fn_name, effect) -> (line, via)` for private inferred functions (B-1875).
pub fn inferred_effect_sites(prog: &Program) -> BTreeMap<(String, String), (usize, String)> {
    check(prog).inferred_via
}

/// Format an `E0408` `Clock`/`Rand` diagnostic for an `idempotent fn` (B-1875): say `declares` when declared on `f`,
/// and name the inferred site/call/`spawn` edge when inferred.
pub fn idempotent_effect_error(
    f: &FnDef,
    bad: &str,
    inferred_via: &BTreeMap<(String, String), (usize, String)>,
) -> (usize, String) {
    if f.effects.as_ref().is_some_and(|declared| declared.iter().any(|e| e == bad)) {
        (f.line, format!("idempotent fn `{}` declares `{}` (R-SND-8)", f.name, bad))
    } else if let Some((line, via)) = inferred_via.get(&(f.name.clone(), bad.to_string())) {
        (*line, format!("idempotent fn `{}` uses `{}` via {} (R-SND-8)", f.name, bad, via))
    } else {
        (f.line, format!("idempotent fn `{}` uses `{}` (R-SND-8)", f.name, bad))
    }
}

pub fn check(prog: &Program) -> Report {
    check_with(prog, infer_effects)
}

/// `check` with the solver of the effect fixpoint passed in (a test compares two solvers).
fn check_with(
    prog: &Program,
    infer: for<'a> fn(&[&'a str], &HashMap<&'a str, BTreeSet<String>>, &BTreeMap<&'a str, BodyInfo>) -> HashMap<&'a str, BTreeSet<String>>,
) -> Report {
    let index: HashMap<&str, &FnDef> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut errors = Vec::new();

    // Trait methods (lane 035 S1 slice 2, R-TRT-1, R-TRT-8). A call `x.m()` is resolved by the types pass, which needs
    // the receiver type, and this pass runs first. So the call takes an upper bound on every resolution: the declared
    // effects of each trait method `m`, and the effects of each impl method `Trait::m[T]` (an impl's own effects are
    // inferred when it is private, so the impl is read, not only its signature).
    // Both maps carry the name of the trait, so a call on a type parameter can keep the traits of its bounds (lane 449, B-1066).
    let mut trait_sig_effs: HashMap<&str, Vec<(&str, String, String)>> = HashMap::new();
    for t in &prog.traits {
        for m in &t.methods {
            for e in m.effects.iter().flatten() {
                // Lane 302 (B-853): a `Foreign[X]` on a trait method binds its callers like a known effect does.
                if is_known_or_foreign_effect(e) {
                    trait_sig_effs.entry(m.name.as_str()).or_default().push((t.name.as_str(), e.clone(), format!("trait method `{}`", m.name)));
                } else {
                    let msg = format!("error[{}]: unknown effect `{}` in the `with` clause of trait method `{}` at line {}", E_EFFECT_VAR, e, m.name, m.line);
                    if !errors.contains(&msg) {
                        errors.push(msg);
                    }
                }
            }
            for pt in m.params.iter().map(|p| &p.ty).chain(m.ret.as_ref()) {
                check_stored_fn_effects(pt, m.line, &format!("trait method `{}`", m.name), &mut errors);
            }
        }
    }
    for s in &prog.structs {
        for (fname, ft) in &s.fields {
            check_stored_fn_effects(ft, s.line, &format!("field `{}` of `{}`", fname, s.name), &mut errors);
        }
    }
    for e in &prog.enums {
        for (vname, pts) in &e.variants {
            for pt in pts {
                check_stored_fn_effects(pt, e.line, &format!("variant `{}::{}`", e.name, vname), &mut errors);
            }
        }
    }
    for st in &prog.statics {
        check_stored_fn_effects(&st.ty, st.line, &format!("static `{}`", st.name), &mut errors);
    }
    for r in &prog.registries {
        for e in &r.effects {
            if !is_known_or_foreign_effect(e) {
                errors.push(format!("error[{}]: unknown effect `{}` in the `with` clause of registry `{}` at line {}", E_EFFECT_VAR, e, r.name, r.line));
            }
        }
        check_stored_fn_effects(&r.key, r.line, &format!("registry `{}`", r.name), &mut errors);
        for pt in &r.params {
            check_stored_fn_effects(pt, r.line, &format!("registry `{}`", r.name), &mut errors);
        }
        check_stored_fn_effects(&r.ret, r.line, &format!("registry `{}`", r.name), &mut errors);
    }
    let mut trait_impl_fns: HashMap<&str, Vec<(&str, &str, String)>> = HashMap::new();
    let mut concrete_impl_fns: HashMap<(&str, &str), Vec<(&str, String)>> = HashMap::new();
    let mut impls_for_method: HashMap<(&str, &str), Vec<&str>> = HashMap::new();
    for ti in &prog.trait_impls {
        for m in &ti.methods {
            let full = format!("{}::{}[{}]", ti.trait_name, m, ti.type_name);
            trait_impl_fns.entry(m.as_str()).or_default().push((
                ti.trait_name.as_str(),
                ti.type_name.as_str(),
                full.clone(),
            ));
            concrete_impl_fns
                .entry((ti.type_name.as_str(), m.as_str()))
                .or_default()
                .push((ti.trait_name.as_str(), full));
            impls_for_method.entry((ti.type_name.as_str(), m.as_str())).or_default().push(ti.trait_name.as_str());
        }
    }
    let fields: HashMap<&str, HashMap<&str, &crate::parser::Type>> = prog
        .structs
        .iter()
        .map(|s| (s.name.as_str(), s.fields.iter().map(|(n, t)| (n.as_str(), t)).collect()))
        .collect();
    let mut hof_params: HashMap<&str, Vec<HofParamSpec>> = HashMap::new();
    let mut fn_eff_vars: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for f in &prog.fns {
        let tps: HashSet<&str> = f.tparams.iter().map(|t| t.name.as_str()).collect();
        if tps.is_empty() && !f.params.iter().any(|p| peel_fn_ty(&p.ty).is_some()) {
            continue;
        }
        let mut evars = BTreeSet::new();
        for e in f.effects.iter().flatten() {
            if tps.contains(e.as_str()) {
                evars.insert(e.clone());
            }
        }
        let mut specs = Vec::new();
        for (i, p) in f.params.iter().enumerate() {
            if let Some(ft) = peel_fn_ty(&p.ty) {
                let mut pevs = BTreeSet::new();
                let mut pcon = BTreeSet::new();
                for e in fn_type_effects(ft) {
                    if tps.contains(e.as_str()) {
                        evars.insert(e.clone());
                        pevs.insert(e);
                    } else {
                        pcon.insert(e);
                    }
                }
                specs.push(HofParamSpec { param_idx: i, eff_vars: pevs, concrete: pcon });
            }
        }
        if !evars.is_empty() {
            fn_eff_vars.insert(f.name.as_str(), evars);
        }
        if !specs.is_empty() {
            hof_params.insert(f.name.as_str(), specs);
        }
    }
    let cx = TypeIndex {
        fns: &index,
        fields,
        impls_for_method,
        has_converts: prog.converts.iter().any(|c| c.has_method),
        hof_params,
        fn_eff_vars,
    };

    // Shared synthetic nodes for non-concrete trait method calls (`$method:<m>` or `$method:<m>:<traits>`): avoids O(sites * impls)
    // edge expansion while keeping exact per-impl effect flow and error provenance (B-1042).
    let mut synth_nodes: Vec<(String, BodyInfo)> = Vec::new();
    let mut synth_seen: HashMap<String, usize> = HashMap::new();
    // Direct effects and call edges per function.
    let mut infos: BTreeMap<&str, BodyInfo> = BTreeMap::new();
    for f in &prog.fns {
        let mut info = BodyInfo::for_fn(f);
        let mut scope: Vec<ScopeEntry> = f
            .params
            .iter()
            .map(|p| ScopeEntry {
                name: p.name.clone(),
                ty: ty_to_scope_ty(&p.ty, &info.tparam_bounds),
                fn_effs: peel_fn_ty(&p.ty).map(fn_type_effects),
                tmp_lam: None,
            })
            .collect();
        // Statics are in scope everywhere (R-SND-7).
        scope.extend(prog.statics.iter().map(|s| ScopeEntry { name: s.name.clone(), ty: None, fn_effs: None, tmp_lam: None }));
        walk_block(&f.body, &mut scope, &cx, &mut info);
        for (m, line, mscope) in std::mem::take(&mut info.methods) {
            let wanted_trait = |tr: &str| match &mscope {
                MethodScope::Any => true,
                MethodScope::Traits(b) | MethodScope::Concrete(_, b) => b.iter().any(|x| x == tr),
            };
            for (tr, effect, via) in trait_sig_effs.get(m.as_str()).into_iter().flatten() {
                if wanted_trait(tr) {
                    info.sites.push(Site { effect: effect.clone(), line, via: via.clone() });
                }
            }
            match &mscope {
                MethodScope::Concrete(c, b) => {
                    for (tr, full) in concrete_impl_fns.get(&(c.as_str(), m.as_str())).into_iter().flatten() {
                        if b.iter().any(|x| x == tr) {
                            info.calls.push((full.clone(), line));
                        }
                    }
                }
                MethodScope::Any | MethodScope::Traits(_) => {
                    let key = match &mscope {
                        MethodScope::Any => format!("$method:{m}"),
                        MethodScope::Traits(b) => {
                            let mut sorted = b.clone();
                            sorted.sort();
                            sorted.dedup();
                            format!("$method:{m}:{}", sorted.join("+"))
                        }
                        MethodScope::Concrete(..) => unreachable!(),
                    };
                    if !synth_seen.contains_key(&key) {
                        let mut node_info = BodyInfo::default();
                        for (tr, _, full) in trait_impl_fns.get(m.as_str()).into_iter().flatten() {
                            if wanted_trait(tr) {
                                node_info.calls.push((full.clone(), 0));
                            }
                        }
                        let idx = synth_nodes.len();
                        synth_seen.insert(key.clone(), idx);
                        synth_nodes.push((key.clone(), node_info));
                    }
                    info.calls.push((key, line));
                }
            }
        }
        let tps: HashSet<&str> = f.tparams.iter().map(|t| t.name.as_str()).collect();
        if let Some(effs) = &f.effects {
            for e in effs {
                if !is_known_or_foreign_effect(e) && !tps.contains(e.as_str()) {
                    errors.push(format!(
                        "error[{}]: unknown effect `{}` in the `with` clause of `{}` at line {}",
                        E_EFFECT_VAR, e, f.name, f.line
                    ));
                }
            }
        }
        // R-EFF-3 (E0303): check `fn(...)` effect clauses in parameters and return types, and reject effect variables
        // used simultaneously as value/type parameters, bounded, or inside stored/returned function types.
        for p in &f.params {
            if let Some(ft) = peel_fn_ty(&p.ty) {
                for a in &ft.args {
                    check_stored_fn_effects(a, f.line, &format!("parameter `{}` of `{}`", p.name, f.name), &mut errors);
                }
                for e in fn_type_effects(ft) {
                    if !is_known_or_foreign_effect(&e) && !tps.contains(e.as_str()) {
                        errors.push(format!(
                            "error[{}]: unknown effect `{}` in `fn(...)` parameter `{}` of `{}` at line {}",
                            E_EFFECT_VAR, e, p.name, f.name, f.line
                        ));
                    }
                }
            } else {
                check_stored_fn_effects(&p.ty, f.line, &format!("parameter `{}` of `{}`", p.name, f.name), &mut errors);
            }
        }
        if let Some(ret) = &f.ret {
            check_stored_fn_effects(ret, f.line, &format!("return type of `{}`", f.name), &mut errors);
        }
        if let Some(evars) = cx.fn_eff_vars.get(f.name.as_str()) {
            for tp in &f.tparams {
                if evars.contains(&tp.name) && !tp.bounds.is_empty() {
                    errors.push(format!(
                        "error[{}]: effect variable `{}` in `{}` cannot have trait bounds (R-EFF-3) at line {}",
                        E_EFFECT_VAR, tp.name, f.name, f.line
                    ));
                }
            }
            for ev in evars {
                let in_value_type = f.params.iter().any(|p| type_uses_as_value_param(&p.ty, ev))
                    || f.ret.as_ref().is_some_and(|r| type_uses_as_value_param(r, ev))
                    || block_uses_type_param(&f.body, ev);
                if in_value_type {
                    errors.push(format!(
                        "error[{}]: effect variable `{}` in `{}` cannot also be used as a type parameter (R-EFF-3) at line {}",
                        E_EFFECT_VAR, ev, f.name, f.line
                    ));
                }
            }
        }
        for (lam_name, lam_info) in std::mem::take(&mut info.lambdas) {
            let idx = synth_nodes.len();
            synth_seen.insert(lam_name.clone(), idx);
            synth_nodes.push((lam_name, lam_info));
        }
        // Lane 221 (R-EFF-1, DECISIONS 116.183 D1): a `@foreign(lib: X)` function performs `Foreign[X]`, so it declares it.
        if let Some(lib) = f.foreign_lib() {
            let want = format!("Foreign[{}]", lib);
            if !f.effects.iter().flatten().any(|e| *e == want) {
                errors.push(format!(
                    "error[{}]: foreign function `{}` does not declare `{}` at line {}\nhelp: add `with {}` to `{}` (a `@foreign(lib: {})` function performs `{}`, R-EFF-1)",
                    E_UNDECLARED_EFFECT, f.name, want, f.line, want, f.name, lib, want
                ));
            }
        }
        // Stage F3 (B-974): a `blocking: true` `@foreign` function suspends the calling riverflow, so it must declare `Suspend`.
        if crate::types::is_foreign_blocking(f) && !f.effects.iter().flatten().any(|e| e == "Suspend") {
            errors.push(format!(
                "error[{}]: blocking foreign function `{}` does not declare `Suspend` at line {}\nhelp: add `Suspend` to the `with` clause of `{}` (a `blocking: true` `@foreign` function suspends the riverflow, R-EFF-1)",
                E_UNDECLARED_EFFECT, f.name, f.line, f.name
            ));
        }
        for p in &info.problems {
            errors.push(p.clone());
        }
        infos.insert(f.name.as_str(), info);
    }

    // Declared functions have a fixed effect set. Private functions without a `with`
    // clause start empty and grow to a fixpoint through their callees.
    let declared: HashMap<&str, BTreeSet<String>> = prog
        .fns
        .iter()
        .filter(|f| f.is_pub || f.effects.is_some())
        .map(|f| {
            (
                f.name.as_str(),
                f.effects.clone().unwrap_or_default().into_iter().collect(),
            )
        })
        .collect();

    let (synth_names, synth_bodies): (Vec<String>, Vec<BodyInfo>) = synth_nodes.into_iter().unzip();
    let mut order: Vec<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
    for name in &synth_names {
        order.push(name.as_str());
    }
    for (name, info) in synth_names.iter().zip(synth_bodies) {
        infos.insert(name.as_str(), info);
    }
    let eff = infer(&order, &declared, &infos);

    // Stage F3 (B-974, R-RVR-3): a blocking `@foreign` stand-in body may not suspend or spawn.
    for f in &prog.fns {
        if crate::types::is_foreign_blocking(f) && !f.bodyless {
            let info = &infos[f.name.as_str()];
            let used = body_effect_sites(info, &eff, &infos, |_| false);
            for bad in ["Suspend", "Spawn"] {
                if let Some((line, via)) = used.get(bad) {
                    errors.push(format!(
                        "error[E1102]: blocking `@foreign` stand-in `{}` cannot perform `{}` (via {}) at line {} (R-RVR-3)\nhelp: a blocking call runs on the OS pool without suspending or spawning riverflows inside C",
                        f.name, bad, via, line
                    ));
                }
            }
        }
    }

    // Check each function that declares its effects (public, or annotated private).
    for f in &prog.fns {
        if !declared.contains_key(f.name.as_str()) {
            continue;
        }
        let allowed = &declared[f.name.as_str()];
        let info = &infos[f.name.as_str()];
        // Every undeclared effect, reported once at its first site in source order.
        let reports = body_effect_sites(info, &eff, &infos, |e| allowed.contains(e));
        for (effect, (line, via)) in reports {
            errors.push(format!(
                "error[{}]: function `{}` uses effect `{}` it did not declare (via {}) at line {}\nhelp: add `with {}` to `{}` or move the call out of it",
                E_UNDECLARED_EFFECT, f.name, effect, via, line, effect, f.name
            ));
        }
    }

    // Check higher-order call sites whose callback parameter has no effect variable (concrete effect set).
    for f in &prog.fns {
        let info = &infos[f.name.as_str()];
        for h in &info.hof_args {
            if !h.eff_vars.is_empty() {
                continue;
            }
            let arg_effs: BTreeSet<String> = match &h.arg_src {
                ArgEffSource::Node(n) => eff.get(n.as_str()).cloned().unwrap_or_default(),
                ArgEffSource::Fixed(s) => s.clone(),
            };
            for e in arg_effs {
                if !h.concrete.contains(&e) {
                    errors.push(format!(
                        "error[{}]: argument `{}` passed to `{}` performs effect `{}`, which the parameter does not declare (R-EFF-1, R-EFF-3) at line {}",
                        E_UNDECLARED_EFFECT, h.arg_desc, h.callee, e, h.line
                    ));
                }
            }
        }
    }

    errors.sort_by_key(|e| line_of(e));

    let mut inferred = BTreeMap::new();
    let mut inferred_via = BTreeMap::new();
    for f in &prog.fns {
        if !declared.contains_key(f.name.as_str()) {
            let info = &infos[f.name.as_str()];
            for (effect, where_via) in body_effect_sites(info, &eff, &infos, |_| false) {
                inferred_via.insert((f.name.clone(), effect), where_via);
            }
            inferred.insert(
                f.name.clone(),
                eff[f.name.as_str()].iter().cloned().collect::<Vec<_>>(),
            );
        }
    }
    Report { errors, inferred, inferred_via }
}

/// The effect set of one body from its sites and the current sets of the functions it calls or starts: a call carries
/// the callee's whole set, a start carries it without `Suspend` (R-EFF-1, lane 536).
fn next_set(info: &BodyInfo, eff: &HashMap<&str, BTreeSet<String>>) -> BTreeSet<String> {
    let mut next: BTreeSet<String> = info.sites.iter().map(|s| s.effect.clone()).collect();
    for (callee, _) in &info.calls {
        if let Some(set) = eff.get(callee.as_str()) {
            match info.callee_eff_vars.get(callee.as_str()) {
                Some(evars) => next.extend(set.iter().filter(|e| !evars.contains(*e)).cloned()),
                None => next.extend(set.iter().cloned()),
            }
        }
    }
    for h in &info.hof_args {
        if h.eff_vars.is_empty() {
            continue;
        }
        let callee_set = eff.get(h.callee.as_str());
        if !h.eff_vars.iter().any(|ev| callee_set.is_some_and(|s| s.contains(ev))) {
            continue;
        }
        let arg_effs: BTreeSet<String> = match &h.arg_src {
            ArgEffSource::Node(n) => eff.get(n.as_str()).cloned().unwrap_or_default(),
            ArgEffSource::Fixed(s) => s.clone(),
        };
        for e in arg_effs {
            if !h.concrete.contains(&e) {
                next.insert(e);
            }
        }
    }
    for (callee, ..) in &info.starts {
        if let Some(set) = eff.get(callee.as_str()) {
            match info.callee_eff_vars.get(callee.as_str()) {
                Some(evars) => next.extend(set.iter().filter(|e| e.as_str() != "Suspend" && !evars.contains(*e)).cloned()),
                None => next.extend(set.iter().filter(|e| e.as_str() != "Suspend").cloned()),
            }
        }
    }
    next
}

/// The effect set of every function: a declared function keeps its declared set, a private one without a `with` clause
/// starts empty and grows through its own sites and the sets of its callees until nothing changes. `order` is the
/// declaration order of the functions.
///
/// A worklist over the reverse call edges (lane 449, B-1040): a function is recomputed when it is first queued and
/// again only when the set of one of its callees grew, so an effect crosses a call chain in one pass whatever the order
/// the functions are written in. The sets only grow and are bounded, so the loop ends, also on a call cycle; the result
/// is the least fixpoint, the one the round-robin loop reaches.
fn infer_effects<'a>(
    order: &[&'a str],
    declared: &HashMap<&'a str, BTreeSet<String>>,
    infos: &BTreeMap<&'a str, BodyInfo>,
) -> HashMap<&'a str, BTreeSet<String>> {
    let mut eff: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for f in order {
        let start = match declared.get(f) {
            Some(set) => set.clone(),
            None => BTreeSet::new(),
        };
        eff.insert(f, start);
    }
    // The inferred functions that call each function. A declared function's set is fixed, so it never wakes a caller.
    let mut callers_of: HashMap<&str, Vec<&'a str>> = HashMap::new();
    for f in order {
        if declared.contains_key(f) {
            continue;
        }
        let starts = infos[f].starts.iter().map(|(callee, ..)| callee.as_str());
        let hofs = infos[f].hof_args.iter().filter_map(|h| match &h.arg_src {
            ArgEffSource::Node(n) => Some(n.as_str()),
            ArgEffSource::Fixed(_) => None,
        });
        for callee in infos[f].calls.iter().map(|(callee, _)| callee.as_str()).chain(starts).chain(hofs) {
            callers_of.entry(callee).or_default().push(f);
        }
    }
    let mut queue: std::collections::VecDeque<&'a str> = std::collections::VecDeque::new();
    let mut queued: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    // Reverse declaration order: a callee written after its caller is computed first.
    for f in order.iter().rev() {
        if !declared.contains_key(f) && queued.insert(f) {
            queue.push_back(f);
        }
    }
    while let Some(f) = queue.pop_front() {
        queued.remove(f);
        #[cfg(test)]
        INFER_VISITS.with(|c| c.set(c.get() + 1));
        let info = &infos[f];
        let next = next_set(info, &eff);
        if next != eff[f] {
            eff.insert(f, next);
            for caller in callers_of.get(f).into_iter().flatten() {
                if queued.insert(caller) {
                    queue.push_back(caller);
                }
            }
        }
    }
    eff
}

/// The round-robin loop that `infer_effects` was before lane 449 (B-1040), kept as the reference of the equality tests.
#[cfg(test)]
fn infer_effects_round_robin<'a>(
    order: &[&'a str],
    declared: &HashMap<&'a str, BTreeSet<String>>,
    infos: &BTreeMap<&'a str, BodyInfo>,
) -> HashMap<&'a str, BTreeSet<String>> {
    let mut eff: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for f in order {
        let start = match declared.get(f) {
            Some(set) => set.clone(),
            None => BTreeSet::new(),
        };
        eff.insert(f, start);
    }
    loop {
        let mut changed = false;
        for f in order {
            if declared.contains_key(f) {
                continue;
            }
            let next = next_set(&infos[f], &eff);
            if next != eff[f] {
                eff.insert(f, next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    eff
}

#[cfg(test)]
thread_local! {
    /// Lane 449 (B-1040): how many times the inference loop recomputed the set of one function (a test reads it).
    static INFER_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn line_of(msg: &str) -> usize {
    // The first line only: a `help:` line may follow the location.
    msg.lines().next().unwrap_or("").rsplit(" at line ")
        .next()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0)
}

fn walk_block(b: &Block, scope: &mut Vec<ScopeEntry>, cx: &TypeIndex<'_>, info: &mut BodyInfo) {
    let mark = scope.len();
    for s in &b.stmts {
        match s {
            Stmt::Let { name, ty, value, line } => {
                if info.is_lambda && matches!(&value.kind, ExprKind::Call { name: c, .. } if c.starts_with("__lam_param#")) {
                    let sty = ty.as_ref().and_then(|t| ty_to_scope_ty(t, &info.tparam_bounds));
                    let fn_effs = ty.as_ref().and_then(peel_fn_ty).map(fn_type_effects);
                    scope.push(ScopeEntry { name: name.clone(), ty: sty, fn_effs, tmp_lam: None });
                } else {
                    walk_expr(value, scope, cx, info);
                    let sty = ty.as_ref().and_then(|t| ty_to_scope_ty(t, &info.tparam_bounds)).or_else(|| expr_scope_ty(value, scope, cx));
                    if name.starts_with("__for_src#") {
                        if let Some(ScopeTy::Concrete(c)) = &sty {
                            if !is_builtin_iter_recv(c) {
                                if let (Some(ltrs), Some(atrs)) = (
                                    cx.impls_for_method.get(&(c.as_str(), "len")),
                                    cx.impls_for_method.get(&(c.as_str(), "at")),
                                ) {
                                    info.methods.push(("len".to_string(), *line, MethodScope::Concrete(c.clone(), ltrs.iter().map(|s| (*s).to_string()).collect())));
                                    info.methods.push(("at".to_string(), *line, MethodScope::Concrete(c.clone(), atrs.iter().map(|s| (*s).to_string()).collect())));
                                }
                            }
                        }
                    }
                    let fn_effs = ty.as_ref().and_then(peel_fn_ty).map(fn_type_effects).or_else(|| expr_fn_effs(value, scope, cx));
                    let tmp_lam = if name.starts_with("tmp#") || fn_effs.is_some() { extract_lam_name(value) } else { None };
                    scope.push(ScopeEntry { name: name.clone(), ty: sty, fn_effs, tmp_lam });
                }
            }
            Stmt::LetFields { ty, fields, value, .. } => {
                walk_expr(value, scope, cx, info);
                for f in fields {
                    let fty = cx.fields.get(ty.as_str()).and_then(|m| m.get(f.as_str())).and_then(|t| ty_to_scope_ty(t, &info.tparam_bounds));
                    scope.push(ScopeEntry { name: f.clone(), ty: fty, fn_effs: None, tmp_lam: None });
                }
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                walk_expr(value, scope, cx, info);
                scope.push(ScopeEntry { name: tx.clone(), ty: None, fn_effs: None, tmp_lam: None });
                scope.push(ScopeEntry { name: rx.clone(), ty: None, fn_effs: None, tmp_lam: None });
            }
            Stmt::Expr(e) => {
                info.narrow_pos = matches!(e.kind, ExprKind::If { .. });
                walk_expr(e, scope, cx, info);
                info.narrow_pos = false;
            }
            Stmt::Discard(e) => walk_expr(e, scope, cx, info),
            Stmt::Return(e, _) => walk_expr(e, scope, cx, info),
            Stmt::IndexAssign { base, index: ix, value, line, .. } => {
                walk_expr(ix, scope, cx, info);
                walk_expr(value, scope, cx, info);
                if !scope.iter().any(|s| &s.name == base) && !info.is_deferred.contains(base) {
                    info.problems.push(format!("error[E1402]: unknown name `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or make the name with `let` before this line", base, line));
                }
            }
            Stmt::Assign { base, value, line, .. } => {
                walk_expr(value, scope, cx, info);
                if !scope.iter().any(|s| &s.name == base) && !info.is_deferred.contains(base) {
                    info.problems.push(format!("error[E1402]: unknown name `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or make the name with `let` before this line", base, line));
                }
            }
            Stmt::Var { name, ty, value, .. } => {
                walk_expr(value, scope, cx, info);
                let sty = ty.as_ref().and_then(|t| ty_to_scope_ty(t, &info.tparam_bounds)).or_else(|| expr_scope_ty(value, scope, cx));
                let fn_effs = ty.as_ref().and_then(peel_fn_ty).map(fn_type_effects).or_else(|| expr_fn_effs(value, scope, cx));
                let tmp_lam = extract_lam_name(value);
                scope.push(ScopeEntry { name: name.clone(), ty: sty, fn_effs, tmp_lam });
            }
            Stmt::SetVar { name, value, line } => {
                walk_expr(value, scope, cx, info);
                if !scope.iter().any(|s| &s.name == name) && !info.is_deferred.contains(name) {
                    info.problems.push(format!("error[E1402]: unknown name `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or make the name with `let` before this line", name, line));
                }
            }
            Stmt::While { cond, body, .. } => {
                let mark = scope.len();
                walk_cond(cond, scope, cx, info);
                walk_block(body, scope, cx, info);
                scope.truncate(mark);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        info.narrow_pos = matches!(t.kind, ExprKind::If { .. });
        walk_expr(t, scope, cx, info);
        info.narrow_pos = false;
    }
    scope.truncate(mark);
}

/// The names a pattern binds (`_` binds nothing).
fn pat_binds(p: &Pat) -> Vec<String> {
    match p {
        Pat::Wild | Pat::Lit(..) => Vec::new(),
        Pat::Bind(n) => vec![n.clone()],
        Pat::Variant { binds, .. } => binds.iter().filter(|b| *b != "_").cloned().collect(),
        // Not yet flat when a test calls the checker straight after the parser: the names of the slots or of the first alternative.
        Pat::Nest { subs, .. } => subs.iter().flat_map(pat_binds).collect(),
        Pat::Or(alts) => alts.first().map_or_else(Vec::new, pat_binds),
    }
}

/// A condition: the bindings of its `x is p` conjuncts are in scope for the conjuncts to their right and are left in
/// `scope` for the caller's then-block or loop body (R-MAT-7).
fn walk_cond(e: &Expr, scope: &mut Vec<ScopeEntry>, cx: &TypeIndex<'_>, info: &mut BodyInfo) {
    match &e.kind {
        ExprKind::Binary { op: BinOp::And, lhs, rhs, .. } => {
            walk_cond(lhs, scope, cx, info);
            walk_cond(rhs, scope, cx, info);
        }
        ExprKind::Is { scrut, pat, negated: false } => {
            walk_expr(scrut, scope, cx, info);
            let binds = pat_binds(pat);
            info.is_bound.extend(binds.iter().cloned());
            scope.extend(binds.into_iter().map(|name| ScopeEntry { name, ty: None, fn_effs: None, tmp_lam: None }));
        }
        _ => walk_expr(e, scope, cx, info),
    }
}

fn walk_expr(e: &Expr, scope: &mut Vec<ScopeEntry>, cx: &TypeIndex<'_>, info: &mut BodyInfo) {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => {}
        ExprKind::Var(name) => {
            if !scope.iter().any(|s| &s.name == name) && !info.is_deferred.contains(name) && !cx.fns.contains_key(name.as_str()) {
                if info.is_bound.contains(name) {
                    info.problems.push(format!(
                        "error[E1414]: `{}` is bound by an `is` whose binding is not in scope here: it is in scope in the then-block, to the right of `&&`, in the `else` of `is not`, or after `is not` plus a diverging block (R-MAT-7) at line {}",
                        name, e.line
                    ));
                } else {
                    info.problems.push(format!("error[E1402]: unknown name `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or make the name with `let` before this line", name, e.line));
                }
            }
        }
        ExprKind::Call { name, args, .. } if name == "channel" && args.len() >= 2 => {
            // The overflow policy is a name, not a variable (R-CHN-4); types.rs checks it.
            walk_expr(&args[0], scope, cx, info);
            for a in &args[1..] {
                if !matches!(a.kind, ExprKind::Var(_)) {
                    walk_expr(a, scope, cx, info);
                }
            }
        }
        ExprKind::Call { name, args, .. } if name == "race" || name == "retry" => {
            // The branches and the retried operation are function names (R-SCP-2, R-SND-5).
            for a in args {
                match &a.kind {
                    ExprKind::Var(f) if cx.fns.contains_key(f.as_str()) => {
                        if name == "retry" {
                            info.calls.push((f.clone(), a.line));
                        } else {
                            // R-EFF-1 (lane 536): each branch is started, so it performs the branch's effects except `Suspend`.
                            info.starts.push((f.clone(), a.line, format!("`race` branch `{}`", f)));
                        }
                    }
                    _ => {
                        info.problems.push(format!("error[E1402]: unknown function `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or define the function with `fn`", render_name(a), a.line));
                    }
                }
            }
            if name == "race" {
                // Race starts riverflows (Spawn) and waits for the first (Suspend).
                info.sites.push(Site { effect: "Spawn".to_string(), line: e.line, via: "`race`".to_string() });
                info.sites.push(Site { effect: "Suspend".to_string(), line: e.line, via: "`race`".to_string() });
            }
        }
        // An implicit coercion to `dyn` (lane 035 S3, R-TRT-9) is no call: its operand is the effect site.
        ExprKind::Call { name, args, .. } if name == "dyn" => {
            for a in args {
                walk_expr(a, scope, cx, info);
            }
        }
        ExprKind::Call { name, args, .. } if name.starts_with("__lam#") => {
            let mut lam_info = BodyInfo::default();
            lam_info.is_lambda = true;
            lam_info.tparam_bounds = info.tparam_bounds.clone();
            if let Some(Expr { kind: ExprKind::Block(b), .. }) = args.first() {
                walk_block(b, scope, cx, &mut lam_info);
            }
            info.problems.append(&mut lam_info.problems);
            info.lambdas.append(&mut lam_info.lambdas);
            info.lambdas.push((name.clone(), lam_info));
        }
        ExprKind::Call { name, .. } if name.starts_with("__lam_param#") => {}
        ExprKind::Call { name, args, .. }
            if name.starts_with("__for_cond#") || name.starts_with("__for_elem#") || name.starts_with("__for_idx#") =>
        {
            for a in args {
                walk_expr(a, scope, cx, info);
            }
        }
        ExprKind::Call { name, args, .. } => {
            for (i, a) in args.iter().enumerate() {
                // The arena of `bytes_new_in(a, n)` is checked by types.rs (E0201), as the region of `new_in`.
                if name == "bytes_new_in" && i == 0 {
                    continue;
                }
                walk_expr(a, scope, cx, info);
            }
            if let Some(local) = scope.iter().rev().find(|s| &s.name == name) {
                if let Some(lam) = &local.tmp_lam {
                    info.calls.push((lam.clone(), e.line));
                    return;
                }
                if let Some(effs) = &local.fn_effs {
                    for eff_name in effs {
                        info.sites.push(Site {
                            effect: eff_name.clone(),
                            line: e.line,
                            via: format!("call to function parameter `{}`", name),
                        });
                    }
                    return;
                }
            }
            let user = cx.fns.contains_key(name.as_str());
            match if user { None } else { builtin_effects(name) } {
                Some(effects) if !effects.is_empty() => {
                    for effect in effects {
                        info.sites.push(Site {
                            effect: effect.to_string(),
                            line: e.line,
                            via: format!("`{}`", name),
                        });
                    }
                }
                Some(_) => {}
                None => {
                    if cx.fns.contains_key(name.as_str()) {
                        info.calls.push((name.clone(), e.line));
                        if let Some(evars) = cx.fn_eff_vars.get(name.as_str()) {
                            info.callee_eff_vars.insert(name.clone(), evars.clone());
                        }
                        if let Some(specs) = cx.hof_params.get(name.as_str()) {
                            for sp in specs {
                                if let Some(arg) = args.get(sp.param_idx) {
                                    if let Some((arg_src, arg_desc)) = resolve_callable_arg(arg, scope, cx) {
                                        info.hof_args.push(HofArgCall {
                                            line: e.line,
                                            callee: name.clone(),
                                            eff_vars: sp.eff_vars.clone(),
                                            concrete: sp.concrete.clone(),
                                            arg_src,
                                            arg_desc,
                                        });
                                    }
                                }
                            }
                        }
                    } else if name == "convert" && cx.has_converts {
                        // Resolved by `types` using source and target error types; `Convert` bodies are pure (B-1478).
                    } else {
                        info.problems.push(format!(
                            "error[E1402]: unknown function `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or define the function with `fn`",
                            name, e.line
                        ));
                    }
                }
            }
        }
        ExprKind::Spawn { name, args } => {
            for a in args {
                walk_expr(a, scope, cx, info);
            }
            // R-EFF-6: starting a riverflow needs Spawn. R-EFF-1 (lane 536, B-999): it also performs the started function's
            // effects except `Suspend`, which stays with the riverflow: a start edge, not a call edge.
            info.sites.push(Site { effect: "Spawn".to_string(), line: e.line, via: "`spawn`".to_string() });
            if cx.fns.contains_key(name.as_str()) {
                info.starts.push((name.clone(), e.line, format!("spawn of `{}`", name)));
                if let Some(evars) = cx.fn_eff_vars.get(name.as_str()) {
                    info.callee_eff_vars.insert(name.clone(), evars.clone());
                }
                if let Some(specs) = cx.hof_params.get(name.as_str()) {
                    for sp in specs {
                        if let Some(arg) = args.get(sp.param_idx) {
                            if let Some((arg_src, arg_desc)) = resolve_callable_arg(arg, scope, cx) {
                                info.hof_args.push(HofArgCall {
                                    line: e.line,
                                    callee: name.clone(),
                                    eff_vars: sp.eff_vars.clone(),
                                    concrete: sp.concrete.clone(),
                                    arg_src,
                                    arg_desc,
                                });
                            }
                        }
                    }
                }
            } else {
                info.problems.push(format!(
                    "error[E1402]: unknown function `{}` (R-TYP-2) at line {}\nhelp: check the spelling, or define the function with `fn`",
                    name, e.line
                ));
            }
        }
        ExprKind::Binary { op: BinOp::And, .. } => {
            let mark = scope.len();
            walk_cond(e, scope, cx, info);
            scope.truncate(mark);
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(lhs, scope, cx, info);
            walk_expr(rhs, scope, cx, info);
        }
        ExprKind::Neg(inner, _) | ExprKind::BitNot(inner, _) | ExprKind::Not(inner) => walk_expr(inner, scope, cx, info),
        ExprKind::Try(inner, _) => walk_expr(inner, scope, cx, info),
        ExprKind::If { cond, then, els } => {
            // `is` bindings (R-MAT-7): a `&&` chain binds in the then-block; `x is not p` binds in the `else`
            // block, or, with no `else`, in the rest of the enclosing block (types.rs checks the divergence).
            // Lane 919 (B-2191): the rest of the block only where lower.rs narrows (117.593); elsewhere the names are not in scope.
            let narrow_pos = std::mem::take(&mut info.narrow_pos);
            let mark = scope.len();
            walk_cond(cond, scope, cx, info);
            walk_block(then, scope, cx, info);
            scope.truncate(mark);
            let neg = match &cond.kind {
                ExprKind::Is { pat, negated: true, .. } => pat_binds(pat),
                _ => Vec::new(),
            };
            match els {
                Some(b) => {
                    scope.extend(neg.into_iter().map(|name| ScopeEntry { name, ty: None, fn_effs: None, tmp_lam: None }));
                    walk_block(b, scope, cx, info);
                    scope.truncate(mark);
                }
                None if narrow_pos => scope.extend(neg.into_iter().map(|name| ScopeEntry { name, ty: None, fn_effs: None, tmp_lam: None })),
                None => info.is_deferred.extend(neg),
            }
        }
        ExprKind::Is { scrut, pat, .. } => {
            walk_expr(scrut, scope, cx, info);
            info.is_bound.extend(pat_binds(pat));
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => walk_block(b, scope, cx, info),
        ExprKind::Arena { name, block, .. } => {
            // The arena name is a value in scope inside the block (R-REG-1).
            scope.push(ScopeEntry { name: name.clone(), ty: None, fn_effs: None, tmp_lam: None });
            walk_block(block, scope, cx, info);
            scope.pop();
        }
        ExprKind::With { name, value, body, .. } => {
            // The resource is named inside the block only (R-OWN-12): a use after it is an unknown name.
            walk_expr(value, scope, cx, info);
            scope.push(ScopeEntry { name: name.clone(), ty: None, fn_effs: None, tmp_lam: None });
            walk_block(body, scope, cx, info);
            scope.pop();
        }
        // The region name is checked by types.rs (E0201), not as an ordinary name.
        ExprKind::NewIn { fields, .. } => {
            for (_, a) in fields {
                walk_expr(a, scope, cx, info);
            }
        }
        ExprKind::Decode { arg, .. } => walk_expr(arg, scope, cx, info),
        ExprKind::StructLit { fields, .. } => {
            for (_, a) in fields {
                walk_expr(a, scope, cx, info);
            }
        }
        ExprKind::Variant { args, .. } => {
            for a in args {
                walk_expr(a, scope, cx, info);
            }
        }
        // lane 283b: `T::m(args)` is a trait method call like `x.m(args)`; record the name so the effect walk sees it at the definition.
        ExprKind::StaticCall { ty, name, args, .. } => {
            for a in args {
                walk_expr(a, scope, cx, info);
            }
            // `ty` is a type parameter of the function (the parser makes a static call only then): its bounds are the traits.
            let mscope = match info.tparam_bounds.get(ty) {
                Some(b) => MethodScope::Traits(b.clone()),
                None => MethodScope::Any,
            };
            info.methods.push((name.clone(), e.line, mscope));
        }
        ExprKind::Field { base, .. } => walk_expr(base, scope, cx, info),
        ExprKind::Index { base, index: ix } => {
            walk_expr(base, scope, cx, info);
            walk_expr(ix, scope, cx, info);
        }
        ExprKind::VecLit(elems) => {
            for a in elems {
                walk_expr(a, scope, cx, info);
            }
        }
        ExprKind::Match { scrut, arms } => {
            walk_expr(scrut, scope, cx, info);
            for arm in arms {
                let mark = scope.len();
                match &arm.pat {
                    Pat::Wild | Pat::Lit(..) => {}
                    Pat::Bind(n) => scope.push(ScopeEntry { name: n.clone(), ty: None, fn_effs: None, tmp_lam: None }),
                    Pat::Variant { binds, .. } => {
                        scope.extend(binds.iter().filter(|b| *b != "_").map(|name| ScopeEntry { name: name.clone(), ty: None, fn_effs: None, tmp_lam: None }))
                    }
                    Pat::Nest { .. } | Pat::Or(_) => {
                        scope.extend(pat_binds(&arm.pat).into_iter().map(|name| ScopeEntry { name, ty: None, fn_effs: None, tmp_lam: None }))
                    }
                }
                info.narrow_pos = matches!(arm.body.kind, ExprKind::If { .. });
                walk_expr(&arm.body, scope, cx, info);
                info.narrow_pos = false;
                scope.truncate(mark);
            }
        }
        ExprKind::Select { arms, .. } => {
            use crate::parser::SelectArmKind;
            let has_default = arms.iter().any(|a| matches!(a.kind, SelectArmKind::Default));
            if !has_default {
                info.sites.push(Site { effect: "Suspend".to_string(), line: e.line, via: "`select`".to_string() });
            }
            if arms.iter().any(|a| matches!(a.kind, SelectArmKind::After { .. } | SelectArmKind::CtxDone { .. })) {
                info.sites.push(Site { effect: "Clock".to_string(), line: e.line, via: "`select`".to_string() });
            }
            for arm in arms {
                let mark = scope.len();
                match &arm.kind {
                    SelectArmKind::Recv { bind, chan } => {
                        walk_expr(chan, scope, cx, info);
                        if bind != "_" {
                            scope.push(ScopeEntry { name: bind.clone(), ty: None, fn_effs: None, tmp_lam: None });
                        }
                    }
                    SelectArmKind::Send { chan, val } => {
                        walk_expr(chan, scope, cx, info);
                        walk_expr(val, scope, cx, info);
                    }
                    SelectArmKind::CtxDone { bind, ctx } => {
                        walk_expr(ctx, scope, cx, info);
                        if bind != "_" {
                            scope.push(ScopeEntry { name: bind.clone(), ty: None, fn_effs: None, tmp_lam: None });
                        }
                    }
                    SelectArmKind::After(ms) => walk_expr(ms, scope, cx, info),
                    SelectArmKind::Default => {}
                }
                info.narrow_pos = matches!(arm.body.kind, ExprKind::If { .. });
                walk_expr(&arm.body, scope, cx, info);
                info.narrow_pos = false;
                scope.truncate(mark);
            }
        }
        ExprKind::Method { recv, name, args, .. } => {
            walk_expr(recv, scope, cx, info);
            for a in args {
                walk_expr(a, scope, cx, info);
            }
            // lane 035 review (batch A): the builtin arms are picked by name and arity, as `types.rs` picks them; any other
            // call of the name is a trait method call, whatever its name (`w.join(2)` on a trait `join` is that method).
            let builtin = builtin_method_call(name, args.len());
            if !builtin {
                let recv_bounds = info.receiver_bounds(recv, scope);
                let recv_sty = if recv_bounds.is_some() { None } else { expr_scope_ty(recv, scope, cx) };
                let seq_impl_concrete = matches!(&recv_sty, Some(ScopeTy::Concrete(c)) if !is_builtin_iter_recv(c))
                    && matches!(
                        recv_sty.as_ref(),
                        Some(ScopeTy::Concrete(c)) if cx.impls_for_method.contains_key(&(c.as_str(), name.as_str()))
                    );
                let is_iter_recv = matches!(&recv_sty, Some(ScopeTy::Concrete(c)) if is_builtin_iter_recv(c))
                    || (recv_bounds.is_none()
                        && !matches!(&recv_sty, Some(ScopeTy::Dyn(_)))
                        && !seq_impl_concrete
                        && is_builtin_iter_method(name, args.len())
                        && (!matches!(name.as_str(), "len" | "get" | "clone" | "at")
                            || args.iter().any(|a| resolve_callable_arg(a, scope, cx).is_some())));
                if is_iter_recv && is_builtin_iter_method(name, args.len()) {
                    if name == "try_fold_ctx" && args.len() == 3 {
                        info.sites.push(Site { effect: "Clock".to_string(), line: e.line, via: "`try_fold_ctx`".to_string() });
                    }
                    if let Some(ScopeTy::Concrete(c)) = &recv_sty {
                        if !is_builtin_iter_recv(c) {
                            if let (Some(ltrs), Some(atrs)) = (
                                cx.impls_for_method.get(&(c.as_str(), "len")),
                                cx.impls_for_method.get(&(c.as_str(), "at")),
                            ) {
                                info.methods.push(("len".to_string(), e.line, MethodScope::Concrete(c.clone(), ltrs.iter().map(|s| (*s).to_string()).collect())));
                                info.methods.push(("at".to_string(), e.line, MethodScope::Concrete(c.clone(), atrs.iter().map(|s| (*s).to_string()).collect())));
                            }
                        }
                    }
                    for a in args {
                        if let Some((arg_src, arg_desc)) = resolve_callable_arg(a, scope, cx) {
                            match arg_src {
                                ArgEffSource::Node(n) => info.calls.push((n, e.line)),
                                ArgEffSource::Fixed(s) => {
                                    for eff_name in s {
                                        info.sites.push(Site {
                                            effect: eff_name,
                                            line: e.line,
                                            via: format!("call to `{}`", arg_desc),
                                        });
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let mscope = if let Some(b) = recv_bounds {
                        MethodScope::Traits(b)
                    } else {
                        match recv_sty {
                            Some(ScopeTy::Dyn(tr)) => MethodScope::Traits(vec![tr]),
                            Some(ScopeTy::Concrete(c)) => match cx.impls_for_method.get(&(c.as_str(), name.as_str())) {
                                Some(trs) if !trs.is_empty() => {
                                    let traits = trs.iter().map(|s| (*s).to_string()).collect();
                                    MethodScope::Concrete(c, traits)
                                }
                                _ => MethodScope::Any,
                            },
                            None => MethodScope::Any,
                        }
                    };
                    info.methods.push((name.clone(), e.line, mscope));
                }
            }
            // Waiting for a riverflow to finish is a suspension (R-EFF-1).
            // B-1032: `close()` on a resource or `@foreign` handle is explicitly exempt from `Disk`/`Net`/`Foreign[X]`
            // (matching `File.close()`, `Conn.close()`, `with`, and `on_unwind` cleanup; `FFI_DESIGN.md` section 18 D2, `CORE_CALCULUS.md` R-EFF-1).
            if builtin && name == "join" {
                info.sites.push(Site { effect: "Suspend".to_string(), line: e.line, via: "`join`".to_string() });
            }
        }
    }
}

/// A short name for a diagnostic: the variable name, or `expression`.
fn render_name(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Var(v) => v.clone(),
        _ => "expression".to_string(),
    }
}

fn check_stored_fn_effects(t: &Type, line: usize, place: &str, errors: &mut Vec<String>) {
    if t.name == "fn" {
        for e in fn_type_effects(t) {
            if !is_known_or_foreign_effect(&e) {
                errors.push(format!(
                    "error[{}]: unknown or disallowed effect `{}` in stored `fn(...)` type in {} (R-EFF-3) at line {}",
                    E_EFFECT_VAR, e, place, line
                ));
            }
        }
    }
    for a in &t.args {
        check_stored_fn_effects(a, line, place, errors);
    }
}

fn type_uses_as_value_param(t: &Type, name: &str) -> bool {
    if t.name == "fn" {
        return t.args.iter().any(|a| type_uses_as_value_param(a, name));
    }
    if t.name == name {
        return true;
    }
    t.args.iter().any(|a| type_uses_as_value_param(a, name))
}

fn block_uses_type_param(b: &Block, name: &str) -> bool {
    for s in &b.stmts {
        match s {
            Stmt::Let { ty: Some(t), value, .. } | Stmt::Var { ty: Some(t), value, .. } => {
                if type_uses_as_value_param(t, name) || expr_uses_type_param(value, name) {
                    return true;
                }
            }
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => {
                if expr_uses_type_param(value, name) {
                    return true;
                }
            }
            Stmt::IndexAssign { index, value, .. } => {
                if expr_uses_type_param(index, name) || expr_uses_type_param(value, name) {
                    return true;
                }
            }
            Stmt::While { cond, body, .. } => {
                if expr_uses_type_param(cond, name) || block_uses_type_param(body, name) {
                    return true;
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    b.tail.as_deref().is_some_and(|t| expr_uses_type_param(t, name))
}

fn expr_uses_type_param(e: &Expr, name: &str) -> bool {
    match &e.kind {
        ExprKind::Call { args, inst, .. } => {
            inst.borrow().as_ref().is_some_and(|ts| ts.iter().any(|t| type_uses_as_value_param(t, name)))
                || args.iter().any(|a| expr_uses_type_param(a, name))
        }
        ExprKind::Decode { target, arg } => type_uses_as_value_param(target, name) || expr_uses_type_param(arg, name),
        ExprKind::Block(b) | ExprKind::TryBlock(b) => block_uses_type_param(b, name),
        ExprKind::If { cond, then, els } => {
            expr_uses_type_param(cond, name) || block_uses_type_param(then, name) || els.as_ref().is_some_and(|b| block_uses_type_param(b, name))
        }
        ExprKind::Arena { budget, block, .. } => budget.as_deref().is_some_and(|b| expr_uses_type_param(b, name)) || block_uses_type_param(block, name),
        ExprKind::With { value, body, .. } => expr_uses_type_param(value, name) || block_uses_type_param(body, name),
        ExprKind::Match { scrut, arms } => expr_uses_type_param(scrut, name) || arms.iter().any(|a| expr_uses_type_param(&a.body, name)),
        ExprKind::Binary { lhs, rhs, .. } => expr_uses_type_param(lhs, name) || expr_uses_type_param(rhs, name),
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } => expr_uses_type_param(x, name),
        ExprKind::Index { base, index } => expr_uses_type_param(base, name) || expr_uses_type_param(index, name),
        ExprKind::Method { recv, args, .. } => expr_uses_type_param(recv, name) || args.iter().any(|a| expr_uses_type_param(a, name)),
        ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => args.iter().any(|a| expr_uses_type_param(a, name)),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, v)| expr_uses_type_param(v, name)),
        _ => false,
    }
}

fn extract_lam_name(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Call { name, .. } if name.starts_with("__lam#") => Some(name.clone()),
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().and_then(extract_lam_name),
        _ => None,
    }
}

fn resolve_callable_arg(e: &Expr, scope: &[ScopeEntry], cx: &TypeIndex<'_>) -> Option<(ArgEffSource, String)> {
    match &e.kind {
        ExprKind::Call { name, .. } if name.starts_with("__lam#") => Some((ArgEffSource::Node(name.clone()), "<lambda>".to_string())),
        ExprKind::Var(n) => {
            if let Some(entry) = scope.iter().rev().find(|s| &s.name == n) {
                if let Some(lam) = &entry.tmp_lam {
                    return Some((ArgEffSource::Node(lam.clone()), "<lambda>".to_string()));
                }
                if let Some(effs) = &entry.fn_effs {
                    return Some((ArgEffSource::Fixed(effs.iter().cloned().collect()), n.clone()));
                }
                return None;
            }
            if cx.fns.contains_key(n.as_str()) {
                return Some((ArgEffSource::Node(n.clone()), n.clone()));
            }
            None
        }
        ExprKind::Block(b) => {
            let mut local_lams: Vec<(String, String)> = Vec::new();
            for s in &b.stmts {
                if let Stmt::Let { name, value, .. } = s {
                    if name.starts_with("tmp#") {
                        if let Some(lam) = extract_lam_name(value) {
                            local_lams.push((name.clone(), lam));
                        }
                    }
                }
            }
            if let Some(t) = &b.tail {
                if let ExprKind::Var(vn) = &t.kind {
                    if let Some((_, lam)) = local_lams.iter().rev().find(|(k, _)| k == vn) {
                        return Some((ArgEffSource::Node(lam.clone()), "<lambda>".to_string()));
                    }
                }
                return resolve_callable_arg(t, scope, cx);
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn errs(src: &str) -> Vec<String> {
        check(&parse(src).unwrap()).errors
    }

    #[test]
    fn declared_effect_is_accepted() {
        let src = "fn next(ch: Channel[Int]): Int with Suspend { recv(ch) }";
        assert!(errs(src).is_empty());
    }

    #[test]
    fn undeclared_suspend_in_private_fn_with_annotation_is_rejected() {
        let src = "fn peek(ch: Channel[Int]): Int with Net { recv(ch) }";
        let e = errs(src);
        assert_eq!(e.len(), 1);
        assert!(e[0].starts_with("error[E0301]:"), "{}", e[0]);
        assert!(e[0].lines().next().unwrap_or("").ends_with("at line 1"), "{}", e[0]);
    }

    #[test]
    fn effect_flows_through_calls_to_public_function() {
        let src = "fn inner() { now() }\npub fn outer() { inner() }";
        let e = errs(src);
        assert_eq!(e.len(), 1);
        assert!(e[0].contains("`Clock`"), "{}", e[0]);
        assert!(e[0].contains("at line 2"), "{}", e[0]);
    }

    #[test]
    fn private_effects_are_inferred_not_checked() {
        let src = "fn helper() { yield() }\npub fn run() with Suspend { helper() }";
        let report = check(&parse(src).unwrap());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.inferred["helper"], vec!["Suspend".to_string()]);
    }

    #[test]
    fn spawn_requires_spawn_effect() {
        let src = "fn w() { yield() }\npub fn go() { spawn w() }";
        let e = errs(src);
        assert_eq!(e.len(), 1);
        assert!(e[0].contains("`Spawn`"), "{}", e[0]);
    }

    /// Lane 536 (B-999): a private starter infers the started function's effects except `Suspend` (R-EFF-1).
    #[test]
    fn eff536_inferred_private_starter_holds_the_started_clock() {
        let src = "fn helper(x: Int): Int { yield(); now() + x }\nfn mid(): Handle[Int] { let h = spawn helper(1); h }\npub fn main() with Spawn, Suspend, Clock { let h = mid(); print(h.join() > 0); }";
        let report = check(&parse(src).unwrap());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.inferred["helper"], vec!["Clock".to_string(), "Suspend".to_string()]);
        assert_eq!(report.inferred["mid"], vec!["Clock".to_string(), "Spawn".to_string()]);
    }

    #[test]
    fn eff536_inferred_private_race_starter_holds_the_branch_clock() {
        let src = "fn a(): Int with Clock, Suspend { yield(); let t = now(); if t >= 0 { 1 } else { 0 } }\nfn b(): Int with Suspend { yield(); yield(); 2 }\nfn pick(): Int { race(a, b) }\npub fn main() with Spawn, Suspend, Clock { print(pick()); }";
        let report = check(&parse(src).unwrap());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.inferred["pick"], vec!["Clock".to_string(), "Spawn".to_string(), "Suspend".to_string()]);
    }

    /// Lane 536: `Suspend` stays with the riverflow (k01's private twin), and a pin on the start of a `Clock` function by a declared starter.
    #[test]
    fn eff536_suspend_stays_with_the_riverflow() {
        let src = "fn worker(x: Int): Int with Suspend { yield(); x }\nfn start2() { spawn worker(1); }\npub fn main() with Spawn { start2(); print(1); }";
        let report = check(&parse(src).unwrap());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.inferred["start2"], vec!["Spawn".to_string()]);
    }

    #[test]
    fn unresolved_name_is_e1402() {
        let e = errs("fn f(): Int {\n    let a = 1;\n    a + missing\n}");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E1402]: unknown name `missing`"), "{}", e[0]);
        assert!(e[0].lines().next().unwrap().ends_with("at line 3"), "{}", e[0]);
    }

    #[test]
    fn unresolved_function_is_e1402() {
        let e = errs("pub fn f(): Int {\n    missing(1)\n}");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E1402]: unknown function `missing`"), "{}", e[0]);
    }

    #[test]
    fn unresolved_spawn_target_is_e1402() {
        let e = errs("pub fn go() with Spawn {\n    spawn missing()\n}");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E1402]: unknown function `missing`"), "{}", e[0]);
    }

    #[test]
    fn unknown_effect_name_is_e0303() {
        let e = errs("pub fn f() with Frobnicate { }");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E0303]: unknown effect `Frobnicate`"), "{}", e[0]);
    }

    // Lane 448 (B-997): the trait form of the same error, once per method and name, with the method's line and E0303.
    #[test]
    fn unknown_effect_name_on_a_trait_method_is_e0303() {
        let e = errs("trait Mixer {\n    fn mix2(borrow self, a: Int): Int with Frobnicate;\n    fn ok(borrow self): Int with Net;\n}\npub fn main() { }");
        assert_eq!(e.len(), 1, "{:?}", e);
        assert_eq!(e[0], "error[E0303]: unknown effect `Frobnicate` in the `with` clause of trait method `mix2` at line 2");
    }

    // Lane 035 S1, slice 2: a call of a trait method takes the effects of the trait signature and of the impls.
    const WAIT: &str = "trait Wait {\n    fn wait(borrow self): Int with Suspend;\n}\nstruct S { n: Int }\n";

    #[test]
    fn trt_effects_private_caller_infers_the_trait_declared_effect() {
        let src = format!("{}impl Wait for S {{\n    fn wait(borrow self): Int with Suspend {{ self.n }}\n}}\nfn inner(s: borrow S): Int {{ s.wait() }}\npub fn main() {{}}\n", WAIT);
        let r = check(&parse(&src).unwrap());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.inferred["inner"], vec!["Suspend".to_string()]);
    }

    #[test]
    fn trt_effects_private_caller_infers_the_effect_of_a_private_impl_body() {
        let src = format!("{}impl Wait for S {{\n    fn wait(borrow self): Int {{ now(); self.n }}\n}}\nfn inner(s: borrow S): Int {{ s.wait() }}\npub fn main() {{}}\n", WAIT.replace(" with Suspend", ""));
        let r = check(&parse(&src).unwrap());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.inferred["inner"], vec!["Clock".to_string()]);
    }

    #[test]
    fn trt_effects_public_caller_without_the_effect_is_e0301() {
        let src = format!("{}impl Wait for S {{\n    fn wait(borrow self): Int with Suspend {{ self.n }}\n}}\npub fn outer(s: borrow S): Int {{ s.wait() }}\npub fn main() {{}}\n", WAIT);
        let e = errs(&src);
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E0301]:") && e[0].contains("trait method `wait`"), "{}", e[0]);
    }

    #[test]
    fn trt_effects_public_caller_declaring_the_effect_is_accepted() {
        let src = format!("{}impl Wait for S {{\n    fn wait(borrow self): Int with Suspend {{ self.n }}\n}}\npub fn outer(s: borrow S): Int with Suspend {{ s.wait() }}\npub fn main() {{}}\n", WAIT);
        assert!(errs(&src).is_empty(), "{:?}", errs(&src));
    }

    // ----- lane 449 (B-1040): the effect fixpoint is a worklist; tests of this lane are in this block -----

    /// `f1` calls `f2` ... calls `f{n}` which calls `now()`, written caller first, every function private without a `with`.
    fn eff449_chain_caller_first(n: usize) -> String {
        let mut src = String::new();
        for i in 1..=n {
            let body = if i == n { "now()".to_string() } else { format!("f{}(x + 1)", i + 1) };
            src.push_str(&format!("fn f{}(x: Int): Int {{ {} }}\n", i, body));
        }
        src.push_str("fn main() with Clock { print(f1(0)); }\n");
        src
    }

    #[test]
    fn eff449_b1040_work_of_the_inference_loop_on_a_caller_first_chain_is_linear() {
        let n = 400;
        let prog = parse(&eff449_chain_caller_first(n)).unwrap();
        INFER_VISITS.with(|c| c.set(0));
        let r = check(&prog);
        let visits = INFER_VISITS.with(|c| c.get());
        eprintln!("eff449 work counter: {} visits for a caller-first chain of {}", visits, n);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.inferred["f1"], vec!["Clock".to_string()]);
        assert_eq!(r.inferred[&format!("f{}", n)], vec!["Clock".to_string()]);
        // 3 times (n + n - 1); the round-robin loop needs about n * n / 2 here.
        assert!(visits <= 3 * (n + n - 1), "{} visits for {} functions", visits, n);
    }

    /// A seeded linear congruential generator (Knuth's MMIX constants).
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, bound: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % bound
        }
    }

    #[test]
    fn eff449_b1040_worklist_equals_the_round_robin_reference_on_pseudo_random_call_graphs() {
        const EFFS: [&str; 7] = ["Net", "Clock", "Disk", "Suspend", "Spawn", "Rand", "Foreign[Libc]"];
        let mut rng = Lcg(449);
        for case in 0..2000 {
            let n = 5 + rng.next(56);
            let names: Vec<String> = (0..n).map(|i| format!("g{}", i)).collect();
            let order: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
            let mut declared: HashMap<&str, BTreeSet<String>> = HashMap::new();
            let mut infos: BTreeMap<&str, BodyInfo> = BTreeMap::new();
            for (i, name) in order.iter().enumerate() {
                let mut info = BodyInfo::default();
                // A random site per function (some functions have none).
                if rng.next(4) != 0 {
                    info.sites.push(Site { effect: EFFS[rng.next(EFFS.len())].to_string(), line: i + 1, via: "x".to_string() });
                }
                for _ in 0..rng.next(5) {
                    info.calls.push((names[rng.next(n)].clone(), i + 1));
                }
                // Lane 536 (R-EFF-1): start edges, which carry a callee's set without `Suspend`.
                for _ in 0..rng.next(3) {
                    info.starts.push((names[rng.next(n)].clone(), i + 1, "spawn of `x`".to_string()));
                }
                if rng.next(3) == 0 {
                    declared.insert(name, (0..rng.next(3)).map(|_| EFFS[rng.next(EFFS.len())].to_string()).collect());
                }
                infos.insert(name, info);
            }
            let fast = infer_effects(&order, &declared, &infos);
            let slow = infer_effects_round_robin(&order, &declared, &infos);
            assert_eq!(fast, slow, "case {} with {} functions differs", case, n);
        }
    }

    #[test]
    fn eff449_b1040_worklist_equals_the_round_robin_reference_on_the_fixtures() {
        let wait = "trait Wait {\n    fn wait(borrow self): Int with Suspend;\n}\nstruct S { n: Int }\n";
        let fixtures = vec![
            format!("{}impl Wait for S {{\n    fn wait(borrow self): Int with Suspend {{ self.n }}\n}}\nfn inner(s: borrow S): Int {{ s.wait() }}\npub fn main() {{}}\n", wait),
            format!("{}impl Wait for S {{\n    fn wait(borrow self): Int {{ now(); self.n }}\n}}\nfn inner(s: borrow S): Int {{ s.wait() }}\npub fn main() {{}}\n", wait.replace(" with Suspend", "")),
            format!("{}impl Wait for S {{\n    fn wait(borrow self): Int with Suspend {{ self.n }}\n}}\npub fn outer(s: borrow S): Int {{ s.wait() }}\npub fn main() {{}}\n", wait),
            "fn inner() { now() }\npub fn outer() { inner() }".to_string(),
            "fn helper() { yield() }\npub fn run() with Suspend { helper() }".to_string(),
            "fn a(n: Int): Int { b(n) }\nfn b(n: Int): Int { if n > 0 { a(n - 1) } else { now() } }\npub fn main() with Clock { print(a(3)); }".to_string(),
            "fn r(n: Int): Int { if n > 0 { r(n - 1) } else { yield() } }\npub fn main() with Suspend { print(r(3)); }".to_string(),
            "fn d(): Int with Clock { now() }\nfn p(): Int { d() }\npub fn main() with Clock { print(p()); }".to_string(),
            eff449_chain_caller_first(40),
            // Lane 536 (R-EFF-1): s09's spawn chain written callee first, s08's race, and a private starter of a `Suspend` function.
            "fn inner(): Int { now() }\nfn outer(): Int { let h = spawn inner(); h.join() }\npub fn main() with Spawn, Suspend, Clock { let h = spawn outer(); print(h.join() > 0); }".to_string(),
            "fn a(): Int with Clock, Suspend { yield(); let t = now(); if t >= 0 { 1 } else { 0 } }\nfn b(): Int with Suspend { yield(); yield(); 2 }\nfn pick(): Int { race(a, b) }\npub fn main() with Spawn, Suspend, Clock { print(pick()); }".to_string(),
            "fn worker(x: Int): Int with Suspend { yield(); x }\nfn start2() { spawn worker(1); }\npub fn main() with Spawn { start2(); print(1); }".to_string(),
            "fn outer(): Int { let h = spawn inner(); h.join() }\nfn inner(): Int { let h = spawn outer(); yield(); now() }\npub fn main() with Spawn, Suspend, Clock { let h = spawn outer(); print(h.join() > 0); }".to_string(),
        ];
        for src in &fixtures {
            let prog = parse(src).unwrap();
            let fast = check_with(&prog, infer_effects);
            let slow = check_with(&prog, infer_effects_round_robin);
            assert_eq!(fast.inferred, slow.inferred, "{}", src);
            assert_eq!(fast.errors, slow.errors, "{}", src);
        }
    }

    #[test]
    fn b1032_close_on_foreign_handle_is_exempt_from_foreign_effect() {
        let head = "\
            enum AppError { Closing }\n\
            impl Error for AppError { code: \"E_CLOSE\", retryable: false, personal: false }\n\
            @foreign(lib: Libc, reason: \"allocates\", closes: h_close)\n\
            resource type H closes AppError { }\n\
            @foreign(lib: Libc, reason: \"allocates\")\n\
            fn h_make(): H with Foreign[Libc];\n\
            @foreign(lib: Libc, reason: \"reads\")\n\
            fn h_len(h: borrow H): Int with Foreign[Libc];\n";
        // Explicit exemption: `h.close()` does not require `Foreign[Libc]` (nor infer it).
        let ok_src = format!(
            "{}fn close_priv(h: unique H) {{ discard h.close(); }}\n\
             pub fn close_pub(h: unique H) {{ discard h.close(); }}\n\
             pub fn main() with Foreign[Libc] {{ close_pub(h_make()); }}\n",
            head
        );
        let rep = check(&parse(&ok_src).unwrap());
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert!(rep.inferred["close_priv"].is_empty(), "{:?}", rep.inferred);

        // Positive control: calling `h_len(h)` without `Foreign[Libc]` still triggers E0301.
        let bad_src = format!(
            "{}pub fn peek(h: unique H): Int {{ let n = h_len(h); discard h.close(); n }}\n",
            head
        );
        let e = errs(&bad_src);
        assert_eq!(e.len(), 1, "{:?}", e);
        assert!(e[0].starts_with("error[E0301]:") && e[0].contains("Foreign[Libc]"), "{:?}", e);
    }

    #[test]
    fn b1000_unknown_effect_checks_reject_malformed_foreign_clauses() {
        assert!(!is_foreign_effect("Foreign[]"));
        assert!(!is_foreign_effect("Foreign[a-b]"));
        assert!(is_foreign_effect("Foreign[Shim]"));
        assert!(errs("fn f() with Foreign {}\n").iter().any(|m| m.contains("unknown effect `Foreign`")));
        assert!(errs("trait Tr { fn m(borrow self) with Foreign; }\n").iter().any(|m| m.contains("unknown effect `Foreign`")));
        assert!(errs("fn f() with Foreign[Shim] {}\n").is_empty());
    }

    #[test]
    fn b1042_synthetic_method_nodes_preserve_e0301_impl_names_and_scale() {
        let src = "\
            trait Work { fn go(borrow self): Int; }\n\
            struct S0 { v: Int }\n\
            struct S1 { v: Int }\n\
            impl Work for S0 { fn go(borrow self): Int { self.v } }\n\
            impl Work for S1 { fn go(borrow self): Int { now() } }\n\
            pub fn call_concrete(s: S0): Int { s.go() }\n\
            pub fn call_dyn(d: dyn Work): Int { d.go() }\n\
            pub fn main() {}\n";
        let prog = parse(src).unwrap();
        let rep = check(&prog);
        assert_eq!(rep.errors.len(), 1, "{:?}", rep.errors);
        assert!(rep.errors[0].starts_with("error[E0301]: function `call_dyn` uses effect `Clock`"), "{:?}", rep.errors);
        assert!(rep.errors[0].contains("Work::go[S1]") && !rep.errors[0].contains("$method"), "{:?}", rep.errors);

        // Multi-impl trait probe matches round-robin reference cleanly.
        let mut big = String::from("trait Step { fn step(self, acc: Int): Int; }\n");
        for i in 0..80 {
            big.push_str(&format!(
                "struct T{i} {{ v: Int }}\n\
                 impl Step for T{i} {{ fn step(self, acc: Int): Int {{ acc + self.v }} }}\n\
                 fn run{i}(t: T{i}): Int {{ t.step(1) }}\n"
            ));
        }
        big.push_str("pub fn main() {}\n");
        let bprog = parse(&big).unwrap();
        let fast = check_with(&bprog, infer_effects);
        let slow = check_with(&bprog, infer_effects_round_robin);
        assert!(fast.errors.is_empty());
        assert_eq!(fast.inferred, slow.inferred);
    }
}

// Ambient operations can observe or change the host even when their effect list is empty.
pub(crate) fn ambient(name: &str) -> bool {
    matches!(name, "print" | "eprint" | "log" | "arg" | "exit" | "raw_input" | "raw_line"
        | "channel" | "try_recv" | "cancel" | "__cls_unwrap" | "__cls_audit_send" | "__unit" | "__bench"
        | "select" | "_par_threads") || name.starts_with("__rt_") || name.starts_with("__syncx_")
}

fn promised_pure(f: &FnDef) -> bool {
    f.attrs.iter().any(|a| matches!(a.name.as_str(), "pure" | "#pure_domain"))
}

pub(crate) fn has_purity_contracts(prog: &Program) -> bool {
    prog.fns.iter().any(promised_pure) || prog.traits.iter().any(|t| t.methods.iter().any(promised_pure))
}

/// Follow resolved calls starting at every contract, visiting recursive helpers once.
/// The package boundary is checked on every edge, including edges into already visited bodies.
pub(crate) fn purity_errors(
    prog: &Program,
    effects: &HashMap<&str, Vec<String>>,
    calls: impl Fn(&FnDef, &mut Vec<(String, usize)>),
) -> Vec<(usize, String)> {
    let mut errors = Vec::new();
    let mut roots = BTreeSet::new();
    for tr in &prog.traits {
        for m in tr.methods.iter().filter(|m| promised_pure(m)) {
            if m.effects.iter().flatten().next().is_some() {
                errors.push((m.line, format!("pure trait method `{}::{}` declares effects", tr.name, m.name)));
            }
            for imp in prog.trait_impls.iter().filter(|i| i.trait_name == tr.name) {
                roots.insert(format!("{}::{}[{}]", tr.name, m.name, imp.type_name));
            }
        }
    }
    let functions: HashMap<_, _> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();
    let contract = |f: &FnDef| promised_pure(f) || roots.contains(&f.name);
    let mut queue = std::collections::VecDeque::new();
    for f in prog.fns.iter().filter(|f| contract(f)) {
        queue.push_back((f, f.pkg.as_str()));
    }
    let mut visited = BTreeSet::new();
    let mut edges = Vec::new();
    while let Some((f, owner)) = queue.pop_front() {
        if !visited.insert((f.name.as_str(), owner)) {
            continue;
        }
        if let Some(es) = effects.get(f.name.as_str()).filter(|es| !es.is_empty()) {
            errors.push((f.line, format!("pure function `{}` has effects `{}`", f.name, es.join(", "))));
        }
        edges.clear();
        calls(f, &mut edges);
        for (name, line) in edges.drain(..) {
            if let Some(&callee) = functions.get(name.as_str()) {
                if callee.pkg != owner && !callee.pkg.is_empty() && !contract(callee) {
                    errors.push((line, format!("pure function `{}` calls `{}` outside its package without an explicit purity contract", f.name, name)));
                } else {
                    let pkg = if callee.pkg.is_empty() { owner } else { callee.pkg.as_str() };
                    queue.push_back((callee, pkg));
                }
            } else if ambient(&name) {
                errors.push((line, format!("pure function `{}` cannot call ambient host builtin `{}` (@pure / pure_domain)", f.name, name)));
            }
        }
    }
    errors
}

pub(crate) fn template_purity_error(p:&mut Program) -> Option<String> {
    struct Scan<'a>{ users:BTreeSet<&'a str>,bad:Option<(String,usize)> }
    impl crate::testlower::Visit for Scan<'_> {
        fn expr(&mut self,e:&mut Expr){
            let name=match &e.kind{
                ExprKind::Call{name,..} if !self.users.contains(name.as_str()) => name.as_str(),
                ExprKind::Select{..}=>"select",
                ExprKind::Spawn{..}=>"spawn",
                _=>return,
            };
            if ambient(name) || name=="spawn" || builtin_effects(name).is_some_and(|eff|!eff.is_empty()){
                self.bad=Some((name.to_owned(),e.line));
            }
        }
    }
    if !p.fns.iter().any(|f|!f.tparams.is_empty() && promised_pure(f)){return None;}
    let names:Vec<_>=p.fns.iter().map(|f|f.name.clone()).collect();
    let mut scan=Scan{users:names.iter().map(String::as_str).collect(),bad:None};
    for f in p.fns.iter_mut().filter(|f|!f.tparams.is_empty()&&promised_pure(f)) {
        if f.effects.iter().flatten().next().is_some(){
            return Some(format!("error[E0301]: pure function `{}` declares effects at line {}",f.name,f.line));
        }
        crate::testlower::walk_block(&mut f.body,&mut scan);
        if let Some((name,line))=scan.bad.take(){
            return Some(format!("error[E0301]: pure function `{}` cannot use `{name}` at line {line}",f.name));
        }
    }
    None
}
