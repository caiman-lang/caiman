//! C backend (stage B0, DECISIONS.md 20.1). `emit` lowers a program that passed the front end to one
//! C99 file. The file has a runtime (the scheduler, channels, trace and disk of `interp.rs`, written in
//! C and mirroring it step for step), the program's types, and its functions.
//!
//! Lowering: a function that can suspend (send, recv, join, yield, race), cancel, or is a spawn target,
//! or calls one of those, becomes an explicit state machine. Its frame is heap data (`fN_frame`: the
//! header with the state, the return slot, the parameters and every local and temporary). Its step
//! function switches on the state at entry and jumps to a label after each suspend point. The other
//! functions are plain C, including recursive ones that cannot suspend: they call each other directly on the C
//! stack, with a stack-budget check on entry (DECISIONS 103.60). Every C name that depends on a type is a placeholder until the end of the
//! program, when all unifications are done (`replace_refs`).
//!
//! Anything not lowered is an error `cgen: unsupported: <feature> at line N` (NOT_IMPLEMENTED.md, C backend).

use crate::parser::{Arm, BinOp, Block, ConvSite, Expr, ExprKind, FnDef, IntTy, Lit, Pat, Program, SelectArm, SelectArmKind, Stmt, Type};
use std::collections::{BTreeMap, HashMap, HashSet};

// Lane 352 (B-350, DECISIONS 117.352 D1, D2): the MIR emitter reads the private declaration and type helpers of this module.
#[path = "cgen_mir.rs"]
pub mod cgen_mir;

/// A type during emission. `Var` is a unification variable (resolved through `Cg::uf`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Ty {
    /// An integer of the given type: `Int`, or a fixed width (DECISIONS.md 22.2).
    Int(IntTy),
    /// `Float`: a C `double`.
    Float,
    Bool,
    Str,
    Unit,
    Var(usize),
    /// `Result[E, T]`, error type first, as written.
    Res(Box<Ty>, Box<Ty>),
    /// `Option[T]` (lane 116): `{ tag; some }`, tag 1 for `Some` and 0 for `None`.
    Opt(Box<Ty>),
    /// `Vec[T]` (Vec stage A, lane 121): `{ T *data; int64_t len; int64_t cap; }`, the buffer owned by the value.
    Vec(Box<Ty>),
    Chan(Box<Ty>),
    Handle(Box<Ty>),
    /// `Cell[T]`: a mutable field that starts empty (R-REG-5). Its value is a pointer to a copy, so a
    /// struct that holds a cell can refer to itself through the cell (the copies are never mutated).
    Cell(Box<Ty>),
    /// A Bytes buffer (R-BYT-1): a pointer and a length (`rt_bytes`).
    Bytes,
    Named(String),
    /// Compiler-known parameterized `std/syncx` type.
    Syncx(String, Vec<Ty>),
    /// Inline array of `rt_sel_node` elements stored inside a `select` frame/local.
    SelNodes(usize),
    /// The type of a block that never ends normally (its last statement returns).
    Never,
}

fn is_syncx_builtin_c(name: &str, arity: usize) -> bool {
    match name {
        "Mutex" | "MutexGuard" | "Watch" | "WatchTx" | "WatchRx" | "WatchPair"
        | "RwSnapshot" | "OnceCell" | "OnceTicket" | "OnceAcquire" | "OneshotTx"
        | "OneshotRx" | "OneshotPair" | "BroadcastTx" | "BroadcastRx" | "BroadcastPair"
        | "Pool" | "PoolInitTicket" | "PoolAcquire" | "Lease" | "ErrGroup"
        | "EgWorker" => arity == 1,
        "Singleflight" | "SfLeader" | "SfOutcome" => arity == 2,
        _ => false,
    }
}

fn is_syncx_resource_c(name: &str) -> bool {
    matches!(
        name,
        "MutexGuard"
            | "OnceTicket"
            | "PoolInitTicket"
            | "Lease"
            | "SfLeader"
            | "EgWorker"
            | "OneshotTx"
            | "OneshotRx"
    )
}

fn syncx_enum_variants_c(name: &str, args: &[Ty]) -> Vec<(String, Vec<Ty>)> {
    match name {
        "OnceAcquire" if args.len() == 1 => {
            let t = args[0].clone();
            let ticket = Ty::Syncx("OnceTicket".to_string(), vec![t.clone()]);
            vec![("Ready".to_string(), vec![t]), ("Init".to_string(), vec![ticket])]
        }
        "PoolAcquire" if args.len() == 1 => {
            let t = args[0].clone();
            let lease = Ty::Syncx("Lease".to_string(), vec![t.clone()]);
            let ticket = Ty::Syncx("PoolInitTicket".to_string(), vec![t]);
            vec![("Hit".to_string(), vec![lease]), ("Init".to_string(), vec![ticket])]
        }
        "SfOutcome" if args.len() == 2 => {
            let v = args[0].clone();
            let e = args[1].clone();
            let leader = Ty::Syncx("SfLeader".to_string(), vec![v.clone(), e.clone()]);
            let res = Ty::Res(Box::new(e), Box::new(v));
            vec![("Lead".to_string(), vec![leader]), ("Shared".to_string(), vec![res, Ty::Int(IntTy::Int)])]
        }
        _ => Vec::new(),
    }
}

impl Default for Ty {
    fn default() -> Ty {
        Ty::Unit
    }
}

type R<T> = Result<T, String>;

fn unsup<T>(feature: &str, line: usize) -> R<T> {
    Err(format!("cgen: unsupported: {} at line {}", feature, line))
}

/// A struct or an enum. The fields of a struct are in declaration order, which is the order display and
/// `==` use (DECISIONS.md 22.1).
/// The host resource types (R-IO-5): built in, with a descriptor and a serial.
const HOST_RESOURCES: &[&str] = &["File", "Conn", "Listener"];

/// The `unw_list` index of a host resource: it has no on_unwind function, so the runtime closes its descriptor.
const HOST_UNWIND: usize = usize::MAX;
const SYNCX_UNWIND: usize = usize::MAX - 1;

struct TypeInfo {
    is_enum: bool,
    fields: Vec<(String, Ty)>,
    variants: Vec<(String, Vec<Ty>)>,
    /// A resource type (R-OWN-7): its values carry a serial (`f_rt_serial`), and `close` returns a `closes` error.
    resource: bool,
    closes: Option<String>,
}

struct FnInfo<'a> {
    def: &'a FnDef,
    params: Vec<Ty>,
    ret: Ty,
    sm: bool,
    /// On a call cycle and not a state machine: plain recursion on the C stack, with a stack check on entry (103.60).
    rec: bool,
    /// A small plain accessor over Bytes builtins: its definition is `inline` + `always_inline` so a caller in the same C unit
    /// folds it, constant widths and all (lane 115, B-620). The prototype keeps external linkage.
    inl: bool,
    /// Lane 070: a state machine (`main` or an `on_unwind` function) with no suspend point of its own: its body is a plain C
    /// function (`<name>__body`) and `<name>_step` is a trivial wrapper that calls it once and returns `RT_RET`. Callers still
    /// see a state machine (frame, `_new`, `_step`); `sm` stays true. `qualifies_wrap` states the rule.
    wrap: bool,
    /// The function is the on_unwind function of a resource type (a wrapped one must own nothing, see `gen_fn`).
    unwinder: bool,
}

/// What the classification needs from a function body.
#[derive(Default)]
struct Scan {
    calls: Vec<String>,
    base: bool,
    spawns: Vec<String>,
    loops: bool,
}

/// An open `with` block (R-OWN-12): the place of its resource (open while `f_rt_serial` is not 0), the resource type, the
/// `convert` of its close error, and the counts of `tries` and `loops` open at the `with` (a close error leaves to the
/// innermost of those `try` blocks, as a `?` written there does; a `break` leaves the `with` blocks of its own loop).
#[derive(Clone)]
struct CWith {
    place: String,
    res: String,
    conv: Option<String>,
    tries: usize,
    loops: usize,
}

/// The C of the `close()` test hooks (interp.rs `close_hooks`), decided when the C is emitted: nothing in a normal build.
/// `r` is the close's `Result` temporary.
const RT_SYNCX_C: &str = r#"
#ifndef RT_SYNCX_DEFINED
#define RT_SYNCX_DEFINED
static inline int64_t rt_next_serial(void) { return ++rt_serial_ctr; }
typedef struct rt_syncx_res { int64_t handle; int32_t kind; int32_t _pad; int64_t f_rt_serial; } rt_syncx_res;
typedef struct rt_syncx_pair { int64_t f_0; int64_t f_1; } rt_syncx_pair;
typedef struct rt_syncx_oneshot_pair { rt_syncx_res f_0; rt_syncx_res f_1; } rt_syncx_oneshot_pair;
enum {
    RT_SYNCX_K_MUTEX_GUARD = 1,
    RT_SYNCX_K_ONCE_TICKET = 2,
    RT_SYNCX_K_POOL_TICKET = 3,
    RT_SYNCX_K_LEASE = 4,
    RT_SYNCX_K_SF_LEADER = 5,
    RT_SYNCX_K_EG_WORKER = 6,
    RT_SYNCX_K_ONESHOT_TX = 7,
    RT_SYNCX_K_ONESHOT_RX = 8
};
#ifdef RT_HAS_SYNCX_CLEANUP
static void rt_syncx_tables_release(void);
#define RT_SYNCX_REG_CLEANUP() (rt_syncx_cleanup_fn = rt_syncx_tables_release)
#else
#define RT_SYNCX_REG_CLEANUP() ((void)0)
#endif

static inline void rt_syncx_notify(int cslot) {
    if (cslot < 0) return;
    rt_chan* c = rt_chans[cslot];
    if (c == &rt_dead_chan) return;
    int need = 0;
    for (int t = c->rw_head; t >= 0; t = rt_tasks[t]->wnext) need++;
    for (rt_sel_node* n = c->sel_rw.head; n != NULL; n = n->next) need++;
    if (need < 1) need = 1;
    if (c->cap < (int64_t)need) c->cap = (int64_t)need;
    while ((int)c->count < need) {
        int64_t z = 0;
        rt_chan_push(c, &z);
    }
    if (c->sel_rw.head != NULL) rt_sel_wake_list(&c->sel_rw, 1);
}

static inline int rt_syncx_wait_chan_slot(int* slot_ptr, int cap) {
    if (*slot_ptr < 0) {
        *slot_ptr = rt_chan_new(cap, 1, sizeof(int64_t), 4, NULL);
        rt_chan_hold(*slot_ptr);
        RT_SYNCX_REG_CLEANUP();
    }
    return *slot_ptr + 1;
}

static inline void rt_syncx_release_chan_slot(int* slot_ptr) {
    int wc = *slot_ptr;
    *slot_ptr = -1;
    if (wc >= 0 && rt_chans != NULL && rt_chans[wc] != &rt_dead_chan) {
        rt_chan_release(wc);
    }
}

typedef struct rt_syncx_mutex { void* val; size_t vsz; int present; int wait_chan; } rt_syncx_mutex;
typedef struct rt_syncx_guard { int64_t mutex_id; void* val; size_t vsz; int released; int next_free; } rt_syncx_guard;
static rt_syncx_mutex* rt_syncx_mutexes = NULL;
static int rt_syncx_n_mutexes = 0, rt_syncx_c_mutexes = 0;
static rt_syncx_guard* rt_syncx_guards = NULL;
static int rt_syncx_n_guards = 0, rt_syncx_c_guards = 0;
static int rt_syncx_guard_free_head = -1;

static inline int64_t rt_syncx_vault_new(const void* v, size_t sz) {
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_mutexes == rt_syncx_c_mutexes) {
        int nc = rt_syncx_c_mutexes ? rt_syncx_c_mutexes * 2 : 16;
        rt_syncx_mutex* p = (rt_syncx_mutex*)rt_alloc(sizeof(rt_syncx_mutex) * (size_t)nc);
        if (rt_syncx_mutexes) { memcpy(p, rt_syncx_mutexes, sizeof(rt_syncx_mutex) * (size_t)rt_syncx_n_mutexes); rt_free_block(rt_syncx_mutexes); }
        rt_syncx_mutexes = p; rt_syncx_c_mutexes = nc;
    }
    int64_t id = rt_syncx_n_mutexes++;
    rt_syncx_mutex* m = &rt_syncx_mutexes[id];
    m->vsz = sz ? sz : 1;
    m->val = rt_alloc(m->vsz);
    if (sz) memcpy(m->val, v, sz); else memset(m->val, 0, m->vsz);
    m->present = 1;
    m->wait_chan = -1;
    return id;
}
static inline int rt_syncx_vault_take(int64_t id, void* out) {
    rt_syncx_mutex* m = &rt_syncx_mutexes[id];
    if (!m->present) return 0;
    m->present = 0;
    memcpy(out, m->val, m->vsz);
    return 1;
}
static inline void rt_syncx_vault_put(int64_t id, const void* v) {
    rt_syncx_mutex* m = &rt_syncx_mutexes[id];
    memcpy(m->val, v, m->vsz);
    m->present = 1;
    rt_syncx_notify(m->wait_chan);
}
static inline int rt_syncx_vault_wait_chan(int64_t id) {
    return rt_syncx_wait_chan_slot(&rt_syncx_mutexes[id].wait_chan, 64);
}
static inline rt_syncx_res rt_syncx_guard_make(int64_t mid, const void* v, size_t sz) {
    RT_SYNCX_REG_CLEANUP();
    int64_t gid;
    if (rt_syncx_guard_free_head >= 0) {
        gid = (int64_t)rt_syncx_guard_free_head;
        rt_syncx_guard_free_head = rt_syncx_guards[gid].next_free;
    } else {
        if (rt_syncx_n_guards == rt_syncx_c_guards) {
            int nc = rt_syncx_c_guards ? rt_syncx_c_guards * 2 : 16;
            rt_syncx_guard* p = (rt_syncx_guard*)rt_alloc(sizeof(rt_syncx_guard) * (size_t)nc);
            if (rt_syncx_guards) { memcpy(p, rt_syncx_guards, sizeof(rt_syncx_guard) * (size_t)rt_syncx_n_guards); rt_free_block(rt_syncx_guards); }
            rt_syncx_guards = p; rt_syncx_c_guards = nc;
        }
        gid = rt_syncx_n_guards++;
    }
    rt_syncx_guard* g = &rt_syncx_guards[gid];
    g->mutex_id = mid;
    g->vsz = sz ? sz : 1;
    g->val = rt_alloc(g->vsz);
    if (sz) memcpy(g->val, v, sz); else memset(g->val, 0, g->vsz);
    g->released = 0;
    g->next_free = -1;
    rt_syncx_res r = { gid, RT_SYNCX_K_MUTEX_GUARD, 0, rt_next_serial() };
    return r;
}
static inline void rt_syncx_guard_get(rt_syncx_res g, void* out) {
    rt_syncx_guard* gd = &rt_syncx_guards[g.handle];
    memcpy(out, gd->val, gd->vsz);
}
static inline void rt_syncx_guard_set(rt_syncx_res g, const void* v) {
    rt_syncx_guard* gd = &rt_syncx_guards[g.handle];
    memcpy(gd->val, v, gd->vsz);
}
static inline int rt_syncx_guard_release(rt_syncx_res* g) {
    rt_syncx_guard* gd = &rt_syncx_guards[g->handle];
    g->f_rt_serial = 0;
    if (gd->released) return 0;
    gd->released = 1;
    rt_syncx_vault_put(gd->mutex_id, gd->val);
    if (gd->val != NULL) { rt_free_block(gd->val); gd->val = NULL; }
    gd->next_free = rt_syncx_guard_free_head;
    rt_syncx_guard_free_head = (int)g->handle;
    return 1;
}

typedef struct rt_syncx_watch { void* val; size_t vsz; int64_t seq; int* rx_ids; int n_rx; int c_rx; } rt_syncx_watch;
typedef struct rt_syncx_watch_rx { int64_t wid; int64_t seen_seq; int wait_chan; void* snap_val; } rt_syncx_watch_rx;
static rt_syncx_watch* rt_syncx_watches = NULL;
static int rt_syncx_n_watches = 0, rt_syncx_c_watches = 0;
static rt_syncx_watch_rx* rt_syncx_watch_rxs = NULL;
static int rt_syncx_n_watch_rxs = 0, rt_syncx_c_watch_rxs = 0;

static inline int64_t rt_syncx_watch_add_rx(int64_t wid, int64_t seq, void* snap) {
    if (rt_syncx_n_watch_rxs == rt_syncx_c_watch_rxs) {
        int nc = rt_syncx_c_watch_rxs ? rt_syncx_c_watch_rxs * 2 : 16;
        rt_syncx_watch_rx* p = (rt_syncx_watch_rx*)rt_alloc(sizeof(rt_syncx_watch_rx) * (size_t)nc);
        if (rt_syncx_watch_rxs) { memcpy(p, rt_syncx_watch_rxs, sizeof(rt_syncx_watch_rx) * (size_t)rt_syncx_n_watch_rxs); rt_free_block(rt_syncx_watch_rxs); }
        rt_syncx_watch_rxs = p; rt_syncx_c_watch_rxs = nc;
    }
    int64_t rxid = rt_syncx_n_watch_rxs++;
    rt_syncx_watch_rxs[rxid].wid = wid;
    rt_syncx_watch_rxs[rxid].seen_seq = seq;
    rt_syncx_watch_rxs[rxid].wait_chan = -1;
    rt_syncx_watch_rxs[rxid].snap_val = snap;
    if (!snap) {
        rt_syncx_watch* w = &rt_syncx_watches[wid];
        if (w->n_rx == w->c_rx) {
            int nc = w->c_rx ? w->c_rx * 2 : 8;
            int* np = (int*)rt_alloc(sizeof(int) * (size_t)nc);
            if (w->rx_ids) { memcpy(np, w->rx_ids, sizeof(int) * (size_t)w->n_rx); rt_free_block(w->rx_ids); }
            w->rx_ids = np; w->c_rx = nc;
        }
        w->rx_ids[w->n_rx++] = (int)rxid;
    }
    return rxid;
}
static inline rt_syncx_pair rt_syncx_rcu_new(const void* v, size_t sz) {
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_watches == rt_syncx_c_watches) {
        int nc = rt_syncx_c_watches ? rt_syncx_c_watches * 2 : 16;
        rt_syncx_watch* p = (rt_syncx_watch*)rt_alloc(sizeof(rt_syncx_watch) * (size_t)nc);
        if (rt_syncx_watches) { memcpy(p, rt_syncx_watches, sizeof(rt_syncx_watch) * (size_t)rt_syncx_n_watches); rt_free_block(rt_syncx_watches); }
        rt_syncx_watches = p; rt_syncx_c_watches = nc;
    }
    int64_t wid = rt_syncx_n_watches++;
    rt_syncx_watch* w = &rt_syncx_watches[wid];
    memset(w, 0, sizeof(*w));
    w->vsz = sz ? sz : 1;
    w->val = rt_alloc(w->vsz);
    if (sz) memcpy(w->val, v, sz); else memset(w->val, 0, w->vsz);
    w->seq = 0;
    int64_t rxid = rt_syncx_watch_add_rx(wid, 0, NULL);
    rt_syncx_pair p = { wid, rxid };
    return p;
}
static inline void rt_syncx_rcu_load(int64_t rxid, void* out) {
    rt_syncx_watch_rx* rx = &rt_syncx_watch_rxs[rxid];
    rt_syncx_watch* w = &rt_syncx_watches[rx->wid];
    memcpy(out, rx->snap_val ? rx->snap_val : w->val, w->vsz);
}
static inline int64_t rt_syncx_rcu_snap(int64_t wid) {
    rt_syncx_watch* w = &rt_syncx_watches[wid];
    void* copy = rt_alloc(w->vsz);
    memcpy(copy, w->val, w->vsz);
    return rt_syncx_watch_add_rx(wid, w->seq, copy);
}
static inline int64_t rt_syncx_rcu_snap_rx(int64_t rxid) {
    return rt_syncx_rcu_snap(rt_syncx_watch_rxs[rxid].wid);
}
static inline int64_t rt_syncx_rcu_sub(int64_t wid) {
    return rt_syncx_watch_add_rx(wid, rt_syncx_watches[wid].seq, NULL);
}
static inline int64_t rt_syncx_rcu_publish(int64_t wid, const void* v) {
    rt_syncx_watch* w = &rt_syncx_watches[wid];
    memcpy(w->val, v, w->vsz);
    w->seq++;
    for (int i = 0; i < w->n_rx; i++) rt_syncx_notify(rt_syncx_watch_rxs[w->rx_ids[i]].wait_chan);
    return w->seq;
}
static inline int64_t rt_syncx_rcu_seq(int64_t rxid) { return rt_syncx_watches[rt_syncx_watch_rxs[rxid].wid].seq; }
static inline int64_t rt_syncx_rcu_seen_seq(int64_t rxid) { return rt_syncx_watch_rxs[rxid].seen_seq; }
static inline void rt_syncx_rcu_mark_seen(int64_t rxid, int64_t s) { rt_syncx_watch_rxs[rxid].seen_seq = s; }
static inline int rt_syncx_rcu_wait_chan(int64_t rxid) {
    return rt_syncx_wait_chan_slot(&rt_syncx_watch_rxs[rxid].wait_chan, 64);
}

typedef struct rt_syncx_oneshot { void* val; size_t vsz; int has_val; int closed; int rx_closed; int tx_done; int in_free; int next_free; int wait_chan; } rt_syncx_oneshot;
static rt_syncx_oneshot* rt_syncx_oneshots = NULL;
static int rt_syncx_n_oneshots = 0, rt_syncx_c_oneshots = 0;
static int rt_syncx_oneshot_free_head = -1;

static inline void rt_syncx_oneshot_free_if_done(int64_t id) {
    rt_syncx_oneshot* o = &rt_syncx_oneshots[id];
    if (o->tx_done && o->rx_closed && !o->in_free) {
        o->in_free = 1;
        if (o->val != NULL) { rt_free_block(o->val); o->val = NULL; }
        o->has_val = 0;
        rt_syncx_release_chan_slot(&o->wait_chan);
        o->next_free = rt_syncx_oneshot_free_head;
        rt_syncx_oneshot_free_head = (int)id;
    }
}
static inline rt_syncx_oneshot_pair rt_syncx_oneshot_new(void) {
    RT_SYNCX_REG_CLEANUP();
    int64_t id;
    if (rt_syncx_oneshot_free_head >= 0) {
        id = (int64_t)rt_syncx_oneshot_free_head;
        rt_syncx_oneshot_free_head = rt_syncx_oneshots[id].next_free;
    } else {
        if (rt_syncx_n_oneshots == rt_syncx_c_oneshots) {
            int nc = rt_syncx_c_oneshots ? rt_syncx_c_oneshots * 2 : 16;
            rt_syncx_oneshot* p = (rt_syncx_oneshot*)rt_alloc(sizeof(rt_syncx_oneshot) * (size_t)nc);
            if (rt_syncx_oneshots) { memcpy(p, rt_syncx_oneshots, sizeof(rt_syncx_oneshot) * (size_t)rt_syncx_n_oneshots); rt_free_block(rt_syncx_oneshots); }
            rt_syncx_oneshots = p; rt_syncx_c_oneshots = nc;
        }
        id = rt_syncx_n_oneshots++;
    }
    memset(&rt_syncx_oneshots[id], 0, sizeof(rt_syncx_oneshot));
    rt_syncx_oneshots[id].wait_chan = -1;
    rt_syncx_oneshots[id].next_free = -1;
    rt_syncx_res tx = { id, RT_SYNCX_K_ONESHOT_TX, 0, rt_next_serial() };
    rt_syncx_res rx = { id, RT_SYNCX_K_ONESHOT_RX, 0, rt_next_serial() };
    rt_syncx_oneshot_pair p = { tx, rx };
    return p;
}
static inline int rt_syncx_oneshot_send_id(int64_t id, const void* v, size_t sz) {
    rt_syncx_oneshot* o = &rt_syncx_oneshots[id];
    if (o->has_val || o->closed || o->rx_closed) {
        o->closed = 1;
        o->tx_done = 1;
        rt_syncx_oneshot_free_if_done(id);
        return 0;
    }
    o->vsz = sz ? sz : 1;
    o->val = rt_alloc(o->vsz);
    if (sz) memcpy(o->val, v, sz); else memset(o->val, 0, o->vsz);
    o->has_val = 1;
    o->closed = 1;
    o->tx_done = 1;
    rt_syncx_notify(o->wait_chan);
    return 1;
}
static inline int rt_syncx_oneshot_send(rt_syncx_res* tx, const void* v, size_t sz) {
    tx->f_rt_serial = 0;
    return rt_syncx_oneshot_send_id(tx->handle, v, sz);
}
static inline int rt_syncx_oneshot_abort_id(int64_t id) {
    rt_syncx_oneshot* o = &rt_syncx_oneshots[id];
    if (o->closed) {
        o->tx_done = 1;
        rt_syncx_oneshot_free_if_done(id);
        return 0;
    }
    o->closed = 1;
    o->tx_done = 1;
    rt_syncx_notify(o->wait_chan);
    rt_syncx_oneshot_free_if_done(id);
    return 1;
}
static inline int rt_syncx_oneshot_abort(rt_syncx_res* tx) {
    tx->f_rt_serial = 0;
    return rt_syncx_oneshot_abort_id(tx->handle);
}
static inline int rt_syncx_oneshot_try_recv(rt_syncx_res rx, void* out) {
    rt_syncx_oneshot* o = &rt_syncx_oneshots[rx.handle];
    if (o->has_val) { memcpy(out, o->val, o->vsz); rt_free_block(o->val); o->val = NULL; o->has_val = 0; return 0; }
    return o->closed ? 2 : 1;
}
static inline int rt_syncx_oneshot_wait_chan(rt_syncx_res rx) {
    int c = rt_syncx_wait_chan_slot(&rt_syncx_oneshots[rx.handle].wait_chan, 64);
    if (rt_syncx_oneshots[rx.handle].has_val || rt_syncx_oneshots[rx.handle].closed) rt_syncx_notify(rt_syncx_oneshots[rx.handle].wait_chan);
    return c;
}
static inline void rt_syncx_oneshot_close_rx_id(int64_t id) {
    rt_syncx_oneshot* o = &rt_syncx_oneshots[id];
    o->rx_closed = 1;
    if (o->val != NULL) { rt_free_block(o->val); o->val = NULL; }
    o->has_val = 0;
    rt_syncx_release_chan_slot(&o->wait_chan);
    rt_syncx_oneshot_free_if_done(id);
}
static inline void rt_syncx_oneshot_close_rx(rt_syncx_res* rx) {
    rx->f_rt_serial = 0;
    rt_syncx_oneshot_close_rx_id(rx->handle);
}

typedef struct rt_syncx_once { void* val; size_t vsz; int done; int in_flight; int wait_chan; } rt_syncx_once;
typedef struct rt_syncx_once_tk { int64_t once_id; int resolved; int next_free; } rt_syncx_once_tk;
static rt_syncx_once* rt_syncx_onces = NULL;
static int rt_syncx_n_onces = 0, rt_syncx_c_onces = 0;
static rt_syncx_once_tk* rt_syncx_once_tks = NULL;
static int rt_syncx_n_once_tks = 0, rt_syncx_c_once_tks = 0;
static int rt_syncx_once_tk_free_head = -1;

static inline int64_t rt_syncx_once_new(void) {
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_onces == rt_syncx_c_onces) {
        int nc = rt_syncx_c_onces ? rt_syncx_c_onces * 2 : 16;
        rt_syncx_once* p = (rt_syncx_once*)rt_alloc(sizeof(rt_syncx_once) * (size_t)nc);
        if (rt_syncx_onces) { memcpy(p, rt_syncx_onces, sizeof(rt_syncx_once) * (size_t)rt_syncx_n_onces); rt_free_block(rt_syncx_onces); }
        rt_syncx_onces = p; rt_syncx_c_onces = nc;
    }
    int64_t id = rt_syncx_n_onces++;
    memset(&rt_syncx_onces[id], 0, sizeof(rt_syncx_once));
    rt_syncx_onces[id].wait_chan = -1;
    return id;
}
static inline int rt_syncx_once_get(int64_t id, void* out) {
    rt_syncx_once* o = &rt_syncx_onces[id];
    if (!o->done) return 0;
    memcpy(out, o->val, o->vsz);
    return 1;
}
static inline int rt_syncx_once_start(int64_t id, void* out_val, rt_syncx_res* out_tk) {
    rt_syncx_once* o = &rt_syncx_onces[id];
    if (o->done) { memcpy(out_val, o->val, o->vsz); return 0; }
    if (o->in_flight) return 2;
    o->in_flight = 1;
    int64_t tid;
    if (rt_syncx_once_tk_free_head >= 0) {
        tid = (int64_t)rt_syncx_once_tk_free_head;
        rt_syncx_once_tk_free_head = rt_syncx_once_tks[tid].next_free;
    } else {
        if (rt_syncx_n_once_tks == rt_syncx_c_once_tks) {
            int nc = rt_syncx_c_once_tks ? rt_syncx_c_once_tks * 2 : 16;
            rt_syncx_once_tk* p = (rt_syncx_once_tk*)rt_alloc(sizeof(rt_syncx_once_tk) * (size_t)nc);
            if (rt_syncx_once_tks) { memcpy(p, rt_syncx_once_tks, sizeof(rt_syncx_once_tk) * (size_t)rt_syncx_n_once_tks); rt_free_block(rt_syncx_once_tks); }
            rt_syncx_once_tks = p; rt_syncx_c_once_tks = nc;
        }
        tid = rt_syncx_n_once_tks++;
    }
    rt_syncx_once_tks[tid].once_id = id;
    rt_syncx_once_tks[tid].resolved = 0;
    rt_syncx_once_tks[tid].next_free = -1;
    rt_syncx_res r = { tid, RT_SYNCX_K_ONCE_TICKET, 0, rt_next_serial() };
    *out_tk = r;
    return 1;
}
static inline int rt_syncx_once_wait_chan(int64_t id) {
    int c = rt_syncx_wait_chan_slot(&rt_syncx_onces[id].wait_chan, 64);
    if (rt_syncx_onces[id].done) rt_syncx_notify(rt_syncx_onces[id].wait_chan);
    return c;
}
static inline int rt_syncx_once_commit(rt_syncx_res* tk, const void* v, size_t sz) {
    rt_syncx_once_tk* t = &rt_syncx_once_tks[tk->handle];
    tk->f_rt_serial = 0;
    if (t->resolved) return 0;
    t->resolved = 1;
    rt_syncx_once* o = &rt_syncx_onces[t->once_id];
    int64_t oid = t->once_id;
    t->next_free = rt_syncx_once_tk_free_head;
    rt_syncx_once_tk_free_head = (int)tk->handle;
    (void)oid;
    if (o->done) return 0;
    o->vsz = sz ? sz : 1;
    o->val = rt_alloc(o->vsz);
    if (sz) memcpy(o->val, v, sz); else memset(o->val, 0, o->vsz);
    o->done = 1;
    o->in_flight = 0;
    rt_syncx_notify(o->wait_chan);
    return 1;
}
static inline int rt_syncx_once_abort(rt_syncx_res* tk) {
    rt_syncx_once_tk* t = &rt_syncx_once_tks[tk->handle];
    tk->f_rt_serial = 0;
    if (t->resolved) return 0;
    t->resolved = 1;
    int64_t oid = t->once_id;
    t->next_free = rt_syncx_once_tk_free_head;
    rt_syncx_once_tk_free_head = (int)tk->handle;
    rt_syncx_onces[oid].in_flight = 0;
    rt_syncx_notify(rt_syncx_onces[oid].wait_chan);
    return 1;
}

typedef struct rt_syncx_bcast { void** buf; size_t vsz; int64_t cap; int64_t head; int64_t tail; int closed; int* subs; int n_subs; int c_subs; } rt_syncx_bcast;
typedef struct rt_syncx_bcast_sub_t { int64_t bid; int64_t cursor; int wait_chan; } rt_syncx_bcast_sub_t;
static rt_syncx_bcast* rt_syncx_bcasts = NULL;
static int rt_syncx_n_bcasts = 0, rt_syncx_c_bcasts = 0;
static rt_syncx_bcast_sub_t* rt_syncx_bsubs = NULL;
static int rt_syncx_n_bsubs = 0, rt_syncx_c_bsubs = 0;

static inline int64_t rt_syncx_bcast_alloc_sub(int64_t bid) {
    if (rt_syncx_n_bsubs == rt_syncx_c_bsubs) {
        int nc = rt_syncx_c_bsubs ? rt_syncx_c_bsubs * 2 : 16;
        rt_syncx_bcast_sub_t* p = (rt_syncx_bcast_sub_t*)rt_alloc(sizeof(rt_syncx_bcast_sub_t) * (size_t)nc);
        if (rt_syncx_bsubs) { memcpy(p, rt_syncx_bsubs, sizeof(rt_syncx_bcast_sub_t) * (size_t)rt_syncx_n_bsubs); rt_free_block(rt_syncx_bsubs); }
        rt_syncx_bsubs = p; rt_syncx_c_bsubs = nc;
    }
    int64_t sid = rt_syncx_n_bsubs++;
    rt_syncx_bcast* b = &rt_syncx_bcasts[bid];
    rt_syncx_bsubs[sid].bid = bid;
    rt_syncx_bsubs[sid].cursor = b->tail;
    rt_syncx_bsubs[sid].wait_chan = -1;
    if (b->n_subs == b->c_subs) {
        int nc = b->c_subs ? b->c_subs * 2 : 8;
        int* np = (int*)rt_alloc(sizeof(int) * (size_t)nc);
        if (b->subs) { memcpy(np, b->subs, sizeof(int) * (size_t)b->n_subs); rt_free_block(b->subs); }
        b->subs = np; b->c_subs = nc;
    }
    b->subs[b->n_subs++] = (int)sid;
    return sid;
}
static inline rt_syncx_pair rt_syncx_bcast_new(int64_t cap) {
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_bcasts == rt_syncx_c_bcasts) {
        int nc = rt_syncx_c_bcasts ? rt_syncx_c_bcasts * 2 : 16;
        rt_syncx_bcast* p = (rt_syncx_bcast*)rt_alloc(sizeof(rt_syncx_bcast) * (size_t)nc);
        if (rt_syncx_bcasts) { memcpy(p, rt_syncx_bcasts, sizeof(rt_syncx_bcast) * (size_t)rt_syncx_n_bcasts); rt_free_block(rt_syncx_bcasts); }
        rt_syncx_bcasts = p; rt_syncx_c_bcasts = nc;
    }
    int64_t bid = rt_syncx_n_bcasts++;
    rt_syncx_bcast* b = &rt_syncx_bcasts[bid];
    memset(b, 0, sizeof(*b));
    b->cap = cap > 0 ? cap : 1;
    b->buf = (void**)rt_alloc(sizeof(void*) * (size_t)b->cap);
    memset(b->buf, 0, sizeof(void*) * (size_t)b->cap);
    int64_t sid = rt_syncx_bcast_alloc_sub(bid);
    rt_syncx_pair p = { bid, sid };
    return p;
}
static inline int64_t rt_syncx_bcast_sub(int64_t bid) { return rt_syncx_bcast_alloc_sub(bid); }
static inline int64_t rt_syncx_bcast_send(int64_t bid, const void* v, size_t sz) {
    rt_syncx_bcast* b = &rt_syncx_bcasts[bid];
    if (b->closed) return 0;
    b->vsz = sz ? sz : 1;
    void* copy = rt_alloc(b->vsz);
    if (sz) memcpy(copy, v, sz); else memset(copy, 0, b->vsz);
    if (b->tail - b->head >= b->cap && b->buf[b->tail % b->cap] != NULL) {
        rt_free_block(b->buf[b->tail % b->cap]);
    }
    b->buf[b->tail % b->cap] = copy;
    b->tail++;
    if (b->tail - b->head > b->cap) b->head = b->tail - b->cap;
    for (int i = 0; i < b->n_subs; i++) rt_syncx_notify(rt_syncx_bsubs[b->subs[i]].wait_chan);
    return (int64_t)b->n_subs;
}
static inline void rt_syncx_bcast_close(int64_t bid) {
    rt_syncx_bcast* b = &rt_syncx_bcasts[bid];
    b->closed = 1;
    for (int i = 0; i < b->n_subs; i++) rt_syncx_notify(rt_syncx_bsubs[b->subs[i]].wait_chan);
}
static inline int rt_syncx_bcast_try_recv(int64_t sid, void* out, int64_t* missed_out) {
    rt_syncx_bcast_sub_t* s = &rt_syncx_bsubs[sid];
    rt_syncx_bcast* b = &rt_syncx_bcasts[s->bid];
    if (s->cursor < b->head) {
        *missed_out = b->head - s->cursor;
        s->cursor = b->head;
        return 3;
    }
    if (s->cursor < b->tail) {
        memcpy(out, b->buf[s->cursor % b->cap], b->vsz);
        s->cursor++;
        return 0;
    }
    return b->closed ? 2 : 1;
}
static inline int rt_syncx_bcast_wait_chan(int64_t sid) {
    rt_syncx_bcast_sub_t* s = &rt_syncx_bsubs[sid];
    rt_syncx_bcast* b = &rt_syncx_bcasts[s->bid];
    int c = rt_syncx_wait_chan_slot(&s->wait_chan, 64);
    if (s->cursor < b->tail || b->closed) rt_syncx_notify(s->wait_chan);
    return c;
}

typedef struct rt_syncx_pool { void** idle; int n_idle; int cap; int in_use; int wait_chan; int clean_on_unwind; size_t vsz; } rt_syncx_pool;
typedef struct rt_syncx_pool_tk { int64_t pool_id; int resolved; int next_free; } rt_syncx_pool_tk;
typedef struct rt_syncx_lease { int64_t pool_id; void* val; size_t vsz; int closed; int next_free; } rt_syncx_lease;
static rt_syncx_pool* rt_syncx_pools = NULL;
static int rt_syncx_n_pools = 0, rt_syncx_c_pools = 0;
static rt_syncx_pool_tk* rt_syncx_ptks = NULL;
static int rt_syncx_n_ptks = 0, rt_syncx_c_ptks = 0;
static int rt_syncx_ptk_free_head = -1;
static rt_syncx_lease* rt_syncx_leases = NULL;
static int rt_syncx_n_leases = 0, rt_syncx_c_leases = 0;
static int rt_syncx_lease_free_head = -1;

static inline int64_t rt_syncx_pool_new(int64_t cap, int64_t idle_ttl_ms, int clean_on_unwind) {
    (void)idle_ttl_ms;
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_pools == rt_syncx_c_pools) {
        int nc = rt_syncx_c_pools ? rt_syncx_c_pools * 2 : 16;
        rt_syncx_pool* p = (rt_syncx_pool*)rt_alloc(sizeof(rt_syncx_pool) * (size_t)nc);
        if (rt_syncx_pools) { memcpy(p, rt_syncx_pools, sizeof(rt_syncx_pool) * (size_t)rt_syncx_n_pools); rt_free_block(rt_syncx_pools); }
        rt_syncx_pools = p; rt_syncx_c_pools = nc;
    }
    int64_t id = rt_syncx_n_pools++;
    rt_syncx_pool* pl = &rt_syncx_pools[id];
    memset(pl, 0, sizeof(*pl));
    pl->cap = (int)(cap > 0 ? cap : 1);
    pl->idle = (void**)rt_alloc(sizeof(void*) * (size_t)pl->cap);
    pl->wait_chan = -1;
    pl->clean_on_unwind = clean_on_unwind ? 1 : 0;
    return id;
}
static inline rt_syncx_res rt_syncx_lease_alloc(int64_t pid, void* v, size_t sz) {
    RT_SYNCX_REG_CLEANUP();
    int64_t lid;
    if (rt_syncx_lease_free_head >= 0) {
        lid = (int64_t)rt_syncx_lease_free_head;
        rt_syncx_lease_free_head = rt_syncx_leases[lid].next_free;
    } else {
        if (rt_syncx_n_leases == rt_syncx_c_leases) {
            int nc = rt_syncx_c_leases ? rt_syncx_c_leases * 2 : 16;
            rt_syncx_lease* p = (rt_syncx_lease*)rt_alloc(sizeof(rt_syncx_lease) * (size_t)nc);
            if (rt_syncx_leases) { memcpy(p, rt_syncx_leases, sizeof(rt_syncx_lease) * (size_t)rt_syncx_n_leases); rt_free_block(rt_syncx_leases); }
            rt_syncx_leases = p; rt_syncx_c_leases = nc;
        }
        lid = rt_syncx_n_leases++;
    }
    rt_syncx_leases[lid].pool_id = pid;
    rt_syncx_leases[lid].val = v;
    rt_syncx_leases[lid].vsz = sz ? sz : 1;
    rt_syncx_leases[lid].closed = 0;
    rt_syncx_leases[lid].next_free = -1;
    rt_syncx_res r = { lid, RT_SYNCX_K_LEASE, 0, rt_next_serial() };
    return r;
}
static inline int rt_syncx_pool_acquire(int64_t pid, rt_syncx_res* out_lease, rt_syncx_res* out_tk) {
    rt_syncx_pool* pl = &rt_syncx_pools[pid];
    if (pl->n_idle > 0) {
        void* v = pl->idle[--pl->n_idle];
        pl->in_use++;
        *out_lease = rt_syncx_lease_alloc(pid, v, pl->vsz);
        return 0;
    }
    if (pl->in_use < pl->cap) {
        pl->in_use++;
        int64_t tid;
        if (rt_syncx_ptk_free_head >= 0) {
            tid = (int64_t)rt_syncx_ptk_free_head;
            rt_syncx_ptk_free_head = rt_syncx_ptks[tid].next_free;
        } else {
            if (rt_syncx_n_ptks == rt_syncx_c_ptks) {
                int nc = rt_syncx_c_ptks ? rt_syncx_c_ptks * 2 : 16;
                rt_syncx_pool_tk* p = (rt_syncx_pool_tk*)rt_alloc(sizeof(rt_syncx_pool_tk) * (size_t)nc);
                if (rt_syncx_ptks) { memcpy(p, rt_syncx_ptks, sizeof(rt_syncx_pool_tk) * (size_t)rt_syncx_n_ptks); rt_free_block(rt_syncx_ptks); }
                rt_syncx_ptks = p; rt_syncx_c_ptks = nc;
            }
            tid = rt_syncx_n_ptks++;
        }
        rt_syncx_ptks[tid].pool_id = pid;
        rt_syncx_ptks[tid].resolved = 0;
        rt_syncx_ptks[tid].next_free = -1;
        rt_syncx_res r = { tid, RT_SYNCX_K_POOL_TICKET, 0, rt_next_serial() };
        *out_tk = r;
        return 1;
    }
    return 2;
}
static inline int rt_syncx_pool_wait_chan(int64_t pid) {
    return rt_syncx_wait_chan_slot(&rt_syncx_pools[pid].wait_chan, 64);
}
static inline int rt_syncx_pool_commit(rt_syncx_res* tk, const void* v, size_t sz, rt_syncx_res* out_lease) {
    rt_syncx_pool_tk* t = &rt_syncx_ptks[tk->handle];
    tk->f_rt_serial = 0;
    if (t->resolved) return 0;
    t->resolved = 1;
    int64_t pid = t->pool_id;
    t->next_free = rt_syncx_ptk_free_head;
    rt_syncx_ptk_free_head = (int)tk->handle;
    rt_syncx_pool* pl = &rt_syncx_pools[pid];
    pl->vsz = sz ? sz : 1;
    void* copy = rt_alloc(pl->vsz);
    if (sz) memcpy(copy, v, sz); else memset(copy, 0, pl->vsz);
    *out_lease = rt_syncx_lease_alloc(pid, copy, pl->vsz);
    return 1;
}
static inline void rt_syncx_pool_abort(rt_syncx_res* tk) {
    rt_syncx_pool_tk* t = &rt_syncx_ptks[tk->handle];
    tk->f_rt_serial = 0;
    if (t->resolved) return;
    t->resolved = 1;
    int64_t pid = t->pool_id;
    t->next_free = rt_syncx_ptk_free_head;
    rt_syncx_ptk_free_head = (int)tk->handle;
    rt_syncx_pool* pl = &rt_syncx_pools[pid];
    if (pl->in_use > 0) pl->in_use--;
    rt_syncx_notify(pl->wait_chan);
}
static inline void rt_syncx_lease_get(rt_syncx_res l, void* out) {
    rt_syncx_lease* le = &rt_syncx_leases[l.handle];
    memcpy(out, le->val, le->vsz);
}
static inline int rt_syncx_lease_return(rt_syncx_res* l) {
    rt_syncx_lease* le = &rt_syncx_leases[l->handle];
    l->f_rt_serial = 0;
    if (le->closed) return 0;
    le->closed = 1;
    rt_syncx_pool* pl = &rt_syncx_pools[le->pool_id];
    if (pl->in_use > 0) pl->in_use--;
    if (pl->n_idle < pl->cap) {
        pl->idle[pl->n_idle++] = le->val;
    } else if (le->val != NULL) {
        rt_free_block(le->val);
    }
    le->val = NULL;
    le->next_free = rt_syncx_lease_free_head;
    rt_syncx_lease_free_head = (int)l->handle;
    rt_syncx_notify(pl->wait_chan);
    return 1;
}
static inline int rt_syncx_lease_evict(rt_syncx_res* l) {
    rt_syncx_lease* le = &rt_syncx_leases[l->handle];
    l->f_rt_serial = 0;
    if (le->closed) return 0;
    le->closed = 1;
    rt_syncx_pool* pl = &rt_syncx_pools[le->pool_id];
    if (pl->in_use > 0) pl->in_use--;
    if (le->val != NULL) { rt_free_block(le->val); le->val = NULL; }
    le->next_free = rt_syncx_lease_free_head;
    rt_syncx_lease_free_head = (int)l->handle;
    rt_syncx_notify(pl->wait_chan);
    return 1;
}

typedef struct rt_syncx_sf_key { int is_bytes; int64_t k_int; rt_bytes k_bytes; int64_t* waiters; int n_w; int c_w; int in_map; int resolved; } rt_syncx_sf_key;
typedef struct rt_syncx_sf { rt_syncx_sf_key* keys; int n_keys; int c_keys; int max_flights; int active_flights; } rt_syncx_sf;
typedef struct rt_syncx_sf_leader { int64_t sf_id; int key_idx; int resolved; int next_free; } rt_syncx_sf_leader;
static rt_syncx_sf* rt_syncx_sfs = NULL;
static int rt_syncx_n_sfs = 0, rt_syncx_c_sfs = 0;
static rt_syncx_sf_leader* rt_syncx_sf_leaders = NULL;
static int rt_syncx_n_sfl = 0, rt_syncx_c_sfl = 0;
static int rt_syncx_sfl_free_head = -1;

static inline int64_t rt_syncx_sf_new(int64_t max_flights) {
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_sfs == rt_syncx_c_sfs) {
        int nc = rt_syncx_c_sfs ? rt_syncx_c_sfs * 2 : 16;
        rt_syncx_sf* p = (rt_syncx_sf*)rt_alloc(sizeof(rt_syncx_sf) * (size_t)nc);
        if (rt_syncx_sfs) { memcpy(p, rt_syncx_sfs, sizeof(rt_syncx_sf) * (size_t)rt_syncx_n_sfs); rt_free_block(rt_syncx_sfs); }
        rt_syncx_sfs = p; rt_syncx_c_sfs = nc;
    }
    int64_t id = rt_syncx_n_sfs++;
    memset(&rt_syncx_sfs[id], 0, sizeof(rt_syncx_sf));
    rt_syncx_sfs[id].max_flights = (max_flights < 0) ? 0 : (max_flights > 2147483647 ? 2147483647 : (int)max_flights);
    return id;
}
static inline int rt_syncx_sf_find(rt_syncx_sf* sf, int is_bytes, int64_t ki, rt_bytes kb) {
    for (int i = 0; i < sf->n_keys; i++) {
        rt_syncx_sf_key* k = &sf->keys[i];
        if (!k->in_map || k->is_bytes != is_bytes) continue;
        if (!is_bytes && k->k_int == ki) return i;
        if (is_bytes && k->k_bytes.n == kb.n && (kb.n == 0 || memcmp(k->k_bytes.p, kb.p, (size_t)kb.n) == 0)) return i;
    }
    return -1;
}
static inline int rt_syncx_sf_enter(int64_t sf_id, int is_bytes, int64_t ki, rt_bytes kb, rt_syncx_res* wtx, rt_syncx_res* out_l) {
    wtx->f_rt_serial = 0;
    int64_t wtx_id = wtx->handle;
    rt_syncx_sf* sf = &rt_syncx_sfs[sf_id];
    int idx = rt_syncx_sf_find(sf, is_bytes, ki, kb);
    if (idx >= 0) {
        rt_syncx_sf_key* k = &sf->keys[idx];
        if (k->n_w == k->c_w) {
            int nc = k->c_w ? k->c_w * 2 : 8;
            int64_t* np = (int64_t*)rt_alloc(sizeof(int64_t) * (size_t)nc);
            if (k->waiters) { memcpy(np, k->waiters, sizeof(int64_t) * (size_t)k->n_w); rt_free_block(k->waiters); }
            k->waiters = np; k->c_w = nc;
        }
        k->waiters[k->n_w++] = wtx_id;
        return 1;
    }
    if (sf->active_flights >= sf->max_flights) {
        rt_syncx_oneshot_abort_id(wtx_id);
        return 2;
    }
    idx = -1;
    for (int i = 0; i < sf->n_keys; i++) {
        if (!sf->keys[i].in_map && sf->keys[i].resolved) { idx = i; break; }
    }
    if (idx < 0) {
        if (sf->n_keys == sf->c_keys) {
            int nc = sf->c_keys ? sf->c_keys * 2 : 8;
            rt_syncx_sf_key* np = (rt_syncx_sf_key*)rt_alloc(sizeof(rt_syncx_sf_key) * (size_t)nc);
            if (sf->keys) { memcpy(np, sf->keys, sizeof(rt_syncx_sf_key) * (size_t)sf->n_keys); rt_free_block(sf->keys); }
            sf->keys = np; sf->c_keys = nc;
        }
        idx = sf->n_keys++;
    }
    rt_syncx_sf_key* k = &sf->keys[idx];
    memset(k, 0, sizeof(*k));
    k->in_map = 1;
    k->resolved = 0;
    k->is_bytes = is_bytes;
    k->k_int = ki;
    if (is_bytes && kb.n > 0) {
        uint8_t* cp = (uint8_t*)rt_alloc((size_t)kb.n);
        memcpy(cp, kb.p, (size_t)kb.n);
        k->k_bytes.p = cp; k->k_bytes.n = kb.n;
    } else {
        k->k_bytes = kb;
    }
    k->waiters = (int64_t*)rt_alloc(sizeof(int64_t) * 8);
    k->c_w = 8;
    k->n_w = 1;
    k->waiters[0] = wtx_id;
    sf->active_flights++;
    int64_t lid;
    if (rt_syncx_sfl_free_head >= 0) {
        lid = (int64_t)rt_syncx_sfl_free_head;
        rt_syncx_sfl_free_head = rt_syncx_sf_leaders[lid].next_free;
    } else {
        if (rt_syncx_n_sfl == rt_syncx_c_sfl) {
            int nc = rt_syncx_c_sfl ? rt_syncx_c_sfl * 2 : 16;
            rt_syncx_sf_leader* np = (rt_syncx_sf_leader*)rt_alloc(sizeof(rt_syncx_sf_leader) * (size_t)nc);
            if (rt_syncx_sf_leaders) { memcpy(np, rt_syncx_sf_leaders, sizeof(rt_syncx_sf_leader) * (size_t)rt_syncx_n_sfl); rt_free_block(rt_syncx_sf_leaders); }
            rt_syncx_sf_leaders = np; rt_syncx_c_sfl = nc;
        }
        lid = rt_syncx_n_sfl++;
    }
    rt_syncx_sf_leaders[lid].sf_id = sf_id;
    rt_syncx_sf_leaders[lid].key_idx = idx;
    rt_syncx_sf_leaders[lid].resolved = 0;
    rt_syncx_sf_leaders[lid].next_free = -1;
    rt_syncx_res r = { lid, RT_SYNCX_K_SF_LEADER, 0, rt_next_serial() };
    *out_l = r;
    return 0;
}
static inline int64_t rt_syncx_sf_finish(rt_syncx_res* l, const void* shared_outcome, size_t outcome_sz, size_t count_off) {
    rt_syncx_sf_leader* ld = &rt_syncx_sf_leaders[l->handle];
    l->f_rt_serial = 0;
    if (ld->resolved) return -1;
    ld->resolved = 1;
    rt_syncx_sf* sf = &rt_syncx_sfs[ld->sf_id];
    rt_syncx_sf_key* k = &sf->keys[ld->key_idx];
    ld->next_free = rt_syncx_sfl_free_head;
    rt_syncx_sfl_free_head = (int)l->handle;
    if (k->resolved) return 0;
    k->resolved = 1;
    k->in_map = 0;
    if (sf->active_flights > 0) sf->active_flights--;
    int64_t cnt = (int64_t)k->n_w;
    void* buf = rt_alloc(outcome_sz ? outcome_sz : 1);
    if (outcome_sz) memcpy(buf, shared_outcome, outcome_sz);
    *(int64_t*)((char*)buf + count_off) = cnt;
    for (int i = 0; i < k->n_w; i++) rt_syncx_oneshot_send_id(k->waiters[i], buf, outcome_sz);
    rt_free_block(buf);
    if (k->is_bytes && k->k_bytes.n > 0 && k->k_bytes.p != NULL) { rt_free_block((void*)k->k_bytes.p); k->k_bytes.p = NULL; k->k_bytes.n = 0; }
    if (k->waiters != NULL) { rt_free_block(k->waiters); k->waiters = NULL; k->n_w = 0; k->c_w = 0; }
    return cnt;
}
static inline int rt_syncx_sf_forget(int64_t sf_id, int is_bytes, int64_t ki, rt_bytes kb) {
    rt_syncx_sf* sf = &rt_syncx_sfs[sf_id];
    int idx = rt_syncx_sf_find(sf, is_bytes, ki, kb);
    if (idx < 0) return 0;
    rt_syncx_sf_key* k = &sf->keys[idx];
    k->in_map = 0;
    if (k->is_bytes && k->k_bytes.n > 0 && k->k_bytes.p != NULL) { rt_free_block((void*)k->k_bytes.p); k->k_bytes.p = NULL; k->k_bytes.n = 0; }
    return 1;
}

typedef struct rt_syncx_eg { void* ctx; size_t ctx_sz; int64_t cancel_h; int limit; int active; int sem_chan; int wait_chan; void* first_err; size_t err_sz; } rt_syncx_eg;
typedef struct rt_syncx_eg_worker { int64_t eg_id; int resolved; int next_free; } rt_syncx_eg_worker;
static rt_syncx_eg* rt_syncx_egs = NULL;
static int rt_syncx_n_egs = 0, rt_syncx_c_egs = 0;
static rt_syncx_eg_worker* rt_syncx_egw = NULL;
static int rt_syncx_n_egw = 0, rt_syncx_c_egw = 0;
static int rt_syncx_egw_free_head = -1;

static inline int64_t rt_syncx_eg_new(const void* ctx, size_t ctx_sz, int64_t parent_ch, size_t ch_off, int64_t lim) {
    RT_SYNCX_REG_CLEANUP();
    if (rt_syncx_n_egs == rt_syncx_c_egs) {
        int nc = rt_syncx_c_egs ? rt_syncx_c_egs * 2 : 16;
        rt_syncx_eg* p = (rt_syncx_eg*)rt_alloc(sizeof(rt_syncx_eg) * (size_t)nc);
        if (rt_syncx_egs) { memcpy(p, rt_syncx_egs, sizeof(rt_syncx_eg) * (size_t)rt_syncx_n_egs); rt_free_block(rt_syncx_egs); }
        rt_syncx_egs = p; rt_syncx_c_egs = nc;
    }
    int64_t id = rt_syncx_n_egs++;
    rt_syncx_eg* g = &rt_syncx_egs[id];
    memset(g, 0, sizeof(*g));
    g->ctx_sz = ctx_sz ? ctx_sz : 1;
    g->ctx = rt_alloc(g->ctx_sz);
    if (ctx_sz) memcpy(g->ctx, ctx, ctx_sz);
    int64_t child_ch = rt_cancel_new(parent_ch);
    g->cancel_h = child_ch;
    if (ctx_sz >= ch_off + sizeof(int64_t)) {
        *(int64_t*)((char*)g->ctx + ch_off) = child_ch;
    }
    g->limit = (lim <= 0 || lim > 2147483647) ? 2147483647 : (int)lim;
    g->sem_chan = -1;
    g->wait_chan = -1;
    return id;
}
static inline void rt_syncx_eg_ctx(int64_t id, void* out_ctx) {
    rt_syncx_eg* g = &rt_syncx_egs[id];
    memcpy(out_ctx, g->ctx, g->ctx_sz);
}
static inline int rt_syncx_eg_checkout(int64_t id, rt_syncx_res* out_w) {
    rt_syncx_eg* g = &rt_syncx_egs[id];
    if (g->active >= g->limit) return 0;
    g->active++;
    int64_t wid;
    if (rt_syncx_egw_free_head >= 0) {
        wid = (int64_t)rt_syncx_egw_free_head;
        rt_syncx_egw_free_head = rt_syncx_egw[wid].next_free;
    } else {
        if (rt_syncx_n_egw == rt_syncx_c_egw) {
            int nc = rt_syncx_c_egw ? rt_syncx_c_egw * 2 : 16;
            rt_syncx_eg_worker* p = (rt_syncx_eg_worker*)rt_alloc(sizeof(rt_syncx_eg_worker) * (size_t)nc);
            if (rt_syncx_egw) { memcpy(p, rt_syncx_egw, sizeof(rt_syncx_eg_worker) * (size_t)rt_syncx_n_egw); rt_free_block(rt_syncx_egw); }
            rt_syncx_egw = p; rt_syncx_c_egw = nc;
        }
        wid = rt_syncx_n_egw++;
    }
    rt_syncx_egw[wid].eg_id = id;
    rt_syncx_egw[wid].resolved = 0;
    rt_syncx_egw[wid].next_free = -1;
    rt_syncx_res r = { wid, RT_SYNCX_K_EG_WORKER, 0, rt_next_serial() };
    *out_w = r;
    return 1;
}
static inline int rt_syncx_eg_sem_chan(int64_t id) { return rt_syncx_wait_chan_slot(&rt_syncx_egs[id].sem_chan, 64); }
static inline int rt_syncx_eg_wait_chan(int64_t id) {
    int c = rt_syncx_wait_chan_slot(&rt_syncx_egs[id].wait_chan, 64);
    if (rt_syncx_egs[id].active == 0) rt_syncx_notify(rt_syncx_egs[id].wait_chan);
    return c;
}
static inline void rt_syncx_eg_ok(rt_syncx_res* w) {
    rt_syncx_eg_worker* wk = &rt_syncx_egw[w->handle];
    w->f_rt_serial = 0;
    if (wk->resolved) return;
    wk->resolved = 1;
    int64_t gid = wk->eg_id;
    wk->next_free = rt_syncx_egw_free_head;
    rt_syncx_egw_free_head = (int)w->handle;
    rt_syncx_eg* g = &rt_syncx_egs[gid];
    if (g->active > 0) g->active--;
    rt_syncx_notify(g->sem_chan);
    if (g->active == 0) rt_syncx_notify(g->wait_chan);
}
static inline void rt_syncx_eg_fail(rt_syncx_res* w, const void* err, size_t err_sz) {
    rt_syncx_eg_worker* wk = &rt_syncx_egw[w->handle];
    w->f_rt_serial = 0;
    if (wk->resolved) return;
    wk->resolved = 1;
    int64_t gid = wk->eg_id;
    wk->next_free = rt_syncx_egw_free_head;
    rt_syncx_egw_free_head = (int)w->handle;
    rt_syncx_eg* g = &rt_syncx_egs[gid];
    if (!g->first_err) {
        g->err_sz = err_sz ? err_sz : 1;
        g->first_err = rt_alloc(g->err_sz);
        if (err_sz) memcpy(g->first_err, err, err_sz); else memset(g->first_err, 0, g->err_sz);
        if (g->cancel_h > 0) rt_cancel_fire(g->cancel_h);
    }
    if (g->active > 0) g->active--;
    rt_syncx_notify(g->sem_chan);
    if (g->active == 0) rt_syncx_notify(g->wait_chan);
}
static inline int rt_syncx_eg_wait(int64_t id, void* out_err) {
    rt_syncx_eg* g = &rt_syncx_egs[id];
    if (g->first_err) { memcpy(out_err, g->first_err, g->err_sz); return 1; }
    return 0;
}

static inline void rt_syncx_close_res(int64_t h, int32_t kind) {
    rt_syncx_res tmp = { h, kind, 0, 0 };
    if (kind == RT_SYNCX_K_MUTEX_GUARD) {
        rt_syncx_guard* gd = &rt_syncx_guards[h];
        if (!gd->released) {
            gd->released = 1;
            rt_syncx_vault_put(gd->mutex_id, gd->val);
            if (gd->val != NULL) { rt_free_block(gd->val); gd->val = NULL; }
            gd->next_free = rt_syncx_guard_free_head;
            rt_syncx_guard_free_head = (int)h;
        }
    } else if (kind == RT_SYNCX_K_ONCE_TICKET) {
        rt_syncx_once_abort(&tmp);
    } else if (kind == RT_SYNCX_K_POOL_TICKET) {
        rt_syncx_pool_abort(&tmp);
    } else if (kind == RT_SYNCX_K_LEASE) {
        rt_syncx_lease* le = &rt_syncx_leases[h];
        if (rt_syncx_pools[le->pool_id].clean_on_unwind) {
            rt_syncx_lease_return(&tmp);
        } else {
            rt_syncx_lease_evict(&tmp);
        }
    } else if (kind == RT_SYNCX_K_SF_LEADER) {
        rt_syncx_sf_leader* ld = &rt_syncx_sf_leaders[h];
        if (!ld->resolved) {
            ld->resolved = 1;
            rt_syncx_sf* sf = &rt_syncx_sfs[ld->sf_id];
            rt_syncx_sf_key* k = &sf->keys[ld->key_idx];
            ld->next_free = rt_syncx_sfl_free_head;
            rt_syncx_sfl_free_head = (int)h;
            if (!k->resolved) {
                k->resolved = 1;
                k->in_map = 0;
                if (sf->active_flights > 0) sf->active_flights--;
                for (int i = 0; i < k->n_w; i++) rt_syncx_oneshot_abort_id(k->waiters[i]);
                if (k->is_bytes && k->k_bytes.n > 0 && k->k_bytes.p != NULL) { rt_free_block((void*)k->k_bytes.p); k->k_bytes.p = NULL; k->k_bytes.n = 0; }
                if (k->waiters != NULL) { rt_free_block(k->waiters); k->waiters = NULL; k->n_w = 0; k->c_w = 0; }
            }
        }
    } else if (kind == RT_SYNCX_K_EG_WORKER) {
        rt_syncx_eg_worker* wk = &rt_syncx_egw[h];
        if (!wk->resolved) {
            wk->resolved = 1;
            int64_t gid = wk->eg_id;
            wk->next_free = rt_syncx_egw_free_head;
            rt_syncx_egw_free_head = (int)h;
            rt_syncx_eg* g = &rt_syncx_egs[gid];
            if (!g->first_err && g->cancel_h > 0) rt_cancel_fire(g->cancel_h);
            if (g->active > 0) g->active--;
            rt_syncx_notify(g->sem_chan);
            if (g->active == 0) rt_syncx_notify(g->wait_chan);
        }
    } else if (kind == RT_SYNCX_K_ONESHOT_TX) {
        rt_syncx_oneshot_abort_id(h);
    } else if (kind == RT_SYNCX_K_ONESHOT_RX) {
        rt_syncx_oneshot_close_rx_id(h);
    }
}

#ifdef RT_HAS_SYNCX_CLEANUP
static void rt_syncx_tables_release(void) {
    for (int i = 0; i < rt_syncx_n_mutexes; i++) {
        if (rt_syncx_mutexes[i].val != NULL) rt_free_block(rt_syncx_mutexes[i].val);
        rt_syncx_release_chan_slot(&rt_syncx_mutexes[i].wait_chan);
    }
    if (rt_syncx_mutexes != NULL) rt_free_block(rt_syncx_mutexes);
    rt_syncx_mutexes = NULL; rt_syncx_n_mutexes = 0; rt_syncx_c_mutexes = 0;

    for (int i = 0; i < rt_syncx_n_guards; i++) {
        if (rt_syncx_guards[i].val != NULL) rt_free_block(rt_syncx_guards[i].val);
    }
    if (rt_syncx_guards != NULL) rt_free_block(rt_syncx_guards);
    rt_syncx_guards = NULL; rt_syncx_n_guards = 0; rt_syncx_c_guards = 0; rt_syncx_guard_free_head = -1;

    for (int i = 0; i < rt_syncx_n_watches; i++) {
        if (rt_syncx_watches[i].val != NULL) rt_free_block(rt_syncx_watches[i].val);
        if (rt_syncx_watches[i].rx_ids != NULL) rt_free_block(rt_syncx_watches[i].rx_ids);
    }
    if (rt_syncx_watches != NULL) rt_free_block(rt_syncx_watches);
    rt_syncx_watches = NULL; rt_syncx_n_watches = 0; rt_syncx_c_watches = 0;

    for (int i = 0; i < rt_syncx_n_watch_rxs; i++) {
        if (rt_syncx_watch_rxs[i].snap_val != NULL) rt_free_block(rt_syncx_watch_rxs[i].snap_val);
        rt_syncx_release_chan_slot(&rt_syncx_watch_rxs[i].wait_chan);
    }
    if (rt_syncx_watch_rxs != NULL) rt_free_block(rt_syncx_watch_rxs);
    rt_syncx_watch_rxs = NULL; rt_syncx_n_watch_rxs = 0; rt_syncx_c_watch_rxs = 0;

    for (int i = 0; i < rt_syncx_n_oneshots; i++) {
        if (!rt_syncx_oneshots[i].in_free) {
            if (rt_syncx_oneshots[i].val != NULL) rt_free_block(rt_syncx_oneshots[i].val);
            rt_syncx_release_chan_slot(&rt_syncx_oneshots[i].wait_chan);
        }
    }
    if (rt_syncx_oneshots != NULL) rt_free_block(rt_syncx_oneshots);
    rt_syncx_oneshots = NULL; rt_syncx_n_oneshots = 0; rt_syncx_c_oneshots = 0; rt_syncx_oneshot_free_head = -1;

    for (int i = 0; i < rt_syncx_n_onces; i++) {
        if (rt_syncx_onces[i].val != NULL) rt_free_block(rt_syncx_onces[i].val);
        rt_syncx_release_chan_slot(&rt_syncx_onces[i].wait_chan);
    }
    if (rt_syncx_onces != NULL) rt_free_block(rt_syncx_onces);
    rt_syncx_onces = NULL; rt_syncx_n_onces = 0; rt_syncx_c_onces = 0;
    if (rt_syncx_once_tks != NULL) rt_free_block(rt_syncx_once_tks);
    rt_syncx_once_tks = NULL; rt_syncx_n_once_tks = 0; rt_syncx_c_once_tks = 0; rt_syncx_once_tk_free_head = -1;

    for (int i = 0; i < rt_syncx_n_bcasts; i++) {
        rt_syncx_bcast* b = &rt_syncx_bcasts[i];
        if (b->buf != NULL) {
            for (int64_t j = b->head; j < b->tail; j++) {
                void* p = b->buf[j % b->cap];
                if (p != NULL) rt_free_block(p);
            }
            rt_free_block(b->buf);
        }
        if (b->subs != NULL) rt_free_block(b->subs);
    }
    if (rt_syncx_bcasts != NULL) rt_free_block(rt_syncx_bcasts);
    rt_syncx_bcasts = NULL; rt_syncx_n_bcasts = 0; rt_syncx_c_bcasts = 0;

    for (int i = 0; i < rt_syncx_n_bsubs; i++) {
        rt_syncx_release_chan_slot(&rt_syncx_bsubs[i].wait_chan);
    }
    if (rt_syncx_bsubs != NULL) rt_free_block(rt_syncx_bsubs);
    rt_syncx_bsubs = NULL; rt_syncx_n_bsubs = 0; rt_syncx_c_bsubs = 0;

    for (int i = 0; i < rt_syncx_n_pools; i++) {
        rt_syncx_pool* pl = &rt_syncx_pools[i];
        if (pl->idle != NULL) {
            for (int j = 0; j < pl->n_idle; j++) {
                if (pl->idle[j] != NULL) rt_free_block(pl->idle[j]);
            }
            rt_free_block(pl->idle);
        }
        rt_syncx_release_chan_slot(&pl->wait_chan);
    }
    if (rt_syncx_pools != NULL) rt_free_block(rt_syncx_pools);
    rt_syncx_pools = NULL; rt_syncx_n_pools = 0; rt_syncx_c_pools = 0;
    if (rt_syncx_ptks != NULL) rt_free_block(rt_syncx_ptks);
    rt_syncx_ptks = NULL; rt_syncx_n_ptks = 0; rt_syncx_c_ptks = 0; rt_syncx_ptk_free_head = -1;

    for (int i = 0; i < rt_syncx_n_leases; i++) {
        if (rt_syncx_leases[i].val != NULL) rt_free_block(rt_syncx_leases[i].val);
    }
    if (rt_syncx_leases != NULL) rt_free_block(rt_syncx_leases);
    rt_syncx_leases = NULL; rt_syncx_n_leases = 0; rt_syncx_c_leases = 0; rt_syncx_lease_free_head = -1;

    for (int i = 0; i < rt_syncx_n_sfs; i++) {
        rt_syncx_sf* sf = &rt_syncx_sfs[i];
        for (int j = 0; j < sf->n_keys; j++) {
            rt_syncx_sf_key* k = &sf->keys[j];
            if (k->is_bytes && k->k_bytes.n > 0 && k->k_bytes.p != NULL) rt_free_block((void*)k->k_bytes.p);
            if (k->waiters != NULL) rt_free_block(k->waiters);
        }
        if (sf->keys != NULL) rt_free_block(sf->keys);
    }
    if (rt_syncx_sfs != NULL) rt_free_block(rt_syncx_sfs);
    rt_syncx_sfs = NULL; rt_syncx_n_sfs = 0; rt_syncx_c_sfs = 0;
    if (rt_syncx_sf_leaders != NULL) rt_free_block(rt_syncx_sf_leaders);
    rt_syncx_sf_leaders = NULL; rt_syncx_n_sfl = 0; rt_syncx_c_sfl = 0; rt_syncx_sfl_free_head = -1;

    for (int i = 0; i < rt_syncx_n_egs; i++) {
        if (rt_syncx_egs[i].ctx != NULL) rt_free_block(rt_syncx_egs[i].ctx);
        if (rt_syncx_egs[i].first_err != NULL) rt_free_block(rt_syncx_egs[i].first_err);
        rt_syncx_release_chan_slot(&rt_syncx_egs[i].sem_chan);
        rt_syncx_release_chan_slot(&rt_syncx_egs[i].wait_chan);
    }
    if (rt_syncx_egs != NULL) rt_free_block(rt_syncx_egs);
    rt_syncx_egs = NULL; rt_syncx_n_egs = 0; rt_syncx_c_egs = 0;
    if (rt_syncx_egw != NULL) rt_free_block(rt_syncx_egw);
    rt_syncx_egw = NULL; rt_syncx_n_egw = 0; rt_syncx_c_egw = 0; rt_syncx_egw_free_head = -1;
}
#endif
#endif
"#;

fn close_hook_code(res: &str, r: &str, prog_fail: &Option<String>) -> String {
    let mut s = String::new();
    if std::env::var("CAIMAN_CLOSE_TRACE").map_or(false, |v| v == "1") {
        s.push_str(&format!(" fprintf(stderr, \"close {}\\n\");", res));
    }
    if prog_fail.as_deref() == Some(res) {
        // The first variant of the close error enum, which has no payload: the zeroed error.
        s.push_str(&format!(" {}.tag = 1;", r));
    }
    s
}

/// State of the function being emitted.
#[derive(Default)]
struct Fx {
    /// R-TCE-1: the keys of the self calls in tail position that are lowered to a jump to `tc_top`.
    tail: HashSet<usize>,
    /// The keys of `tail` that cgen actually lowered: the two sets must be equal at the end of a function (lane 065 B1).
    tail_done: HashSet<usize>,
    /// Set when a lowered tail call was emitted: the body start label is then written.
    tail_used: bool,
    /// Lane 927 (B-2209, B-2214): per parameter, the slot `tco_i` that owns the Str a lowered self tail call put in it (`None` for
    /// a parameter that is not a by-value or borrowed Str). Empty when the function has no lowered self tail call.
    tco: Vec<Option<String>>,
    /// The function holds a source `while` loop (lane 065h).
    has_while: bool,
    /// The function holds a mutual musttail: its self tail calls are musttail too, because gcc -O2 crashes on a
    /// function that mixes a `goto` to its top with a musttail (lane 065e, finding 1).
    self_musttail: bool,
    sm: bool,
    ret: Ty,
    /// The function returns a `borrow` Vec: its caller owns every result (lane 121), so an alias is copied on return.
    borrow_vec_ret: bool,
    body: String,
    decls: Vec<(Ty, String)>,
    /// Parameters: type, C name, and whether the parameter is a `var` one (R-VAR-3), passed as a pointer to the caller's slot.
    params: Vec<(Ty, String, bool)>,
    /// Source name, C place (with the frame prefix), type. Innermost last.
    scopes: Vec<(String, String, Ty)>,
    counter: usize,
    nstate: usize,
    resumes: Vec<usize>,
    /// Lane 285: the resume states of direct calls, stored negated in `h.state` (`call_user`).
    direct_resumes: Vec<usize>,
    /// Open `try` blocks: result place, its type, end label, and the slot mark at its start (state machines).
    tries: Vec<(String, Ty, String, Option<String>, usize)>,
    /// Open `while` loops, innermost last: the label after the loop, and the slot mark at its start (state machines).
    loops: Vec<(String, Option<String>, String)>,
    used_labels: HashSet<String>,
    /// Whether this function's operations are counted against an on_unwind deadline (`rt_tick`).
    ticks: bool,
    /// Places of borrowed parameters: a move of them empties nothing (R-OWN-2).
    borrowed: HashSet<String>,
    /// Lane 298 (117.298 A3): the keys (`tailcall::key`) of the tails, wholly a borrow, of a tag test's scrutinee whose tails mix
    /// a borrow and an owned value: the copy each hands to its `if` or `match` result is emptied, so only an owned tail is freed.
    scrub: HashSet<usize>,
    /// Lane 443 (fix round 443d), widened by lane 464 (D1): the C places of the bindings this function made lent: every `let` whose value
    /// is a borrow (a lent node field read, a field of a plain record, a borrowing call, a value that reads such a name). They are recorded
    /// when the `let` is generated, so a later judgement does not look names up by text once their scopes are gone.
    lent: HashSet<String>,
    /// Lane 443 (fix round 443d): the keys (`tailcall::key`) of the name reads, generated so far, whose place is in `lent`. A block,
    /// `if` or `match` whose tail is one of these yields a borrow, whatever pattern, shadowing or nesting lies between (`yields_lent`).
    lent_reads: HashSet<usize>,
    /// Lane 495 (D1): the node bindings that hold the only count of a node read off a call result (`let t = mknn(i).inn;`) and the copies
    /// of one (`let b = t;`): place -> the scope index of the first binding of the chain. The checker types such a binding a borrow, so a
    /// copy is allowed and the source stays readable: `expr_mv` empties none of them. They are owners for every other judgement (not in
    /// `lent`): the node lives as long as the bindings do, so a field read through one in a consuming position is a take-out, or a read in
    /// place when the first binding of the chain was bound before the read position (`root_index`), as for any owned name.
    shared: HashMap<String, usize>,
    /// Lane 495: the keys of the reads of a name in `shared`, with the scope index of the first binding of their chain, and the keys of the
    /// node field reads a `let` took off a call result (`shared_origin` reads both, without looking a name up once its scope is gone).
    shared_reads: HashMap<usize, usize>,
    shared_fields: HashSet<usize>,
    /// Lane 464 (D1): the keys of the name reads, generated so far, whose place is not a borrow (the binding owns its buffer, or it is a
    /// pattern binder), and every read generated while the function had no borrowed place. A tail whose read is here is owned, whatever
    /// an outer name of the same text is (`yields_owned`); a read in neither set (and a read of a parameter) has not been generated yet,
    /// or is a parameter's, and its caller keeps its syntactic judgement.
    owned_reads: HashSet<usize>,
    /// Lane 510 (D1): the keys of the field reads, generated so far, that `expr_mv` took out of a node (its field emptied, `memset`): the
    /// value that read gave is owned by whoever holds the copy. A block, `if` or `match` whose tail is one of these yields an owned value
    /// the construct made (`fresh_value_in`), so a `borrow` argument frees it once after the call.
    taken_reads: HashSet<usize>,
    /// Lane 926 (B-2280): the keys (`tailcall::key`) of the `?` operands that `try_expr` generated as a move of an owned name (`r?`,
    /// with `r` a live owned name, never shared, lent or borrowed). `owned_tail_temp`, `moved_try_name` read this set instead of looking
    /// the name up: a name can be a block local whose scope is gone when `field` asks (`{ let r5 = mkq(i); r5? }.k`).
    moved_try_reads: HashSet<usize>,
    /// Lane 464 (D2): the `let` being generated binds a field read (`let t = mkn(i).buf;`). `field` takes the flag at its entry: when
    /// the base is an owned call result held as a counted node temporary, the field is taken out of the temporary (emptied), so the
    /// statement's release of the temporary frees the rest and the binding owns the field alone.
    take_call_field: bool,
    /// Lane 884 (B-2104, review B1): the `let` being generated binds an `if`, `match` or block one of whose tails is not a field of `r?` (a
    /// sibling arm lends: `if c { r?.buf } else { x0.buf }`). The binding is then a view that frees nothing, so a `r?.buf` tail must not
    /// take its field out of the node: the node's release frees it.
    try_tails_mixed: bool,
    /// Lane 471 (D1, D3): the tails the `let` being generated reads as a field of a call result (`call_field_leaves`) and the ones among them
    /// whose field `field` took out of the call result (`call_field_taken`). The binding owns its value alone, and is recorded as a lent
    /// name that frees it once (D1), only when every tail took one out: a mixed tail (`if c { mkn(i).buf } else { r.buf }`) keeps today's
    /// answer (B-1603). A `let` saves and restores both, so a `let` in a block's statements never disturbs the outer one.
    call_field_leaves: usize,
    call_field_taken: usize,
    /// Lane 923 (B-1854, B-2277, B-2284): the places `share_call_field` recorded as call-result field owners (owned and lent at once).
    call_owners: HashSet<String>,
    /// Lane 471 (D2): for the temporary of a field read (a record held by value) whose root is a counted node call result, the C lvalue of
    /// that field inside the root temporary (`rct_tmp.f_inner`). A field of such a field that a `let` takes out is emptied there, not in
    /// the copy, so the release of the root temporary frees what is left once.
    field_paths: HashMap<String, String>,
    /// Lane 471 (D2): the temporaries of field reads (records held by value) whose root is an owned call result of a plain record (B-546):
    /// the read handed the field on and freed the other fields of the root, so the record in the temporary is owned, and a field read of
    /// it does the same (`mkrr(i).inner.buf`).
    fresh_fields: HashSet<String>,
    /// B-2297 (RT2-04): temporary names produced for `ExprKind::Var` arguments of `borrow` parameters, whose
    /// source binding already remains registered in `t->slots` (unlike fresh `borrow` temporaries such as `Guard { .. }`).
    borrow_var_temps: HashSet<String>,
    /// Lane 579 (D2, B-2003): the temporaries of the copies `field` made of a field stored inside a lane 120 node, the views: the base's
    /// type is a node (`mkn(i).w`, `tmp.w`, a `borrow` parameter's `n.w`) or the base is itself a view (`mkn(i).w4.wi`), and the read
    /// neither took the field out (the take-out `memset`, counted in `call_field_taken`) nor handed it on (`fresh_fields`). A statement that
    /// drops a view frees nothing (`Stmt::Expr`, `Stmt::Discard`): the node frees it once.
    node_views: HashSet<String>,
    /// Lane 511 (D1): the Vec-typed field reads (`Expr` keys) that `field` lowered as the owner of a call result that nothing else names
    /// (a `fresh_fields` place): the Vec in the read's temporary has no other owner, so the reader of a value frees it (`fresh_vec`).
    fresh_field_vecs: HashSet<usize>,
    /// Lane 318 (117.318 D1): the next `expr` or `expr_mv` call lowers an expression whose value is only read (a `borrow`
    /// argument, the scrutinee of a tag test with no binder). The call takes the flag at its entry; a block, `if` or `match`
    /// hands it to its tails, so a tail naming a node field leaves the field in place instead of taking it out. It holds the
    /// scope depth of the read position: a field whose root binding is newer (a `let` or an arm binder inside the read
    /// position) dies with that scope, so its take-out stays.
    read_tail: Option<usize>,
    /// B-1886: cleanup entries (`fx.owned`) for temporaries created under a `borrow`-returning callee (`gid({ let q = mkrec(5); q })`).
    /// Released at the statement / block / condition boundary (`flush_temps`, `split_kept`) unless a `let`/`var` binding keeps the
    /// borrowable result past the statement.
    borrow_temps: HashSet<String>,
    /// B-1889: temporaries holding an owned `Ok` payload extracted by `try_expr` (`mkqb(i)?`, `mkq(i)?`, moved `r?`, taken `nd.more?`)
    /// so non-consuming readers (`call`, `bytes_call`, `==`/`!=`, `discard`, text reads) free them after reading.
    owned_try_ok: HashSet<String>,
    /// Places of the Bytes bindings this function owns and frees at the end of their block, innermost last. Every
    /// Bytes binding is owned; a move of the name clears its place (`expr_mv`), so a free of a moved place is a no-op.
    owned: Vec<String>,
    /// Every Bytes place this function ever owned (never popped): a cancelled state machine frees them (`f{i}_drop`).
    all_owned: Vec<String>,
    /// T62 interaction fix (lane 533, B-1026): the owned `Option` places of a state machine whose payload is a resource that owns
    /// a buffer (`own_dyn`), each with its `uwq` helper. The frame's drop leaves such a payload to the unwind queue's copy of it
    /// (`frame_release`).
    uw_opts: HashMap<String, String>,
    /// Lane 590 (B-2043, ruling 118.48 (4)): the places of a state machine that `bind_resource` registers for unwinding (a bare
    /// resource, an `Option` or a `Result` of one: a `let`, a `with` place, a pattern binder, a parameter, which the `_enter` of a
    /// spawn target registers too) whose payload holds a counted node, each with the C test that is 1 while the running riverflow's
    /// unwind queue holds a copy of that payload (`uw_queued_test`). The frame's drop leaves the place's counts to that copy
    /// (`frame_release`).
    uw_regs: HashMap<String, String>,
    /// Lane 590: (a place of `uw_regs`, the frame place it was copied from just before `bind_resource` registered it: the text
    /// `place = src;` then `(void)place;`). At the end of the function, a place that owns no counted entry of its own while its source
    /// does (a `with` place: `with_block` copies its value's temporary into it) gives its queue test to the source's entry.
    uw_alias: Vec<(String, String)>,
    /// Lane 134: a `Result`, `Option` or `Cell` that holds a handle was built in this function. A `?` on a variable does not
    /// consume what is in it, so every handle that comes out may be a copy of another, and the interpreter never frees a
    /// riverflow: no copy may free the riverflow that another copy joins later (R-SCP-1 gap). The decision is for the whole
    /// function, not for the text after the construction: a copy made in a later-written branch of a loop reaches a binding or
    /// a `discard` that was emitted before it, through a channel. So the final value of this flag is the C macro
    /// `RT_HS_<function>_` (`hs`, defined with the function's text), and every detach of a handle that may be a copy (the
    /// scope-end release of a handle binding, the detach of a non-spawn expression statement of handle type) is guarded by
    /// `if (!RT_HS_<function>_)`. The flag only goes from false to true: once it is set no such detach text is emitted at all
    /// (the macro is 1), and a spawn statement's detach stays unconditional (its handle is fresh, no copy exists). A handle
    /// moved out of a place leaves 0 there (`expr_mv`), set or not: a moved name is never read again.
    handle_shared: bool,
    /// The macro suffix of this function emission (its C name): `RT_HS_<hs>_`.
    hs: String,
    /// Some text of this function mentions `RT_HS_<hs>_`, so the macro is defined with the function.
    hs_used: bool,
    /// For each open `while`, the length of `owned` when its body started: `break` frees what the body owns.
    loop_owned: Vec<usize>,
    /// Open `with` blocks, innermost last (R-OWN-12).
    withs: Vec<CWith>,
    /// The `#line` directive of the statement being emitted (lane 051), repeated before every C line it produces so a
    /// call in the middle of a statement reports the statement's line, not a line counted on from the directive.
    ld: String,
    /// Lane 350 (D2): the places of the counted holders this function registered (`let` and `var` bindings of a countable type).
    cs_places: HashSet<String>,
    /// Lane 350 (D2): the places of the `var` bindings and `var` parameters: a read of one is retained for the statement (strict),
    /// because the same statement may assign it and the borrowed read would then dangle.
    cs_vars: HashSet<String>,
    /// Lane 540: the `var` slots whose type was still unresolved when they were declared (`var o = None`); one that turns out to hold a counted
    /// plain record or enum is retained for the statement that reads it, as a registered `var` is (`var_rc`).
    late_vars: HashSet<String>,
    /// Lane 350 (D2): the `Var` nodes (by address) whose reader promised to look at the value only: the read is a borrow, not a pin.
    cs_grant: HashSet<usize>,
    /// Lane 350 (D2): set by the arm of `expr` that reads a name, consumed by `var_rc`: this read was granted.
    cs_ok: bool,
    /// Lane 350 (D2): a retain or a pin whose value type had an unresolved part when it was emitted (`cs_emit`): the marker in the
    /// body, the operation, the place and the type; `resolve_late` fills each in once the function's types are known.
    late: Vec<(String, char, String, Ty)>,
    /// Lane 350 (D2): the statement being emitted cannot assign a `var` between a read and its use (`stmt_pure`), so a granted read
    /// of a `var` needs no retain of its own.
    pure: bool,
    /// B-2047: shadow `int64_t` serial locals in the frame for resource places whose C type is a counted node pointer (`S_R*`)
    /// or `Option`/`Result` of one, so `rt_slot_push` never stores `&((*place).f_rt_serial)` when `place == NULL`.
    res_serials: HashMap<String, Vec<(String, Option<usize>, String, usize)>>,
    res_param_serials: HashMap<String, Vec<(String, Option<usize>, String, usize)>>,
}

struct FnOut {
    index: usize,
    sm: bool,
    /// Lane 070: a plain body (`sm` false) that the assembler wraps in a frame, `_new` and a trivial `_step`.
    wrap: bool,
    params: Vec<(Ty, String, bool)>,
    decls: Vec<(Ty, String)>,
    ret: Ty,
    body: String,
    resumes: Vec<usize>,
    /// Lane 285: the resume states stored negated (direct calls).
    direct_resumes: Vec<usize>,
    /// Frame places of every Bytes the function owns, for the drop on cancellation.
    drops: Vec<String>,
    /// The function holds a lowered self tail call (`goto tc_top`): always `noinline` (lane 065f, narrowed by 065g).
    has_goto: bool,
    /// The function holds a musttail call: `noinline` only if a plain call site reaches it (lane 065g, rule R).
    has_musttail: bool,
    /// The function holds a source `while` loop or a lowered `goto tc_top` (lane 065h, rule R extension).
    has_loop: bool,
    /// Lane 134: `Some(shared)` when the function's text mentions `RT_HS_<C name>_`; the assembler defines it as `shared` (the
    /// whole function's `handle_shared`) at the head of the function's own text, so no other unit depends on it.
    hs: Option<bool>,
    /// Stage F3 (B-974): optional function-level preamble (`cm_blk_*_ctx` struct and `cm_blk_*_tramp` function) emitted right
    /// before `_new` / `_step` in the same compilation unit.
    preamble: String,
}

/// The whole backend state.
/// Emits a call-entry slot push insertion-sorted by ascending `*serial` (so `rt_begin_unwind` unwinds LIFO).
fn repush_slot_stmt(cond: Option<&str>, val: &str, ser: &str, k: usize) -> String {
    let push = format!(
        "if ({ser} != 0) {{ rt_slot_push(&{val}, &{ser}, sizeof({val}), {k}); rt_task* rt_st_ = rt_tasks[rt_cur]; int rt_si_ = rt_st_->nslots - 1; while (rt_si_ > 0) {{ int rt_sp_ = rt_si_ - 1; while (rt_sp_ >= 0 && *rt_st_->slots[rt_sp_].serial == 0) rt_sp_--; if (rt_sp_ < 0 || *rt_st_->slots[rt_sp_].serial <= *rt_st_->slots[rt_si_].serial) break; rt_slot rt_stmp_ = rt_st_->slots[rt_si_]; rt_st_->slots[rt_si_] = rt_st_->slots[rt_sp_]; rt_st_->slots[rt_sp_] = rt_stmp_; rt_si_ = rt_sp_; }} }}"
    );
    match cond {
        Some(c) => format!("if ({c}) {{ {push} }}"),
        None => push,
    }
}

/// The release of one entry of the owned stack: a Bytes buffer, or an arena (`arena:` prefix, R-REG-1), or a handle (`rf:`,
/// lane 134).
fn release(entry: &str) -> String {
    if let Some(rest) = entry.strip_prefix("cs:").or_else(|| entry.strip_prefix("cst:")) {
        // Lane 350 (D2): a counted holder, `cs:<kind>:<place>` (a binding) or `cst:<kind>:<place>` (a temporary of the statement).
        // The kind is the shape of the counted value (`cs_kind`); the release empties every header it releases, so a second release
        // (a cancelled frame's drop after a normal exit) finds NULL.
        let (k, place) = rest.split_once(':').unwrap_or(("", rest));
        // Lane 589 (D1): a temporary whose kind is read at the end of the function (`Cg::cs_late_temp`) has a marker in place of the kind;
        // its release is that marker, which `resolve_late` fills with the final kind's release or removes with its line.
        if k.starts_with("/*") {
            return k.to_string();
        }
        return cs_code('d', k, place);
    }
    if let Some(rest) = entry.strip_prefix("vcs:") {
        let (k, place) = rest.split_once(':').unwrap_or(("", rest));
        if k.starts_with("/*") {
            return k.to_string();
        }
        let d = cs_code('d', k, &format!("{}.data[i_]", place));
        return format!("if ({p}.data != NULL) {{ for (size_t i_ = 0; i_ < {p}.len; i_++) {{ {d} }} if ({p}.cap >= 0) rt_free_block({p}.data); {p}.data = NULL; }}", p = place, d = d);
    }
    if let Some(place) = entry.strip_prefix("vec:") {
        // A Vec buffer (lane 121): freed once, the NULL data is the drop flag a move leaves behind.
        return format!("if ({p}.data != NULL) {{ if ({p}.cap >= 0) rt_free_block({p}.data); {p}.data = NULL; }}", p = place);
    }
    if let Some(rest) = entry.strip_prefix("rc:").or_else(|| entry.strip_prefix("rct:")) {
        // A counted value (lane 120): `<release helper placeholder>:<place>`. The helper empties the place.
        let (h, place) = rest.rsplit_once(':').unwrap_or(("", rest));
        return format!("{}(&{});", h, place);
    }
    if let Some(rest) = entry.strip_prefix("dyn:") {
        // A lowered `unique dyn` (lane 129): `dyn:<helper>:<place>`; the helper frees the live implementor's Bytes by tag.
        let (h, place) = rest.split_once(':').unwrap_or(("", rest));
        return format!("{}(&{}, 1);", h, place);
    }
    if let Some(hp) = entry.strip_prefix("ch:") {
        // A counted channel binding (lane 492): `ch:<hold place>`. The hold place holds the slot plus one while the binding holds the channel
        // (0 before the `let` runs or after the release, so a cancelled frame's drop after a normal exit, or before the binding was reached,
        // finds nothing to do); the release is the runtime's `rt_chan_release` (a count of one less, the free at 0).
        return format!("if ({p} != 0) {{ rt_chan_release((int){p} - 1); {p} = 0; }}", p = hp);
    }
    if let Some(rest) = entry.strip_prefix("rf:") {
        // A handle (lane 134): `rf:<function>:<place>`. Its riverflow is detached when the scope ends, so the runtime frees its
        // record and slot as soon as it has finished (and has been joined, if it ever is). The zero is the drop flag: a move of
        // the handle leaves it (`expr_mv`) and a second release finds it, and `rt_detach(0)` does nothing. A function that built
        // a `Result`, `Option` or `Cell` holding a handle anywhere may hold copies of it: `RT_HS_<function>_` is then 1 and
        // nothing is detached (`Fx::handle_shared`).
        let (f, place) = rest.split_once(':').unwrap_or(("", rest));
        return format!("if (!RT_HS_{f}_) {{ rt_detach({p}); {p} = 0; }}", f = f, p = place);
    }
    if let Some(rest) = entry.strip_prefix("res:") {
        // A `Result` that owns a Bytes payload (lane 038): `res:<mask>:<place>`, mask `o` (the Ok payload), `e` (the Err
        // payload) or both. Only the live variant's payload is freed, and cleared so it is never freed twice.
        let (mask, place) = rest.split_once(':').unwrap_or(("", rest));
        let mut s = String::new();
        if mask.contains('o') {
            s.push_str(&format!("if ({p}.tag == 0) {{ rt_bytes_free({p}.u.ok); {p}.u.ok.p = NULL; }} ", p = place));
        }
        if mask.contains('e') {
            s.push_str(&format!("if ({p}.tag == 1) {{ rt_bytes_free({p}.u.err); {p}.u.err.p = NULL; }} ", p = place));
        }
        // A Vec payload (lane 121): mask `O` (the Ok payload), `E` (the Err payload); its NULL data is the drop flag.
        if mask.contains('O') {
            s.push_str(&format!("if ({p}.tag == 0 && {p}.u.ok.data != NULL) {{ if ({p}.u.ok.cap >= 0) rt_free_block({p}.u.ok.data); {p}.u.ok.data = NULL; }} ", p = place));
        }
        if mask.contains('E') {
            s.push_str(&format!("if ({p}.tag == 1 && {p}.u.err.data != NULL) {{ if ({p}.u.err.cap >= 0) rt_free_block({p}.u.err.data); {p}.u.err.data = NULL; }} ", p = place));
        }
        return s.trim_end().to_string();
    }
    if let Some(rest) = entry.strip_prefix("mixe:") {
        if let Some((flag, branches)) = rest.split_once(':') {
            if let Some((then_e, else_e)) = branches.split_once('|') {
                return format!("if ({flag}) {{ {t} }} else {{ {e} }}", t = release(then_e), e = release(else_e));
            }
        }
    }
    if let Some(rest) = entry.strip_prefix("mix:") {
        if let Some((flag, inner)) = rest.split_once(':') {
            return format!("if ({flag}) {{ {r} {flag} = 0; }}", r = release(inner));
        }
    }
    match entry.strip_prefix("arena:") {
        // Lane 323 (B-373) & B-2298: an arena in a state machine's frame (`f->vN`) or a plain cleanup frame is also freed by
        // unwind/drop, so the place is cleared once freed (a drop after a normal exit finds 0) and zero-initialized at frame start.
        Some(place) => format!("if ({p} != 0) {{ rt_arena_free({p}); {p} = 0; }}", p = place),
        // The place is cleared so a cancelled frame's drop (`f{i}_drop` or `{c}_pdrop`) never frees it a second time.
        None => format!("rt_bytes_free({e}); {e}.p = NULL;", e = entry),
    }
}

/// Lane 589 (117.589 D2): `body` without each line that is exactly `marker`, and without the `#line` line before such a line (`Cg::emit` writes
/// the statement's directive before every line it emits, and nothing else writes a `#line` line into a function's body).
fn drop_marker_lines(body: &str, marker: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for l in body.split('\n') {
        if l == marker {
            if out.last().is_some_and(|p| p.starts_with("#line ")) {
                out.pop();
            }
            continue;
        }
        out.push(l);
    }
    out.join("\n")
}

/// The release of one owned entry in a state machine's drop (`f{i}_drop`, which `rt_begin_unwind`, a failure and an abandoned
/// `on_unwind` run). T62 interaction fix (lane 533, B-1026): an `Option` of a resource that owns a buffer (`uw`: its place and its
/// `uwq` helper, `Fx::uw_opts`) is freed only when the unwind queue holds no copy of its `Some` payload. With a copy, the
/// payload's buffers are the copy's, as a bare resource's are (its field has no drop): the queued `on_unwind` reads them, and a
/// handler that takes a field frees it once. A handler that only closes the resource leaks the buffer, as the bare form does
/// (B-1605).
///
/// Lane 590 (B-2043, ruling 118.48 (4)): the counted entry (`rc:` or `rct:`, released by an `rcl` helper) of a registered place
/// whose payload holds a counted node (`regs`: its place and its queue test, `Fx::uw_regs`) is released only when the unwind queue
/// holds no copy of that payload. With a copy, the copy keeps the frame's count of each node in it and the queued `on_unwind`'s
/// frame releases it once, for a bare resource, an `Option` and a `Result` of one. With no copy queued (a value no registration
/// covers, a moved value, a handler that its deadline or a failure abandons) the drop releases the count as before.
fn frame_release(entry: &str, uw: &HashMap<String, String>, regs: &HashMap<String, String>) -> String {
    if let Some(rest) = entry.strip_prefix("mixe:") {
        if let Some((flag, branches)) = rest.split_once(':') {
            if let Some((then_e, else_e)) = branches.split_once('|') {
                return format!(
                    "if ({flag}) {{ {t} }} else {{ {e} }}",
                    t = frame_release(then_e, uw, regs),
                    e = frame_release(else_e, uw, regs)
                );
            }
        }
    }
    if let Some(rest) = entry.strip_prefix("mix:") {
        if let Some((flag, inner)) = rest.split_once(':') {
            return format!("if ({flag}) {{ {r} {flag} = 0; }}", r = frame_release(inner, uw, regs));
        }
    }
    if let Some(rest) = entry.strip_prefix("dyn:") {
        if let Some((_, place)) = rest.split_once(':') {
            if let Some(q) = uw.get(place) {
                return format!("if (!({p}.tag == 1 && {q}({p}.some.f_rt_serial))) {r}", p = place, q = q, r = release(entry));
            }
        }
    }
    if entry.starts_with("rc:") || entry.starts_with("rct:") {
        if let Some(t) = regs.get(entry_place(entry)) {
            return format!("if (!({t})) {r}", t = t, r = release(entry));
        }
    }
    release(entry)
}

/// The place an owned-stack entry names (`res:o:v3` is `v3`).
/// Lane 138: `CAIMAN_FRAME_LOCALS=0` keeps every temporary in the frame (the A/B switch for measurements and the tests).
fn frame_locals_on() -> bool {
    std::env::var("CAIMAN_FRAME_LOCALS").map_or(true, |v| v != "0")
}

/// Lane 285: `CAIMAN_DIRECT_CALLS=0` returns `RT_CALL` to the scheduler at every state-machine call (the A/B switch for
/// measurements and the tests); otherwise a call of a state machine whose height is at most `DIRECT_CALL_DEPTH` calls its
/// step function directly (DECISIONS 117.285 D1, D2).
fn direct_calls_on() -> bool {
    std::env::var("CAIMAN_DIRECT_CALLS").map_or(true, |v| v != "0")
}

/// Lane 285 D2: the most state-machine step functions a chain of direct calls nests on the C stack. A call of a state machine
/// whose height (`sm_heights`) is above it returns `RT_CALL` to the scheduler as before.
const DIRECT_CALL_DEPTH: usize = 256;

/// The height of each state machine in the call graph of state machines: 1 for one that calls no state machine, else 1 plus
/// the largest height of its state-machine callees. A function on a cycle of state machines (or one that reaches such a cycle)
/// has no bound: `usize::MAX`. Plain functions get 0. A direct call of a callee of height h nests at most h step functions,
/// so a chain of direct calls started by the scheduler is at most `DIRECT_CALL_DEPTH` + 1 deep.
fn sm_heights(sm: &[bool], callees: &[Vec<usize>]) -> Vec<usize> {
    // 0: not visited, 1: on the stack, 2: done.
    let mut mark = vec![0u8; sm.len()];
    let mut h = vec![0usize; sm.len()];
    for root in 0..sm.len() {
        if !sm[root] || mark[root] != 0 {
            continue;
        }
        // Iterative post-order: (node, next callee index).
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        mark[root] = 1;
        h[root] = 1;
        while let Some(top) = stack.len().checked_sub(1) {
            let (n, k) = stack[top];
            if k < callees[n].len() {
                let j = callees[n][k];
                stack[top].1 += 1;
                if !sm[j] {
                    continue;
                }
                match mark[j] {
                    0 => {
                        mark[j] = 1;
                        h[j] = 1;
                        stack.push((j, 0));
                    }
                    1 => h[n] = usize::MAX,
                    _ => h[n] = if h[j] == usize::MAX || h[n] == usize::MAX { usize::MAX } else { h[n].max(h[j] + 1) },
                }
            } else {
                mark[n] = 2;
                stack.pop();
                if let Some(&(p, _)) = stack.last() {
                    h[p] = if h[n] == usize::MAX || h[p] == usize::MAX { usize::MAX } else { h[p].max(h[n] + 1) };
                }
            }
        }
    }
    // A node on a cycle whose post-order finished before the back edge was seen keeps a finite height; mark every node that
    // reaches an unbounded one as unbounded too (a fixed point over the graph).
    loop {
        let mut changed = false;
        for i in 0..sm.len() {
            if sm[i] && h[i] != usize::MAX && callees[i].iter().any(|&j| sm[j] && h[j] == usize::MAX) {
                h[i] = usize::MAX;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    h
}

/// Lane 138 test mode: `CAIMAN_FRAME_POISON=1` overwrites every demoted local with 0xA5 bytes at each resume label.
fn poison_locals() -> bool {
    std::env::var("CAIMAN_FRAME_POISON").map_or(false, |v| v == "1")
}

/// Lane 138: `CAIMAN_FRAME_REPORT=1` writes a `/* frame fN: field=reason ... */` comment before each state machine (the C3 test).
fn report_frames() -> bool {
    std::env::var("CAIMAN_FRAME_REPORT").map_or(false, |v| v == "1")
}


/// Splits the first kind off `k` (see `cs_code`): that kind, and the rest.
fn split_kind(k: &str) -> (&str, &str) {
    match k.as_bytes().first() {
        Some(b'S') | Some(b'H') | Some(b'_') => k.split_at(1),
        // Lane 540 (D1): a plain record or enum, `T<type name>;`.
        Some(b'T') => k.split_at(k.find(';').map_or(k.len(), |i| i + 1)),
        Some(b'O') => {
            let (inner, rest) = split_kind(&k[1..]);
            (&k[..1 + inner.len()], rest)
        }
        Some(b'R') => {
            let (_, rest) = split_kind(&k[1..]);
            let rest = rest.strip_prefix(',').unwrap_or(rest);
            let (_, rest) = split_kind(rest);
            (&k[..k.len() - rest.len()], rest)
        }
        _ => ("", k),
    }
}

/// Lane 350 (D2): the C text that retains (`r`), releases (`d`, emptying each header it releases) or pins (`p`) the counted value of
/// shape `kind` in `place`. A kind is `S` (a Str), `O<k>` (an `Option` of `k`) or `R<a>,<b>` (a `Result` whose Ok payload is `a` and
/// whose Err payload is `b`, either `_` when it holds nothing counted); the grammar is written by `Cg::cs_kind`.
fn cs_code(op: char, kind: &str, place: &str) -> String {
    match kind.as_bytes().first() {
        Some(b'S') => match op {
            'r' => format!("rt_str_retain({});", place),
            'p' => format!("rt_str_pin({});", place),
            's' => format!("if (({p}).h != NULL) ({p}).h->flags |= RT_F_SHARED;", p = place),
            _ => format!("rt_str_release_slot(&{});", place),
        },
        // B-473: a counted channel (`H`), encoded as slot + 1 (0 = empty/no-op).
        Some(b'H') => match op {
            'r' | 'p' => format!("if ({p} > 0) rt_chan_hold((int)({p} - 1));", p = place),
            's' => String::new(),
            _ => format!("if ({p} > 0) {{ rt_chan_release((int)({p} - 1)); {p} = 0; }}", p = place),
        },
        // Lane 540 (D1): one glue function per type, `csg_<type>(op, &holder)`; op 0 retains, 1 releases (and empties each header), 2 pins, 3 shares.
        Some(b'T') => {
            let name = kind[1..].split(';').next().unwrap_or("");
            let o = match op {
                'r' => 0,
                'd' => 1,
                's' => 3,
                _ => 2,
            };
            format!("csg_{}({}, &{});", name, o, place)
        }
        Some(b'O') => format!("if ({p}.tag == 1) {{ {c} }}", p = place, c = cs_code(op, &kind[1..], &format!("{}.some", place))),
        Some(b'R') => {
            let (a, rest) = split_kind(&kind[1..]);
            let rest = rest.strip_prefix(',').unwrap_or(rest);
            let (b, _) = split_kind(rest);
            let mut s = String::new();
            if a != "_" {
                s.push_str(&format!("if ({p}.tag == 0) {{ {c} }} ", p = place, c = cs_code(op, a, &format!("{}.u.ok", place))));
            }
            if b != "_" {
                s.push_str(&format!("if ({p}.tag == 1) {{ {c} }} ", p = place, c = cs_code(op, b, &format!("{}.u.err", place))));
            }
            s.trim_end().to_string()
        }
        _ => String::new(),
    }
}

/// The order a cancelled frame releases its owned entries in. It is the order they were pushed in, except that the buffers of a holder
/// (`dyn:` entry) go before the counts of the same place (`rc:` entry): the release helper of the counts empties the whole place,
/// and the buffers must be freed first (lane 445, B-697). A scope end releases in reverse order, which already is that order.
fn drop_order(drops: &[String]) -> Vec<&String> {
    let mut out: Vec<&String> = Vec::with_capacity(drops.len());
    let mut taken = vec![false; drops.len()];
    for (i, d) in drops.iter().enumerate() {
        if taken[i] {
            continue;
        }
        // Lane 886 (B-1974): a counted temporary (`rct:`, a holder call result lent to a `borrow` parameter) orders its buffers first too.
        if d.starts_with("rc:") || d.starts_with("rct:") {
            let place = entry_place(d);
            if let Some(j) = (i + 1..drops.len()).find(|&j| !taken[j] && drops[j].starts_with("dyn:") && entry_place(&drops[j]) == place) {
                taken[j] = true;
                out.push(&drops[j]);
            }
        }
        out.push(d);
    }
    out
}

fn entry_place(entry: &str) -> &str {
    if let Some(rest) = entry.strip_prefix("mixe:") {
        if let Some((_, branches)) = rest.split_once(':') {
            if let Some((then_e, _)) = branches.split_once('|') {
                return entry_place(then_e);
            }
        }
    }
    if let Some(rest) = entry.strip_prefix("mix:") {
        if let Some((_, inner)) = rest.split_once(':') {
            return entry_place(inner);
        }
    }
    if let Some(rest) = entry.strip_prefix("cs:").or_else(|| entry.strip_prefix("cst:")) {
        return rest.split_once(':').map_or(rest, |(_, p)| p);
    }
    if let Some(rest) = entry.strip_prefix("vcs:") {
        return rest.split_once(':').map_or(rest, |(_, p)| p);
    }
    if let Some(rest) = entry.strip_prefix("vec:") {
        return rest;
    }
    if let Some(rest) = entry.strip_prefix("arena:") {
        return rest;
    }
    if let Some(hp) = entry.strip_prefix("ch:") {
        return hp;
    }
    if let Some(rest) = entry.strip_prefix("rf:") {
        // `rf:<function>:<place>`; the function's C name has no colon.
        return rest.split_once(':').map_or(rest, |(_, p)| p);
    }
    if let Some(rest) = entry.strip_prefix("rc:").or_else(|| entry.strip_prefix("rct:")) {
        // `rc:<placeholder>:<place>`; the placeholder has no colon.
        return rest.rsplit_once(':').map_or(rest, |(_, p)| p);
    }
    if let Some(rest) = entry.strip_prefix("dyn:") {
        return rest.split_once(':').map_or(rest, |(_, p)| p);
    }
    match entry.strip_prefix("res:") {
        Some(rest) => rest.split_once(':').map_or(rest, |(_, p)| p),
        None => entry,
    }
}

pub(crate) fn add_drop_vars<'a>(entry: &'a str, out: &mut std::collections::BTreeSet<&'a str>) {
    if let Some(rest) = entry.strip_prefix("mixe:") {
        if let Some((flag, branches)) = rest.split_once(':') {
            out.insert(flag);
            if let Some((then_e, else_e)) = branches.split_once('|') {
                add_drop_vars(then_e, out);
                add_drop_vars(else_e, out);
                return;
            }
        }
    }
    if let Some(rest) = entry.strip_prefix("mix:") {
        if let Some((flag, inner)) = rest.split_once(':') {
            out.insert(flag);
            add_drop_vars(inner, out);
            return;
        }
    }
    out.insert(entry_place(entry));
}

fn rewrite_plain_fields(src: &str, vars: &std::collections::BTreeSet<&str>, prefix: &str) -> String {
    if vars.is_empty() {
        return src.to_string();
    }
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        if (i == 0 || b[i - 1] == b'\n') && b[i] == b'#' {
            let start = i;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            let start = i;
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 2;
                    continue;
                }
                let ch = b[i];
                i += 1;
                if ch == q {
                    break;
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let ident = &src[start..i];
            let mut member = false;
            if vars.contains(ident) {
                let mut k = start;
                while k > 0 && (b[k - 1] == b' ' || b[k - 1] == b'\t') {
                    k -= 1;
                }
                if (k > 0 && b[k - 1] == b'.') || (k >= 2 && b[k - 2] == b'-' && b[k - 1] == b'>') {
                    member = true;
                }
            }
            if vars.contains(ident) && !member {
                out.push_str(prefix);
            }
            out.push_str(ident);
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn has_rt_slot_push(src: &str) -> bool {
    let b = src.as_bytes();
    let pat = b"rt_slot_push(";
    let mut i = 0;
    while i < b.len() {
        if (i == 0 || b[i - 1] == b'\n') && b[i] == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 2;
                    continue;
                }
                let ch = b[i];
                i += 1;
                if ch == q {
                    break;
                }
            }
            continue;
        }
        if b[i..].starts_with(pat) && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) {
            return true;
        }
        i += 1;
    }
    false
}

/// Lane 351 (DECISIONS 117.351 D2): the C of `__cls_audit_send`, shared by the AST and the MIR emitters. It is `rt_chan_send` except
/// that it never drops: a freed channel (`rt_dead_chan`, which `rt_send_dead` would let absorb the entry), or a full DropNewest or
/// DropOldest channel, answers 2 (`Err(Full)`) with the trace a full Fail channel writes, and queues and drops nothing. A full
/// Block channel still suspends (1) and the send is retried at its label. No runtime function is added (F7).
pub(crate) fn audit_send_c(rc: &str, cp: &str, vp: &str) -> String {
    format!(
        "if (rt_chans[{cp}] == &rt_dead_chan || (!rt_has_room({cp}) && (rt_chans[{cp}]->policy == POL_DROPNEWEST || rt_chans[{cp}]->policy == POL_DROPOLDEST))) {{ if (rt_tracing()) rt_trace_full(RT_FULL_ERR, rt_cnum({cp})); else rt_untraced(); {rc} = 2; }} else {rc} = rt_chan_send({cp}, &{vp});"
    )
}

/// What the channel-reclaim proof (lane 029, `chan_local`) needs to know about the program, recorded while the functions are emitted.
#[derive(Default)]
struct ChanFacts {
    calls: Vec<(usize, usize)>,
    /// (caller, target, argument types, result type) of every spawn and race branch.
    spawns: Vec<(usize, usize, Vec<Ty>, Ty)>,
    /// (function, element type) of every `channel(..)`, `recv` and (payload type) `send`.
    creates: Vec<(usize, Ty)>,
    recvs: Vec<(usize, Ty)>,
    sends: Vec<(usize, Ty)>,
    /// Lane 351 (DECISIONS 117.351 D2): the element type of every `__cls_audit_send`. A channel of such a type is never local, so
    /// the runtime never frees an audit channel while a sender may still hold it (`rt_send_dead` would absorb the entry, where
    /// the interpreter, which never frees a channel, queues it).
    audit_sends: Vec<Ty>,
}

struct Cg<'a> {
    /// Foreign handles and `@repr(c)` structs of the program, for the ABI classes of `@foreign` functions (lane 315).
    ftypes: crate::types::ForeignTypes,
    /// Foreign library names referenced by surviving `@foreign` functions and handles in the pruned program.
    foreign_libs_used: HashSet<String>,
    cur_fi: usize,
    facts: ChanFacts,
    /// The arena size plan of each struct (R-REG-6), from the same table the interpreter uses (layout.rs).
    plans: HashMap<String, crate::layout::Plan>,
    types: BTreeMap<String, TypeInfo>,
    borrowed_ports: BTreeMap<String, BTreeMap<String, Vec<usize>>>,
    fns: Vec<FnInfo<'a>>,
    fn_idx: HashMap<String, usize>,
    /// The C name of each function (`mangle_names`).
    cnames: Vec<String>,
    /// Deterministic, collision-free C identifier suffix for each named type (`S_<cn>`, `csg_<cn>`).
    type_cnames: HashMap<String, String>,
    /// Deterministic, collision-free C identifier suffix for each static (`g_<cn>`).
    static_cnames: HashMap<String, String>,
    /// The call-cycle groups of the program (lane 065, probe (e)): which tail calls between members are musttail.
    tgroup: crate::tailcall::Group,
    /// Lane 285: the height of each state machine (`sm_heights`); a call of one at most `DIRECT_CALL_DEPTH` high is direct.
    sm_height: Vec<usize>,
    /// The split emission (`emit_split`): a chunk sees only a forward declaration of another chunk's frame type.
    split: bool,
    /// Library emission mode (`--emit-lib` / `--emit-c-lib`, `B-2389`): skips `main`, roots tree-shaking at `@export`
    /// + `on_unwind` hooks, disambiguates internal C symbols, and emits `cm_runtime_init` / `cm_runtime_shutdown` + wrappers.
    lib_mode: bool,
    /// The resource type whose closes fail under the `CAIMAN_CLOSE_FAIL` test hook (interp.rs `close_fail`).
    close_fail: Option<String>,
    /// The operations each lowered tail call skips (interp.rs `tail_extras`), paid to the on_unwind deadline when the
    /// replaced frame returns, as the plain call would have run them (lane 065e, finding 2).
    textra: HashMap<usize, usize>,
    /// The functions with a lowered tail call, or the callee of one: a plain call of one of them pays what its chain owes.
    towes: HashSet<String>,
    /// Set when `tc_owed` was used: the variable is then declared.
    owed_used: bool,
    /// Functions with a plain (not lowered musttail) call site anywhere in the program (lane 065g, rule R).
    plain_called: std::collections::BTreeSet<usize>,
    /// Plain (not lowered) call edges (caller, callee) between non-state-machine functions (lane 065h, rule R extension).
    plain_edges: std::collections::BTreeSet<(usize, usize)>,
    statics: Vec<(String, Ty, String)>,
    uf: Vec<Option<Ty>>,
    /// Placeholders: kind ('C' C type, 'F' display helper, 'E' equality helper) and the type.
    refs: Vec<(char, Ty)>,
    tydefs: Vec<String>,
    /// Forward declarations of struct tags, needed before a cell's pointer to one (`struct S_T*`).
    fwds: Vec<String>,
    fwd_names: HashSet<String>,
    tynames: HashMap<String, String>,
    nres: usize,
    active: HashSet<String>,
    helpers: HashMap<String, String>,
    helper_queue: Vec<(char, String, Ty)>,
    /// T62 interaction fix (lane 533): per state machine (function index), the owned `Option` places whose payload its drop leaves
    /// to the unwound copy, each with its `uwq` helper (`Fx::uw_opts`, `frame_release`).
    uw_opts: HashMap<usize, HashMap<String, String>>,
    /// Lane 590: per state machine (function index), its registered places whose counts its drop leaves to a queued copy, each with
    /// its queue test (`Fx::uw_regs`, `frame_release`).
    uw_regs: HashMap<usize, HashMap<String, String>>,
    /// B-2047: per function index, shadow serial registrations for node-resource parameters (`_enter`).
    res_param_serials: HashMap<usize, HashMap<String, Vec<(String, Option<usize>, String, usize)>>>,
    /// A `parse_float` or `bytes_parse_float` call was emitted: the text-to-Float runtime is added (lane 161).
    uses_float: bool,
    /// A `Cell` box was emitted: the box runtime (`RUNTIME_CELL`) is added (lane 445).
    uses_cell: bool,
    /// `_par_threads()` was called: `RUNTIME_PAR_THREADS` helper is emitted.
    pub(super) uses_par_threads: bool,
    /// Compiler-known `std/syncx` runtime helpers were used.
    uses_syncx: bool,
    /// `RT_SYNCX_C` was emitted into `tydefs`.
    syncx_emitted: bool,
    fx: Fx,
    outs: Vec<FnOut>,
    /// Each resource type with an on_unwind: its unwinder index (`rt_uwtab`), its on_unwind function and deadline.
    unw: HashMap<String, usize>,
    unw_list: Vec<(String, usize, Option<i64>)>,
    /// Functions whose operations run during an unwind (reachable from an on_unwind through calls).
    reach: Vec<bool>,
    /// True if the pruned program spawns or races any riverflow (otherwise only riverflow 0 runs and failures exit directly).
    has_spawn: bool,
    /// True if any resource on_unwind has a deadline (`rt_abandon_jb` can jump out of `reach` frames).
    has_dl_unwind: bool,
    /// Per function: true if the function or a transitive callee can hit `rt_fail_b` / `rt_deep`.
    can_fail: Vec<bool>,
    /// The allocation profile build (lane 020): the site of each allocating call, by (line, kind, callee).
    prof: Option<Prof>,
    /// The profile build with the sampler (lane 198b): the step functions and the dispatch keep no frame pointer (RT_SM_NOFP).
    nofp: bool,
    /// Lane 120: the types of the recursive groups (a strongly connected set of types that refer to each other through
    /// fields or variant payloads, not through a `Cell`). Each is a pointer to a counted heap node in C.
    group: HashSet<String>,
    /// The group types whose node struct is already defined.
    node_done: HashSet<String>,
    /// The text operand of a late-decided placeholder (`N`, `M`, `S`), by placeholder index.
    ref_args: HashMap<usize, String>,
    /// Whether a named type holds a counted node (directly or through by-value types), by name.
    rc_memo: std::cell::RefCell<HashMap<String, bool>>,
    /// Lane 540 (D1): the types declared `unique` (a struct or an enum): a counted holder is a plain record or enum only.
    uniq: HashSet<String>,
    /// Lane 540 (D1): the plain record and enum types `cs_kind` named a `T` kind for; each one gets one glue function (`gen_glue`) if its call is emitted.
    glue: std::cell::RefCell<std::collections::BTreeSet<String>>,
}

/// The sites of a profile build. `queues` maps (line of the include-expanded source, kind name, callee) to the slots
/// (1-based; 0 is the runtime bucket) of the sites there, in the order `allocs::analyze` found them; the emitter takes
/// them in the same order. A key with no site left is a `miss` (reported as an error: the two walks disagree). Lane 323
/// (B-250): `at` holds the function and the per-(function, kind) ordinal of each slot, and `seen` counts the calls the
/// emitter has made per (function index, kind); a slot whose function or ordinal differs from the call's is also a `miss`,
/// so two sites that swap places on one line are an error and not two swapped counts.
struct Prof {
    queues: HashMap<(usize, &'static str, String), (Vec<usize>, usize)>,
    at: Vec<(String, usize)>,
    seen: HashMap<(usize, &'static str), usize>,
    miss: Vec<String>,
}

impl Prof {
    fn new(sites: &[crate::allocs::Site]) -> Prof {
        let mut queues: HashMap<(usize, &'static str, String), (Vec<usize>, usize)> = HashMap::new();
        let mut at = Vec::new();
        for (k, s) in sites.iter().enumerate() {
            queues.entry((s.xline, s.kind.name(), s.callee.clone().unwrap_or_default())).or_default().0.push(k + 1);
            at.push((s.func.clone(), s.ordinal));
        }
        Prof { queues, at, seen: HashMap::new(), miss: Vec::new() }
    }

    /// The next site of `kind` at `line` with `callee`, for the call number `ordinal` of that kind in function `fi` (`func`).
    fn take(&mut self, kind: &'static str, line: usize, callee: &str, fi: usize, func: &str) -> Option<usize> {
        let n = self.seen.entry((fi, kind)).or_insert(0);
        let ordinal = *n;
        *n += 1;
        self.pick(kind, line, callee, ordinal, func)
    }

    /// The analysis numbers the root frame of the program first among the frames of `main`, but the emitter takes it last, in
    /// `assemble`: `reserve_root` makes the calls of `main` count from 1, and `take_root` asks for number 0.
    fn reserve_root(&mut self, main_fi: usize) {
        self.seen.insert((main_fi, "frame"), 1);
    }

    fn take_root(&mut self, line: usize) -> Option<usize> {
        self.pick("frame", line, "main", 0, "main")
    }

    fn pick(&mut self, kind: &'static str, line: usize, callee: &str, ordinal: usize, func: &str) -> Option<usize> {
        match self.queues.get_mut(&(line, kind, callee.to_string())) {
            Some((v, next)) if *next < v.len() => {
                *next += 1;
                let slot = v[*next - 1];
                let (f, o) = &self.at[slot - 1];
                if f != func || *o != ordinal {
                    self.miss.push(format!("{} at line {} ({}): the emitter's site is number {} of that kind in `{}`, the analysis's is number {} in `{}`", kind, line, callee, ordinal, func, o, f));
                    return None;
                }
                Some(slot)
            }
            _ => {
                self.miss.push(format!("{} at line {} ({})", kind, line, callee));
                None
            }
        }
    }
}

/// The size and alignment in bytes of an F1 scalar type as C lays it out (lane 315 D4).
fn c_scalar_width(name: &str) -> usize {
    match name {
        "Int8" | "UInt8" | "Bool" => 1,
        "Int16" | "UInt16" => 2,
        "Int32" | "UInt32" => 4,
        _ => 8,
    }
}

/// B-2124: Caiman `Int` / `Int64` (`int64_t`) and `UInt64` (`uint64_t`) are `long` / `unsigned long` on Linux LP64,
/// but `long long` / `unsigned long long` on macOS LP64. For `@foreign` symbols declared in `#include`d system/library
/// headers with C `long` / `unsigned long` parameters or results, emit the C `long` type when the Caiman type matches
/// 64-bit signed/unsigned width so generated prototypes match the header on both Linux and macOS without wrapper headers.
fn foreign_long_c_type(includes: &[String], sym: &str, slot: Option<usize>, default_cty: &str) -> Option<&'static str> {
    let has = |hdr: &str| includes.iter().any(|h| h == hdr || h.ends_with(&format!("/{hdr}")));
    if has("stdlib.h") {
        match (sym, slot, default_cty) {
            ("ldiv", Some(0 | 1), "int64_t")
            | ("labs", None | Some(0), "int64_t")
            | ("atol" | "strtol" | "random" | "lrand48" | "mrand48", None, "int64_t") => return Some("long"),
            ("strtoul", None, "uint64_t") => return Some("unsigned long"),
            _ => {}
        }
    }
    if has("zlib.h") {
        match (sym, slot, default_cty) {
            ("crc32_z" | "crc32" | "adler32_z" | "adler32" | "compressBound", None | Some(0), "uint64_t")
            | ("crc32_combine" | "adler32_combine", None | Some(0 | 1), "uint64_t") => return Some("unsigned long"),
            _ => {}
        }
    }
    if has("math.h") {
        if let ("lround" | "lrint", None, "int64_t") = (sym, slot, default_cty) {
            return Some("long");
        }
    }
    if has("unistd.h") {
        if let ("sysconf" | "fpathconf" | "pathconf" | "gethostid", None, "int64_t") = (sym, slot, default_cty) {
            return Some("long");
        }
    }
    None
}

/// The result type of a `Str`/`Option[Str]` foreign result: whether it is the option.
fn rabi_is_opt_str(t: &Ty) -> bool {
    matches!(t, Ty::Opt(_))
}

fn c_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'?' => out.push_str("\\?"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{:03o}", b)),
        }
    }
    out
}

fn int_lit(n: i64) -> String {
    if n == i64::MIN {
        "(-9223372036854775807LL - 1)".to_string()
    } else {
        format!("INT64_C({})", n)
    }
}

/// The type of an operation whose site the checker typed `w`: `Float` for the Float site, an integer type otherwise.
fn num_ty(w: IntTy) -> Ty {
    if w == IntTy::Float {
        Ty::Float
    } else {
        Ty::Int(w)
    }
}

/// The C type of an integer type.
fn c_int_type(w: IntTy) -> &'static str {
    match w {
        IntTy::Int | IntTy::Int64 => "int64_t",
        IntTy::Float => "double",
        IntTy::Int8 => "int8_t",
        IntTy::Int16 => "int16_t",
        IntTy::Int32 => "int32_t",
        IntTy::UInt8 => "uint8_t",
        IntTy::UInt16 => "uint16_t",
        IntTy::UInt32 => "uint32_t",
        IntTy::UInt64 => "uint64_t",
    }
}

/// The range of an integer type for `rt_dec_int`: the magnitude of the lowest value and the highest value, as `uint64_t`
/// constants (no wider type is needed: every width lies in [-2^63, 2^64 - 1]).
fn range_c(w: IntTy) -> (String, String) {
    let (lo, hi) = w.range();
    (format!("UINT64_C({})", lo.unsigned_abs()), format!("UINT64_C({})", hi))
}

/// The smallest value of `w` as a C expression of type `w` (for the `MIN / -1` check of signed division).
fn min_c(w: IntTy) -> String {
    let (lo, _) = w.range();
    format!("(({}){})", c_int_type(w), int_lit(lo as i64))
}

/// The integer type of a fixed-width name (`Int8` and the rest).
fn int_ty_named(name: &str) -> IntTy {
    match name {
        "Int8" => IntTy::Int8,
        "Int16" => IntTy::Int16,
        "Int32" => IntTy::Int32,
        "Int64" => IntTy::Int64,
        "UInt8" => IntTy::UInt8,
        "UInt16" => IntTy::UInt16,
        "UInt32" => IntTy::UInt32,
        _ => IntTy::UInt64,
    }
}

/// Lane 541: whether a `match` arm binds a name, so the interpreter runs a `PopEnv(k)` at its end (interp.rs `ExprKind::Match`:
/// k counts the binders that are not `_`, and a whole-value binder is one).
fn arm_binds(pat: &Pat) -> bool {
    match pat {
        Pat::Bind(_) => true,
        Pat::Variant { binds, .. } => binds.iter().any(|b| b != "_"),
        _ => false,
    }
}

/// Names used by a call or a spawn in a body, and whether the body suspends or cancels.
/// Whether a generated C place is a temporary (`tN`, in a frame as `f->tN`): a value nothing else names.
fn is_temp_name(p: &str) -> bool {
    let bare = p.strip_prefix("f->").unwrap_or(p);
    bare.len() > 1 && bare.starts_with('t') && bare[1..].bytes().all(|c| c.is_ascii_digit())
}

/// Lane 443 (fix round 443d): the statement binds the name `n` (a `let`, a `var`, a channel pair or a field destructuring).
fn binds_name(s: &Stmt, n: &str) -> bool {
    match s {
        Stmt::Let { name, .. } | Stmt::Var { name, .. } => name == n,
        Stmt::LetPair { tx, rx, .. } => tx == n || rx == n,
        Stmt::LetFields { fields, .. } => fields.iter().any(|f| f == n),
        _ => false,
    }
}

/// Lane 443 (fix round 443d): every name a pattern binds, whatever its kind (`Or` and `Nest` are gone by cgen; they are followed anyway).
fn pat_names(p: &Pat, out: &mut Vec<String>) {
    match p {
        Pat::Bind(n) => out.push(n.clone()),
        Pat::Variant { binds, .. } => out.extend(binds.iter().filter(|b| b.as_str() != "_").cloned()),
        Pat::Or(ps) => ps.iter().for_each(|q| pat_names(q, out)),
        Pat::Nest { subs, .. } => subs.iter().for_each(|q| pat_names(q, out)),
        Pat::Wild | Pat::Lit(..) => {}
    }
}

/// Lane 443 (fix round 443d): a scope of stand-in `let`s, one per name the arm pattern `p` binds. The judgement functions that read the
/// scopes by name then find the binder where they would find an outer `let` of the same name: inside the arm the name is another
/// variable, bound to no lent field. The stand-in's value is a `Bool` literal, which no judgement follows.
fn arm_shadow(p: &Pat) -> Vec<Stmt> {
    let mut names = Vec::new();
    pat_names(p, &mut names);
    names
        .into_iter()
        .map(|name| Stmt::Let { name, ty: None, value: Expr { line: 0, kind: ExprKind::Bool(false) }, line: 0 })
        .collect()
}

/// The `let` or `var` that binds `n` as read at the end of `scopes` (innermost last): its value, and the scopes that
/// are visible at that binding (an outer scope whole, the scope of the binding up to the binding).
fn let_binding_in<'a>(n: &str, scopes: &[&'a [Stmt]]) -> Option<(&'a Expr, Vec<&'a [Stmt]>)> {
    for k in (0..scopes.len()).rev() {
        let ss = scopes[k];
        let Some(i) = ss.iter().rposition(|s| binds_name(s, n)) else {
            continue;
        };
        // Lane 443 (fix round 443d): a pair or field destructuring that binds `n` shadows an earlier `let`: not a `let` to follow.
        let (Stmt::Let { value, .. } | Stmt::Var { value, .. }) = &ss[i] else { return None };
        let mut visible: Vec<&'a [Stmt]> = scopes[..k].to_vec();
        visible.push(&ss[..i]);
        return Some((value, visible));
    }
    None
}

fn block_can_fail(b: &Block, cg: &Cg) -> bool {
    for st in &b.stmts {
        match st {
            Stmt::IndexAssign { .. } => return true,
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => {
                if expr_can_fail(value, cg) {
                    return true;
                }
            }
            Stmt::While { cond, body, .. } => {
                if expr_can_fail(cond, cg) || block_can_fail(body, cg) {
                    return true;
                }
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    b.tail.as_ref().map_or(false, |t| expr_can_fail(t, cg))
}

fn expr_can_fail(e: &Expr, cg: &Cg) -> bool {
    match &e.kind {
        ExprKind::Index { .. } | ExprKind::Arena { .. } | ExprKind::NewIn { .. } | ExprKind::Decode { .. } | ExprKind::Spawn { .. } => true,
        ExprKind::VecLit(elems) => elems.iter().any(|a| expr_can_fail(a, cg)),
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => false,
        ExprKind::Binary { op, lhs, rhs, .. } => {
            matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Shl | BinOp::Shr)
                || expr_can_fail(lhs, cg)
                || expr_can_fail(rhs, cg)
        }
        ExprKind::Neg(_, _) => true,
        ExprKind::Not(x) | ExprKind::BitNot(x, _) => expr_can_fail(x, cg),
        ExprKind::Call { name, args, .. } => {
            let builtin_fails = !cg.fn_idx.contains_key(name)
                && !matches!(
                    name.as_str(),
                    "Ok" | "Err" | "Some" | "None" | "own" | "len" | "bytes_len" | "vec_len" | "str_len" | "is_some" | "is_none" | "is_ok" | "is_err"
                );
            builtin_fails || args.iter().any(|a| expr_can_fail(a, cg))
        }
        ExprKind::Try(x, _) => expr_can_fail(x, cg),
        ExprKind::If { cond, then, els } => {
            expr_can_fail(cond, cg) || block_can_fail(then, cg) || els.as_ref().map_or(false, |b| block_can_fail(b, cg))
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => block_can_fail(b, cg),
        ExprKind::With { value, body, .. } => expr_can_fail(value, cg) || block_can_fail(body, cg),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, x)| expr_can_fail(x, cg)),
        ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => args.iter().any(|a| expr_can_fail(a, cg)),
        ExprKind::Field { base, .. } => expr_can_fail(base, cg),
        ExprKind::Is { .. } => false,
        ExprKind::Match { scrut, arms } => expr_can_fail(scrut, cg) || arms.iter().any(|arm| expr_can_fail(&arm.body, cg)),
        ExprKind::Select { arms, .. } => {
            !arms.iter().any(|a| matches!(a.kind, SelectArmKind::Default))
                || arms.iter().any(|a| expr_can_fail(&a.body, cg))
        }
        ExprKind::Method { recv, name, args, .. } => name != "close" || expr_can_fail(recv, cg) || args.iter().any(|a| expr_can_fail(a, cg)),
    }
}

/// What the classification needs from each function body, in `prog.fns` order.
fn scan_fns(prog: &Program) -> Vec<Scan> {
    prog.fns
        .iter()
        .map(|f| {
            let mut s = Scan::default();
            if crate::types::is_foreign_blocking(f) {
                s.base = true;
            } else {
                scan_block(&f.body, &mut s);
            }
            s
        })
        .collect()
}

/// Classification: suspend, cancel and join make a function a state machine; so do the on_unwind functions and spawn targets;
/// and so does every caller of a state machine.
fn classify_sm(prog: &Program, scans: &[Scan], fn_idx: &HashMap<String, usize>) -> R<Vec<bool>> {
    let mut sm: Vec<bool> = prog.fns.iter().enumerate().map(|(i, f)| scans[i].base || f.name == "main").collect();
    for s in &prog.structs {
        if let Some(&fi) = s.unwind.as_ref().and_then(|u| fn_idx.get(&u.fn_name)) {
            sm[fi] = true;
        }
    }
    for s in scans {
        for n in &s.spawns {
            match fn_idx.get(n) {
                Some(&j) => sm[j] = true,
                None => return Err(format!("cgen: unsupported: spawn of unknown function `{}`", n)),
            }
        }
    }
    loop {
        let mut changed = false;
        for i in 0..sm.len() {
            if !sm[i] && scans[i].calls.iter().any(|c| fn_idx.get(c).map_or(false, |&j| sm[j])) {
                sm[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    Ok(sm)
}

/// The names of the functions the C backend runs as state machines (their frames are the scheduler's; every other function
/// runs on the C stack). A failing riverflow unwinds the resources bound in these frames only, so the interpreter asks for the
/// same set (lane 284). Empty when the classification fails (the backend then rejects the program). It classifies the program
/// `emit` classifies: without the imported functions nothing reaches (`prune_unreached`), whose spawns would otherwise make a
/// reached plain function a state machine.
pub fn state_machine_fns(prog: &Program) -> HashSet<String> {
    let pruned = prune_unreached(prog);
    let prog = pruned.as_ref().unwrap_or(prog);
    let scans = scan_fns(prog);
    let fn_idx: HashMap<String, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    match classify_sm(prog, &scans, &fn_idx) {
        Ok(sm) => prog.fns.iter().zip(sm).filter(|(_, s)| *s).map(|(f, _)| f.name.clone()).collect(),
        Err(_) => HashSet::new(),
    }
}

fn scan_block(b: &Block, s: &mut Scan) {
    for st in &b.stmts {
        match st {
            Stmt::IndexAssign { index, value, .. } => {
                scan_expr(index, s);
                scan_expr(value, s);
            }
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. } => scan_expr(value, s),
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => scan_expr(e, s),
            Stmt::While { cond, body, .. } => {
                s.loops = true;
                scan_expr(cond, s);
                scan_block(body, s);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        scan_expr(t, s);
    }
}

fn scan_expr(e: &Expr, s: &mut Scan) {
    match &e.kind {
        ExprKind::Index { base, index } => {
            scan_expr(base, s);
            scan_expr(index, s);
        }
        ExprKind::VecLit(elems) => elems.iter().for_each(|a| scan_expr(a, s)),
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Call { name, args, .. } => {
            match name.as_str() {
                "send" | "__cls_audit_send" | "recv" | "yield" | "cancel" => s.base = true,
                "tcp_accept" | "tcp_connect" | "tcp_connect_to" | "tcp_read" | "stdin_read" | "tcp_write" | "tcp_sendfile" => s.base = true,
                "race" => {
                    s.base = true;
                    for a in args {
                        if let ExprKind::Var(n) = &a.kind {
                            s.spawns.push(n.clone());
                        }
                    }
                }
                "retry" => {
                    if let Some(Expr { kind: ExprKind::Var(f), .. }) = args.first() {
                        s.calls.push(f.clone());
                    }
                }
                _ => s.calls.push(name.clone()),
            }
            for a in args {
                scan_expr(a, s);
            }
        }
        ExprKind::Spawn { name, args } => {
            s.spawns.push(name.clone());
            for a in args {
                scan_expr(a, s);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            scan_expr(lhs, s);
            scan_expr(rhs, s);
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) => scan_expr(x, s),
        ExprKind::Try(x, site) => {
            if let Some(c) = site.borrow().clone() {
                s.calls.push(c);
            }
            scan_expr(x, s);
        }
        ExprKind::If { cond, then, els } => {
            scan_expr(cond, s);
            scan_block(then, s);
            if let Some(b) = els {
                scan_block(b, s);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => scan_block(b, s),
        ExprKind::With { value, body, conv, .. } => {
            // The close error goes through `convert` as for `?` (R-OWN-12).
            if let Some(c) = conv.borrow().clone() {
                s.calls.push(c);
            }
            scan_expr(value, s);
            scan_block(body, s);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, x) in fields {
                scan_expr(x, s);
            }
        }
        ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
            for a in args {
                scan_expr(a, s);
            }
        }
        ExprKind::Field { base, .. } => scan_expr(base, s),
        ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
        ExprKind::Match { scrut, arms } => {
            scan_expr(scrut, s);
            for arm in arms {
                scan_expr(&arm.body, s);
            }
        }
        ExprKind::Decode { arg, .. } => scan_expr(arg, s),
        ExprKind::Select { arms, .. } => {
            if !arms.iter().any(|a| matches!(a.kind, SelectArmKind::Default)) {
                s.base = true;
            }
            for a in arms {
                match &a.kind {
                    SelectArmKind::Recv { chan, .. } => scan_expr(chan, s),
                    SelectArmKind::Send { chan, val } => {
                        scan_expr(chan, s);
                        scan_expr(val, s);
                    }
                    SelectArmKind::CtxDone { ctx, .. } => scan_expr(ctx, s),
                    SelectArmKind::After(ms) => scan_expr(ms, s),
                    SelectArmKind::Default => {}
                }
                scan_expr(&a.body, s);
            }
        }
        ExprKind::Method { recv, name, args, .. } => {
            if name == "join" {
                s.base = true;
            }
            scan_expr(recv, s);
            for a in args {
                scan_expr(a, s);
            }
        }
    }
}

thread_local! {
    /// `--no-restrict`: emit no `restrict` qualifier (A/B measurement of lane 021; the default is on).
    static NO_RESTRICT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Turns the `restrict` qualifier on `var` parameters off (`--no-restrict`) or back on. Per thread.
pub fn set_no_restrict(off: bool) {
    NO_RESTRICT.with(|c| c.set(off));
}

thread_local! {
    /// Lane 062 (unchecked profile, measurement only): `--no-overflow-checks` and `--no-bounds-checks`. Both default off
    /// (checks on); with either set the output carries `CAIMAN_UNCHECKED_BUILD` and the stats line says so.
    static NO_OVERFLOW_CHECKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static NO_BOUNDS_CHECKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Removes the add, sub, mul and negation overflow checks (wrapping result). Per thread.
pub fn set_no_overflow_checks(off: bool) {
    NO_OVERFLOW_CHECKS.with(|c| c.set(off));
}

/// Removes the Bytes/Slice range checks (`rt_bytes_chk`, `rt_bytes_wchk`). Per thread.
pub fn set_no_bounds_checks(off: bool) {
    NO_BOUNDS_CHECKS.with(|c| c.set(off));
}

fn no_overflow_checks() -> bool {
    NO_OVERFLOW_CHECKS.with(|c| c.get())
}

fn no_bounds_checks() -> bool {
    NO_BOUNDS_CHECKS.with(|c| c.get())
}

/// The statement for one exact-arithmetic builtin call: a failing check, or (unchecked profile) the call whose
/// result wraps and whose overflow flag is dropped.
fn ovf_stmt(call: &str) -> String {
    if no_overflow_checks() {
        format!("(void){};", call)
    } else {
        format!("if ({}) rt_fail_s(\"integer overflow\");", call)
    }
}

/// The marker line at the top of an unchecked build, empty for the default output (emit identity).
fn unchecked_marker() -> String {
    let mut kinds = Vec::new();
    if no_overflow_checks() {
        kinds.push("ovf");
    }
    if no_bounds_checks() {
        kinds.push("bnd");
    }
    if kinds.is_empty() {
        return String::new();
    }
    let k = kinds.join(",");
    format!("/* CAIMAN_UNCHECKED_BUILD: checks removed ({k}); measurement only, never a release artifact or a benchmark baseline */\n#define CAIMAN_UNCHECKED_BUILD \"{k}\"\n")
}

/// Lane 115 (B-620, DECISIONS 106.1): the big-endian access fast path. The embedded runtime keeps main's text of
/// `rt_bytes.h`; a program that calls `bytes_get_be` or `bytes_put_be` gets these replacements, so the C of every other
/// program is unchanged. Widths 1, 2, 4 and 8 are one unaligned load or store (memcpy) plus a byte swap on a
/// little-endian host (the other widths and other hosts keep the byte loop); the checks stay the same signed comparisons
/// (unsigned casts cost fannkuch 8.7 percent: gcc loses the range facts of the loop) and fail through one cold call; the
/// get helpers and the wrappers are always_inline so the width folds (always_inline on the puts costs fannkuch 8.8 percent).
const BYTES_FAST_SUBS: [(&str, &str); 8] = [
    (
        "static inline void rt_bytes_chk(rt_bytes b, int64_t off, int64_t n) {\n    if (off < 0 || n < 0 || off > b.n || n > b.n - off) rt_fail_s(\"bytes index out of range\");",
        "__attribute__((noinline, cold, noreturn, unused)) static void rt_bytes_oob(void) {\n    rt_fail_s(\"bytes index out of range\");\n    __builtin_unreachable();\n}\nstatic inline void rt_bytes_chk(rt_bytes b, int64_t off, int64_t n) {\n    if (off < 0 || n < 0 || off > b.n || n > b.n - off) rt_bytes_oob();",
    ),
    (
        "    if (off < 0 || w < 0 || off > b.n || w > rt_bytes_cap(b) - off) rt_fail_s(\"bytes index out of range\");",
        "    if (off < 0 || w < 0 || off > b.n || w > rt_bytes_cap(b) - off) rt_bytes_oob();",
    ),
    (
        "static inline uint64_t rt_bytes_be_get(rt_bytes b, int64_t off, int w) {\n    uint64_t u = 0;\n    int k;\n    rt_bytes_chk(b, off, w);\n    for (k = 0; k < w; k++) u = (u << 8) | b.p[off + k];\n",
        "#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__\n#define RT_BYTES_FAST_BE 1\n#endif\n#define RT_BYTES_AI __attribute__((always_inline))\nstatic inline RT_BYTES_AI uint64_t rt_bytes_be_get(const rt_bytes* b, int64_t off, int w) {\n    uint64_t u = 0;\n    int k;\n    rt_bytes_chk(*b, off, w);\n#ifdef RT_BYTES_FAST_BE\n    switch (w) {\n    case 1: return b->p[off];\n    case 2: { uint16_t x; memcpy(&x, b->p + off, 2); return __builtin_bswap16(x); }\n    case 4: { uint32_t x; memcpy(&x, b->p + off, 4); return __builtin_bswap32(x); }\n    case 8: { uint64_t x; memcpy(&x, b->p + off, 8); return __builtin_bswap64(x); }\n    default: break;\n    }\n#endif\n    for (k = 0; k < w; k++) u = (u << 8) | b->p[off + k];\n",
    ),
    (
        "    rt_bytes_wext(b, off, w);\n    for (k = 0; k < w; k++) b->p[off + k] = (uint8_t)(u >> (8 * (w - 1 - k)));",
        "    rt_bytes_wext(b, off, w);\n#ifdef RT_BYTES_FAST_BE\n    switch (w) {\n    case 1: b->p[off] = (uint8_t)u; return;\n    case 2: { uint16_t x = __builtin_bswap16((uint16_t)u); memcpy(b->p + off, &x, 2); return; }\n    case 4: { uint32_t x = __builtin_bswap32((uint32_t)u); memcpy(b->p + off, &x, 4); return; }\n    case 8: { uint64_t x = __builtin_bswap64(u); memcpy(b->p + off, &x, 8); return; }\n    default: break;\n    }\n#endif\n    for (k = 0; k < w; k++) b->p[off + k] = (uint8_t)(u >> (8 * (w - 1 - k)));",
    ),
    (
        "static inline int64_t rt_bytes_get_be(rt_bytes b, int64_t off, int64_t w) {\n    if (w < 1 || w > 8) rt_fail_s(\"bytes width out of range\");\n    return (int64_t)rt_bytes_be_get(b, off, (int)w);",
        "static inline RT_BYTES_AI int64_t rt_bytes_get_be(const rt_bytes* b, int64_t off, int64_t w) {\n    if (w < 1 || w > 8) rt_fail_s(\"bytes width out of range\");\n    return (int64_t)rt_bytes_be_get(b, off, (int)w);",
    ),
    ("    return (int16_t)(uint16_t)rt_bytes_be_get(b, off, 2);", "    return (int16_t)(uint16_t)rt_bytes_be_get(&b, off, 2);"),
    ("    return (int32_t)(uint32_t)rt_bytes_be_get(b, off, 4);", "    return (int32_t)(uint32_t)rt_bytes_be_get(&b, off, 4);"),
    ("    return (int64_t)rt_bytes_be_get(b, off, 8);", "    return (int64_t)rt_bytes_be_get(&b, off, 8);"),
];

const BYTES_FAST_NAMES: [&str; 8] = [
    "bytes_fast: rt_bytes_chk",
    "bytes_fast: rt_bytes_wchk",
    "bytes_fast: rt_bytes_be_get",
    "bytes_fast: rt_bytes_be_put",
    "bytes_fast: rt_bytes_get_be",
    "bytes_fast: rt_bytes_get_i16",
    "bytes_fast: rt_bytes_get_i32",
    "bytes_fast: rt_bytes_get_i64",
];

/// True when the emitted user C calls the big-endian get or put (the programs that take `BYTES_FAST_SUBS`).
fn uses_be_access(user: &str) -> bool {
    user.contains("rt_bytes_get_be(") || user.contains("rt_bytes_put_be(")
}

/// The runtime text for the current flags: the embedded text itself by default (with `BYTES_FAST_SUBS` when `fast`); with
/// `--no-bounds-checks` the two range checks are removed, and with either unchecked flag the stats line starts with
/// `unchecked=<kinds>`.
fn checked_runtime(rt: &'static str, fast: bool) -> std::borrow::Cow<'static, str> {
    let base = checked_runtime_text(rt, fast);
    let base = match STACK_MB.with(|c| c.get()) {
        Some(mb) => std::borrow::Cow::Owned(format!("#define RT_STACK_MB_DEFAULT {}\n{}", mb, base)),
        None => base,
    };
    if RUNNER_UNITS.with(|c| c.get()) {
        // `emit_for_runner` has checked this text before it set the flag (B-751), so the patch cannot fail here
        std::borrow::Cow::Owned(runner_counters(&base).unwrap_or_else(|m| unreachable!("runner counters: no match for {}", m.join(", "))))
    } else {
        base
    }
}

/// The runner's build (lane 144 R4): the stats line reports the counters of the test, not of the process. The snapshot
/// (`rt_unit_snapshot`, called before the user program) keeps the counts at its start, and the line prints the
/// differences; the peak restarts at the live bytes of the snapshot, so `peak_live_bytes` is the highest level the test
/// reached above its start. Other counters (bytes_copied, bytes_zeroed, dispatches, ...) stay whole-process.
///
/// Lane 321 (B-751): the patch is a set of string replacements of the runtime text. A text that lacks an anchor makes the
/// function return the short names of every anchor it cannot find (in the order of `runner_patterns`), so a runtime edit
/// that breaks the patch is one error naming all of them; `emit_for_runner` checks the texts before a runner build starts.
fn runner_counters(text: &str) -> Result<String, Vec<String>> {
    let mut missing: Vec<String> = Vec::new();
    for (name, pattern) in [("rt_stats_report values", RC_FROM), ("rt_stats_report", RC_ANCHOR), ("rt_main start", RC_START)] {
        if !text.contains(pattern) {
            missing.push(name.to_string());
        }
    }
    let mut t = text.replacen(RC_FROM, RC_TO, 1).replacen(RC_START, "    rt_cur = 0;\n    rt_unit_snapshot();\n    if (rt_tracing()) {", 1);
    for (name, from, to) in RC_QUIET.iter() {
        if t.contains(from) {
            t = t.replacen(from, to, 1);
        } else {
            missing.push(name.to_string());
        }
    }
    if !missing.is_empty() {
        return Err(missing);
    }
    Ok(t.replacen(RC_ANCHOR, &format!("{}{}", UNIT_COUNTERS, RC_ANCHOR), 1))
}

// Lane 373: RC_FROM and RC_TO are the lines of the macro RT_STATS_FILL (runtime/rt_stats.h), which the report, `rt_stats_fill` and
// `rt_stat_get` all expand, so a test that reads `runtime_stat` sees the same differences as its stats line. The counters are
// declared before the macro (RC_ANCHOR), because `rt_stats_fill` expands it.
const RC_FROM: &str = "    (vals)[0] = rt_st_allocs; (vals)[1] = rt_st_frees; (vals)[2] = rt_st_live; \\\n    (vals)[3] = rt_st_bytes_new; (vals)[4] = rt_st_peak_bytes;";
const RC_TO: &str = "    (vals)[0] = rt_ub_delta(rt_st_allocs, rt_ub_allocs); (vals)[1] = rt_ub_delta(rt_st_frees, rt_ub_frees); (vals)[2] = rt_ub_delta(rt_st_live, rt_ub_live); \\\n    (vals)[3] = rt_ub_delta(rt_st_bytes_new, rt_ub_bytes_new); (vals)[4] = rt_ub_delta(rt_st_peak_bytes, rt_ub_live_bytes);";
const RC_ANCHOR: &str = "#define RT_STATS_FILL(vals)";
const RC_START: &str = "    rt_cur = 0;\n    if (rt_tracing()) {";
/// The runtime's own bookkeeping is not the test's: the trace buffers (rt_b_bytes, rt_buf_free; CAIMAN_TRACE is on in
/// the runner) and the result block of the unit's root task are not counted (rt_st_quiet, see UNIT_COUNTERS). Each pair
/// has a short name, which an error of `runner_counters` uses.
const RC_QUIET: [(&str, &str, &str); 9] = [
    ("rt_stat_alloc_z", "static inline void rt_stat_alloc_z(size_t n, size_t zbytes, int is_bytes, int site) {\n", "static int rt_st_quiet = 1; /* lane 144 R4: nothing before the snapshot is counted, and the runtime's own bookkeeping is not */\nstatic inline void rt_stat_alloc_z(size_t n, size_t zbytes, int is_bytes, int site) {\n    if (rt_st_quiet) return;\n"),
    ("rt_stat_free", "static inline void rt_stat_free(size_t n) {\n", "static inline void rt_stat_free(size_t n) {\n    if (rt_st_quiet) return;\n"),
    ("rt_buf_free", "static inline void rt_buf_free(rt_buf* m) {\n    if (m->p != NULL) rt_free_block(m->p);", "static inline void rt_buf_free(rt_buf* m) {\n    rt_st_quiet++;\n    if (m->p != NULL) rt_free_block(m->p);\n    rt_st_quiet--;"),
    ("rt_b_bytes", "        np = (char*)rt_alloc(nc);\n        if (b->n > 0) memcpy(np, b->p, b->n);\n        if (b->p != NULL) rt_free_block(b->p);", "        rt_st_quiet++;\n        np = (char*)rt_alloc(nc);\n        if (b->n > 0) memcpy(np, b->p, b->n);\n        if (b->p != NULL) rt_free_block(b->p);\n        rt_st_quiet--;"),
    ("rt_main result", "t->result = rt_alloc(top->retsz);", "rt_st_quiet++; t->result = rt_alloc(top->retsz); rt_st_quiet--;"),
    // the root task's frame (task 0, allocated before the snapshot); a riverflow's frame is counted as usual
    ("rt_frame_free", "rt_frame_free(top);\n                    return STEP_FINISHED;", "if (me == 0) rt_st_quiet++; rt_frame_free(top); if (me == 0) rt_st_quiet--;\n                    return STEP_FINISHED;"),
    // the stub's response (rt_net_call) is a Bytes buffer handed to the program: it was made quietly by rt_b_bytes,
    // so it is counted once here, as the allocation the program's free will match
    ("rt_net_call", "    s.p = m.p;\n    s.n = m.n;\n    s.h = NULL;\n    return s;", "    s.p = m.p;\n    s.n = m.n;\n    s.h = NULL;\n    rt_stat_alloc(m.cap, 0, 1, RT_SITE_BLOCK);\n    return s;"),
    ("rt_reclaim_all", "    if (t->result != NULL) rt_free_block(t->result);", "    if (t->result != NULL) { rt_st_quiet++; rt_free_block(t->result); rt_st_quiet--; }"),
    ("rt_slot_push", "    else if (t->nslots == t->capslots) {\n        int nc = t->capslots * 2;\n        rt_slot* ns = (rt_slot*)rt_alloc(sizeof(rt_slot) * (size_t)nc);\n        if (t->nslots > 0) memcpy(ns, t->slots, sizeof(rt_slot) * (size_t)t->nslots);\n        if (t->slots != t->slots_inl) rt_free_block(t->slots);\n        t->slots = ns; t->capslots = nc;\n    }", "    else if (t->nslots == t->capslots) {\n        if (t == rt_tasks[0]) rt_st_quiet++;\n        int nc = t->capslots * 2;\n        rt_slot* ns = (rt_slot*)rt_alloc(sizeof(rt_slot) * (size_t)nc);\n        if (t->nslots > 0) memcpy(ns, t->slots, sizeof(rt_slot) * (size_t)t->nslots);\n        if (t->slots != t->slots_inl) rt_free_block(t->slots);\n        t->slots = ns; t->capslots = nc;\n        if (t == rt_tasks[0]) rt_st_quiet--;\n    }"),
];

/// Every pattern of `runner_counters` with its short name, in the order the function reports them.
#[cfg(test)]
fn runner_patterns() -> Vec<(&'static str, &'static str)> {
    let mut v = vec![("rt_stats_report values", RC_FROM), ("rt_stats_report", RC_ANCHOR), ("rt_main start", RC_START)];
    v.extend(RC_QUIET.iter().map(|(n, f, _)| (*n, *f)));
    v
}

/// The runner's counters (lane 144 R4, see `runner_counters`): the snapshot, the difference, and the peak restart.
/// Lane 445 (B-831): the box of a `Cell` value. `rt_cell_box(old, n, drop)` is a block of `n` bytes made by `rt_alloc` and linked into
/// the block list of the arena that owns the box `old` (its header names the arena), without a charge: `rt_arena_free` frees it with
/// the arena. Lane 887 (option D, DECISIONS 117.445): `drop` (a `cbox` helper, or NULL) is the release of the box's content, registered
/// with that arena by `rt_arena_on_free` and run by `rt_arena_free` before the box is freed, so the content of a replaced box lives
/// until its arena ends (a copy of the holder keeps reading it). `rt_cell_box_in(h, n, drop)` is the same for the arena handle `h` (the
/// box `new_in` makes). Emitted only by a program that has a Cell (`uses_cell`).
const RUNTIME_PAR_THREADS: &str = r#"
static inline int64_t rt_par_threads(void) {
    const char* s = getenv("CAIMAN_PAR_THREADS");
    if (!s || !*s) return 1;
    char* end = NULL;
    long v = strtol(s, &end, 10);
    if (end == s || v < 1) return 1;
    return (int64_t)v;
}
"#;

const RUNTIME_CELL: &str = r#"
static inline void rt_cell_link(rt_arena* a, void* p) {
    rt_blk* b = (rt_blk*)p - 1;
#ifdef RT_ARENA_GUARD
    if ((void*)a == RT_ARENA_DEAD) rt_fail_s("arena used after its block ended");
#endif
    if (a == NULL) return;
    b->arena = a;
    b->anext = a->blocks;
    a->blocks = b;
}
static inline void* rt_cell_box(void* old, size_t n, void (*drop)(void*)) {
    void* p = rt_alloc(n);
    rt_arena* a = old != NULL ? (rt_arena*)((rt_blk*)old - 1)->arena : NULL;
    rt_cell_link(a, p);
    if (a != NULL && drop != NULL) rt_arena_on_free(a, p, drop);
    return p;
}
static inline void* rt_cell_box_in(int64_t h, size_t n, void (*drop)(void*)) {
    void* p = rt_alloc(n);
    rt_arena* a = (rt_arena*)(intptr_t)h;
    rt_cell_link(a, p);
    if (a != NULL && drop != NULL) rt_arena_on_free(a, p, drop);
    return p;
}
"#;

const UNIT_COUNTERS: &str = "static uint64_t rt_ub_allocs = 0, rt_ub_frees = 0, rt_ub_live = 0, rt_ub_bytes_new = 0, rt_ub_live_bytes = 0;
static uint64_t rt_ub_delta(uint64_t now, uint64_t at) { return now >= at ? now - at : 0; }
static void rt_unit_snapshot(void) {
    rt_ub_allocs = rt_st_allocs; rt_ub_frees = rt_st_frees; rt_ub_live = rt_st_live;
    rt_ub_bytes_new = rt_st_bytes_new; rt_ub_live_bytes = rt_st_live_bytes;
    rt_st_peak_bytes = rt_st_live_bytes;
    rt_st_quiet = 0;
}
";

fn try_checked_runtime_text<'a>(rt: &'a str, fast: bool) -> Result<std::borrow::Cow<'a, str>, Vec<String>> {
    let marker = unchecked_marker();
    if !fast && marker.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(rt));
    }
    let mut missing: Vec<String> = Vec::new();
    let mut t = rt.to_string();
    let mut fast_chk_matched = false;
    let mut fast_wchk_matched = false;
    if fast {
        for (i, ((from, to), name)) in BYTES_FAST_SUBS.iter().zip(BYTES_FAST_NAMES.iter()).enumerate() {
            if t.contains(from) {
                t = t.replacen(from, to, 1);
                if i == 0 {
                    fast_chk_matched = true;
                } else if i == 1 {
                    fast_wchk_matched = true;
                }
            } else {
                missing.push((*name).to_string());
            }
        }
    }
    if !marker.is_empty() {
        let mut sub = |name: &str, from: &str, to: &str| {
            if t.contains(from) {
                t = t.replacen(from, to, 1);
            } else {
                missing.push(name.to_string());
            }
        };
        if no_bounds_checks() {
            let oob_chk = if fast && fast_chk_matched { "rt_bytes_oob();" } else { "rt_fail_s(\"bytes index out of range\");" };
            let oob_wchk = if fast && fast_wchk_matched { "rt_bytes_oob();" } else { "rt_fail_s(\"bytes index out of range\");" };
            sub(
                "unchecked: rt_bytes_chk",
                &format!("if (off < 0 || n < 0 || off > b.n || n > b.n - off) {}", oob_chk),
                "(void)b; (void)off; (void)n;",
            );
            sub(
                "unchecked: rt_bytes_wchk",
                &format!("if (off < 0 || w < 0 || off > b.n || w > rt_bytes_cap(b) - off) {}", oob_wchk),
                "(void)b; (void)off; (void)w;",
            );
        }
        let kinds = marker.split("CAIMAN_UNCHECKED_BUILD \"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("").to_string();
        sub("unchecked: stats line", "{\"stats: allocs=\"", &format!("{{\"stats: unchecked={} allocs=\"", kinds));
        sub("unchecked: stats buf", "char buf[2048];", "char buf[2176];");
        // the stats record (lane 209) says so too; the checked text never names the unchecked mark (tools/unchecked_guard.py)
        sub(
            "unchecked: stats schema",
            r#""{\"schema\":\"caiman-stats/1\",\"shard\":0";"#,
            &format!(r#""{{\"schema\":\"caiman-stats/1\",\"unchecked\":\"{}\",\"shard\":0";"#, kinds),
        );
    }
    if !missing.is_empty() {
        return Err(missing);
    }
    // The arena guard (runtime/rt_pool.h, RT_ARENA_GUARD) is a check too: the bounds-unchecked build turns it off with the
    // bounds checks, since gcc then warns (-Werror=stringop-overflow) on the unchecked write of a NULL Bytes.
    let guard_off = if !marker.is_empty() && no_bounds_checks() { "#define RT_NO_ARENA_GUARD 1\n" } else { "" };
    Ok(std::borrow::Cow::Owned(format!("{}{}{}", marker, guard_off, t)))
}

fn checked_runtime_text(rt: &'static str, fast: bool) -> std::borrow::Cow<'static, str> {
    let text = try_checked_runtime_text(rt, fast).unwrap_or_else(|missing| {
        panic!("cgen: runtime text changed, no match for: {}", missing.join(", "));
    });
    // Preserve the end anchors in the Darwin LeakSanitizer suppression string
    // while keeping the emitted source within the C basic character set.
    if text.contains(r"$\n") {
        std::borrow::Cow::Owned(text.replace(r"$\n", r"\044\n"))
    } else {
        text
    }
}

thread_local! {
    /// Lane 051: the map from a line of the include-expanded source to (file, line in file); empty when unknown.
    static SRC_MAP: std::cell::RefCell<crate::allocs::LineMap> = const { std::cell::RefCell::new(Vec::new()) };
    /// `--no-line`: emit no `#line` directives (names stay readable). The default is on.
    static NO_LINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Lane 221 (DECISIONS 116.183 D2/D7): the `header` of each `[foreign.X]` section of the program's packages, in order.
    static FOREIGN_HEADERS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// `(lib_name, header)` pairs from `[foreign.X]` sections, filtered after pruning in `foreign_includes_for`.
    static FOREIGN_LIB_HEADERS: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Lane 393 (B-478, DECISIONS 117.393 D5): the `stack_mb` of the entry package's manifest. When set, one
    /// `#define RT_STACK_MB_DEFAULT <N>` goes ahead of the runtime text (the runtime guards its own 128).
    static STACK_MB: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// Lane 395 (DECISIONS 103.8, `--debug-heap`): `emit_profile` also defines `RT_DEBUG_HEAP` and writes the mark of the build.
    static DEBUG_HEAP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Sets the source map that names functions (`<file>__<fn>`) and drives `#line`. Per thread.
pub fn set_source_map(map: crate::allocs::LineMap) {
    SRC_MAP.with(|m| *m.borrow_mut() = map);
}

/// Lane 221 (DECISIONS 116.183 D2/D7): the headers the foreign block `#include`s before the generated prototypes, so cc checks
/// each one against its library's declarations. The `header` of each `[foreign.X]` section of the program's packages, in
/// order; main.rs sets it. Per thread.
#[cfg_attr(not(test), allow(dead_code))]
pub fn set_foreign_headers(headers: Vec<String>) {
    FOREIGN_LIB_HEADERS.with(|h| h.borrow_mut().clear());
    FOREIGN_HEADERS.with(|h| *h.borrow_mut() = headers);
}

/// Sets `(lib_name, header)` pairs from `[foreign.X]` manifest sections so `cgen` emits `#include <header>` only
/// for libraries referenced by surviving `@foreign` functions/handles after pruning.
pub fn set_foreign_lib_headers(headers: Vec<(String, String)>) {
    FOREIGN_HEADERS.with(|h| h.borrow_mut().clear());
    FOREIGN_LIB_HEADERS.with(|h| *h.borrow_mut() = headers);
}

/// Lane 393 (B-478, DECISIONS 117.393 D5): the C stack budget in MiB from the manifest of the entry package, or `None`. main.rs
/// sets it after each load, so the previous program's value never stays. Per thread.
pub fn set_stack_mb(mb: Option<u32>) {
    STACK_MB.with(|c| c.set(mb));
}

/// Lane 395 (B-487, DECISIONS 103.8): the debug-heap profile (`--debug-heap`, with the allocation profile's site numbering): per-block
/// records and a heap dump. Per thread; `emit_profile` keeps its signature.
pub fn set_debug_heap(on: bool) {
    DEBUG_HEAP.with(|d| d.set(on));
}

/// Turns `#line` directives off (`--no-line`) or back on. Per thread.
pub fn set_no_line(off: bool) {
    NO_LINE.with(|c| c.set(off));
}

/// The (file, line) of a line of the expanded source, when a source map is set.
fn src_pos(line: usize) -> Option<(std::rc::Rc<str>, usize)> {
    SRC_MAP.with(|m| line.checked_sub(1).and_then(|i| m.borrow().get(i).cloned()))
}

/// `#line N "file"` for a line of the expanded source (empty without a map or with `--no-line`).
fn line_directive(line: usize) -> String {
    if NO_LINE.with(|c| c.get()) {
        return String::new();
    }
    match src_pos(line) {
        Some((f, n)) => format!("#line {} \"{}\"", n, c_escape(&f)),
        None => String::new(),
    }
}

/// The module part of a C name (lane 051): the source file without `.cm`, every run of non-alphanumerics as one `_`.
fn module_part(line: usize) -> String {
    let file = match src_pos(line) {
        Some((f, _)) => f.to_string(),
        None => return "cm".to_string(),
    };
    let stem = file.strip_suffix(".cm").unwrap_or(&file);
    let mut m = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            m.push(c);
        } else if !m.ends_with('_') {
            m.push('_');
        }
    }
    let m = m.trim_matches('_').to_string();
    if m.is_empty() || m.starts_with(|c: char| c.is_ascii_digit()) { format!("m{}", m) } else { m }
}

/// A short stable hash (5 hex digits, FNV-1a) of a string, for the `__i<hash>` suffix.
fn short_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("i{:05x}", (h >> 20) & 0xfffff)
}

/// The C name of each function (lane 051, docs/design/PLATFORM.md "C names"): `<module>__<fn>`, longer than 56 characters cut and
/// hashed. The state-machine halves add `_new`, `_step`, `_drop` and `_frame`. A function whose names would meet
/// another function's, or a name of the runtime, gets `__i<hash>` of its module and name, never a counter.
fn mangle_names(fns: &[FnInfo]) -> Vec<String> {
    let mut base: Vec<String> = fns
        .iter()
        .map(|f| {
            // An `impl Convert[A, B]` function is named `convert[A,B]`: every other character becomes one `_`.
            let mut name = String::new();
            for c in f.def.name.chars() {
                if c.is_ascii_alphanumeric() || c == '_' {
                    name.push(c);
                } else if !name.ends_with('_') {
                    name.push('_');
                }
            }
            let name = &name.trim_end_matches('_').to_string();
            let m = module_part(f.def.line);
            let n = format!("{}__{}", m, name);
            if n.len() <= 56 {
                return n;
            }
            // Too long: keep the function name (cut at 40), the end of the module (the file stem) in what is left, and the hash.
            let name = &name[..name.len().min(40)];
            let room = 54usize.saturating_sub(name.len()).max(4).min(m.len());
            let m = m[m.len() - room..].trim_start_matches('_');
            let m = if m.is_empty() || m.starts_with(|c: char| c.is_ascii_digit()) { format!("m{}", m) } else { m.to_string() };
            format!("{}__{}__{}", m, name, short_hash(&n))
        })
        .collect();
    let rt: HashSet<&str> = runtime().split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
    let idents = |b: &str| -> [String; 5] {
        [b.to_string(), format!("{}_new", b), format!("{}_step", b), format!("{}_drop", b), format!("{}_frame", b)]
    };
    for _ in 0..4 {
        let mut count: HashMap<String, usize> = HashMap::new();
        for b in &base {
            for id in idents(b) {
                *count.entry(id).or_insert(0) += 1;
            }
        }
        let mut changed = false;
        for (i, b) in base.iter_mut().enumerate() {
            if idents(b).iter().any(|id| count[id] > 1 || rt.contains(id.as_str())) {
                let stem = match b.rsplit_once("__i") {
                    Some((head, h)) if h.len() == 5 && h.chars().all(|c| c.is_ascii_hexdigit()) => head.to_string(),
                    _ => b.clone(),
                };
                *b = format!("{}__{}", stem, short_hash(&format!("{}::{}::{}", b, module_part(fns[i].def.line), fns[i].def.name)));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    base
}

/// Deterministic, collision-free C identifier suffix map (B-864): replaces non-`[A-Za-z0-9_]` characters (such as `$`)
/// with `_`, preserves valid `[A-Za-z0-9_]+` names with no collision verbatim, and disambiguates collisions (`a$P` vs `a_P`)
/// with `__{short_hash(orig)}`.
fn mangle_ident_map<'a>(names: impl IntoIterator<Item = &'a str>) -> HashMap<String, String> {
    let origs: Vec<String> = names.into_iter().collect::<std::collections::BTreeSet<&str>>().into_iter().map(str::to_string).collect();
    let sanitize = |s: &str| -> String {
        let mut name = String::new();
        for c in s.chars() {
            if c == '$' && s.starts_with(char::is_uppercase) && !s.ends_with("$dyn") {
                name.push_str("__");
            } else {
                name.push(if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' });
            }
        }
        name
    };
    let mut cur: Vec<String> = origs.iter().map(|n| sanitize(n)).collect();
    for round in 0..4 {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for c in &cur {
            *counts.entry(c.clone()).or_insert(0) += 1;
        }
        let mut changed = false;
        for (i, c) in cur.iter_mut().enumerate() {
            if counts[c] > 1 {
                let base = sanitize(&origs[i]);
                let seed = if round == 0 { origs[i].clone() } else { format!("{}::{}", origs[i], c) };
                *c = format!("{}__{}", base, short_hash(&seed));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    origs.into_iter().zip(cur).collect()
}

/// Lane 070, the classification rule: a function that is a state machine only because the scheduler needs a frame for it
/// (`main`, or the on_unwind function of a resource type: `root`) is emitted as a plain body behind a trivial step wrapper
/// when it has no suspend point: no channel, tcp, `race`, `yield`, `cancel` or `join` operation (`Scan::base`), no spawn,
/// no call to a state machine (a call to a plain function, a `retry` of one, or a `?` that calls one is fine), and it is not
/// on a call cycle. Any other function that is a state machine has a suspend point, is a spawn target, or calls one of
/// those, so it stays a state machine (and a spawn target is `sm` through `Scan::spawns` in the caller's scan).
fn qualifies_wrap(i: usize, scans: &[Scan], sm: &[bool], rec: &[bool], callees: &[Vec<usize>], root: bool) -> bool {
    root && !scans[i].base && scans[i].spawns.is_empty() && !rec[i] && callees[i].iter().all(|&j| j != i && !sm[j])
}

/// Which functions are plain, not state machines (lane 065, probe (e)). This is the classification the emitter makes
/// in `Cg::build` (suspend, cancel, join, `main`, spawn targets, `on_unwind` functions, and every caller of one), read
/// by the interpreter too, so both engines agree on which mutual tail calls are lowered.
pub(crate) fn plain_fns(prog: &Program) -> Vec<bool> {
    let scans: Vec<Scan> = prog
        .fns
        .iter()
        .map(|f| {
            let mut s = Scan::default();
            if crate::types::is_foreign_blocking(f) {
                s.base = true;
            } else {
                scan_block(&f.body, &mut s);
            }
            s
        })
        .collect();
    let idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let mut sm: Vec<bool> = prog.fns.iter().enumerate().map(|(i, f)| scans[i].base || f.name == "main").collect();
    for s in &prog.structs {
        if let Some(u) = &s.unwind {
            if let Some(&i) = idx.get(u.fn_name.as_str()) {
                sm[i] = true;
            }
        }
    }
    for s in &scans {
        for n in &s.spawns {
            if let Some(&j) = idx.get(n.as_str()) {
                sm[j] = true;
            }
        }
    }
    loop {
        let mut changed = false;
        for i in 0..sm.len() {
            if !sm[i] && scans[i].calls.iter().any(|c| idx.get(c.as_str()).map_or(false, |&j| sm[j])) {
                sm[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    sm.iter().map(|b| !b).collect()
}

/// Lane 192 (A5, B-096): `CAIMAN_TREE_SHAKE=0` keeps every imported function (the A/B switch of `prune_unreached`).
fn tree_shake_on() -> bool {
    std::env::var("CAIMAN_TREE_SHAKE").map_or(true, |v| v != "0")
}

/// Library-mode tree-shaking (`B-2389`, lane 184; upgraded in `B-2487`): roots ONLY at `@export` functions and
/// transitively reachable helpers/types/statics/unwinders (`rodata_lib::prune_export_reachable`).
pub(crate) fn prune_unreached_lib(prog: &Program) -> Option<Program> {
    crate::rodata_lib::prune_export_reachable(prog)
}

/// Lane 192 (A5, B-096): `prog` without the imported functions that nothing reaches. None = emit `prog` as it is (one file,
/// nothing to drop, or the switch is off), so a program with no import has the same C. The roots are the entry file's
/// functions, `main`, and the `on_unwind` function of each struct; the edges are the names `scan_block` records, which
/// `Cg::new` looks up. A name it cannot find is an error at emit, so a missed edge is loud.
pub(crate) fn prune_unreached(prog: &Program) -> Option<Program> {
    // An explicitly wired binary can have several alternative roots in one
    // file. Preserve exported interfaces but emit only the selected adapters.
    let wired = prog.fns.iter().any(|f| f.name=="main")
        && prog.fns.iter().any(|f|f.attrs.iter().any(|a|a.name=="wire_root"));
    if (prog.imported_from == 0 && !wired) || !tree_shake_on() {
        return None;
    }
    fn mark(i: usize, keep: &mut [bool], work: &mut Vec<usize>) {
        if !keep[i] {
            keep[i] = true;
            work.push(i);
        }
    }
    let idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let (mut keep, mut work) = (vec![false; prog.fns.len()], Vec::new());
    for (i, f) in prog.fns.iter().enumerate() {
        if f.name == "main" || f.export_attr().is_some()
            || (!wired && f.line < prog.imported_from) {
            mark(i, &mut keep, &mut work);
        }
    }
    for u in prog.structs.iter().filter_map(|s| s.unwind.as_ref()) {
        if let Some(&i) = idx.get(u.fn_name.as_str()) {
            mark(i, &mut keep, &mut work);
        }
    }
    while let Some(i) = work.pop() {
        let mut sc = Scan::default();
        scan_block(&prog.fns[i].body, &mut sc);
        for n in sc.calls.iter().chain(sc.spawns.iter()) {
            if let Some(&j) = idx.get(n.as_str()) {
                mark(j, &mut keep, &mut work);
            }
        }
    }
    if keep.iter().all(|k| *k) {
        return None;
    }
    let mut out = prog.clone();
    let mut it = keep.into_iter();
    out.fns.retain(|_| it.next().unwrap_or(true));
    Some(out)
}

thread_local! {
    /// The runner's build (`emit_for_runner`, lane 144 R2): the entry starts the in-process counters (`rt_perf_begin`).
    /// Off for every other emission, so their C text does not change.
    static PERF_COUNTERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The runner's build (lane 144 R3): `__unit` writes its typed record and the unit channel's C is added (`UNIT_BLOCK`).
    static RUNNER_UNITS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The `--rate` bench build (lane 050): the open-loop rate runtime is added after the runtime. Off for every other emission.
    static BENCH_RATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The C that the runner's build adds for `__unit` (lane 144 R3): one record per call, the fields `<len>:<bytes>` back to
/// back and a `\n` at the end, appended to the file named by CAIMAN_UNIT_OUT (nothing when it is unset). A Str value is
/// quoted with the escapes of interp.rs `quote_text`; any other value is formatted as `print` formats it.
const UNIT_BLOCK: &str = r#"
#include <stdio.h>
#include <stdlib.h>
static rt_buf rt_unit_rec;
static void rt_unit_begin(void) { rt_unit_rec.n = 0; }
static void rt_unit_put(const char* p, size_t n) {
    char tmp[32];
    int k = snprintf(tmp, sizeof tmp, "%lu:", (unsigned long)n);
    rt_b_bytes(&rt_unit_rec, tmp, (size_t)k);
    rt_b_bytes(&rt_unit_rec, p, n);
}
static void rt_unit_put_str(rt_str s) { rt_unit_put(s.p, s.n); }
static void rt_unit_put_sb(void) { rt_unit_put(rt_sb.p, rt_sb.n); }
static void rt_unit_put_int(int64_t v) {
    rt_sb_reset();
    rt_b_int(&rt_sb, v);
    rt_unit_put_sb();
}
static void rt_unit_qstr(rt_buf* b, rt_str s) {
    size_t i;
    rt_b_bytes(b, "\"", 1);
    for (i = 0; i < s.n; i++) {
        char c = s.p[i];
        switch (c) {
        case '\\': rt_b_bytes(b, "\\\\", 2); break;
        case '"': rt_b_bytes(b, "\\\"", 2); break;
        case '\n': rt_b_bytes(b, "\\n", 2); break;
        case '\r': rt_b_bytes(b, "\\r", 2); break;
        case '\t': rt_b_bytes(b, "\\t", 2); break;
        default: rt_b_bytes(b, &c, 1);
        }
    }
    rt_b_bytes(b, "\"", 1);
}
static void rt_unit_end(void) {
    const char* path = getenv("CAIMAN_UNIT_OUT");
    FILE* f;
    if (path != NULL && path[0] != '\0') {
        rt_b_bytes(&rt_unit_rec, "\n", 1);
        f = fopen(path, "ab");
        if (f != NULL) {
            fwrite(rt_unit_rec.p, 1, rt_unit_rec.n, f);
            fclose(f);
        }
    }
    rt_unit_rec.n = 0;
}
"#;

/// The C that the runner's build adds: the in-process instruction and cycle counters, started just before the user's
/// entry. They are opened only when the run has `CAIMAN_PERF=1` (set by `caiman-proto test --perf`), in user space
/// (exclude_kernel, exclude_hv), and printed at exit as a second `stats:` line `instructions=N cycles=N`. If the kernel
/// refuses the counters, nothing is printed and the fields stay null.
const PERF_BLOCK: &str = r#"
#if defined(__linux__)
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <unistd.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <linux/perf_event.h>
static int rt_pf_fd[2] = {-1, -1};
static void rt_perf_report(void) {
    uint64_t v[2];
    char b[160];
    int n, i;
    if (rt_pf_fd[0] < 0 || rt_pf_fd[1] < 0) return;
    for (i = 0; i < 2; i++) {
        ioctl(rt_pf_fd[i], PERF_EVENT_IOC_DISABLE, 0);
        if (read(rt_pf_fd[i], &v[i], sizeof v[i]) != (ssize_t)sizeof v[i]) return;
    }
    n = snprintf(b, sizeof b, "stats: instructions=%llu cycles=%llu\n", (unsigned long long)v[0], (unsigned long long)v[1]);
    if (n > 0) { if (write(2, b, (size_t)n) < 0) { } }
}
static void rt_perf_begin(void) {
    const char* e = getenv("CAIMAN_PERF");
    struct perf_event_attr a;
    int i;
    if (e == NULL || strcmp(e, "1") != 0) return;
    for (i = 0; i < 2; i++) {
        memset(&a, 0, sizeof a);
        a.size = sizeof a;
        a.type = PERF_TYPE_HARDWARE;
        a.config = i == 0 ? PERF_COUNT_HW_INSTRUCTIONS : PERF_COUNT_HW_CPU_CYCLES;
        a.disabled = 1;
        a.exclude_kernel = 1;
        a.exclude_hv = 1;
        rt_pf_fd[i] = (int)syscall(SYS_perf_event_open, &a, 0, -1, -1, 0);
        if (rt_pf_fd[i] < 0) return;
    }
    for (i = 0; i < 2; i++) {
        ioctl(rt_pf_fd[i], PERF_EVENT_IOC_RESET, 0);
        ioctl(rt_pf_fd[i], PERF_EVENT_IOC_ENABLE, 0);
    }
    atexit(rt_perf_report);
}
#else
static void rt_perf_begin(void) {}
#endif
"#;

/// The entry with the counters (runner's build only): the block above, and `rt_perf_begin()` before the call that runs
/// the user's program. Any other entry text is returned as it is.
fn perf_main(main_fn: String) -> String {
    if !PERF_COUNTERS.with(|c| c.get()) {
        return main_fn;
    }
    let call = "    return rt_main_big(";
    if !main_fn.contains(call) {
        return main_fn;
    }
    format!("{}{}", PERF_BLOCK, main_fn.replacen(call, &format!("    rt_perf_begin();\n{}", call), 1))
}

/// Emit the C file of the test runner's build (`caiman-proto test`, lane 144 R2): the same program with the in-process
/// perf counters of `CAIMAN_PERF` added to its entry. The default `emit` is unchanged.
pub fn emit_for_runner(prog: &Program) -> R<String> {
    emit_for_runner_over(prog, &runner_runtime_texts())
}

/// Every runtime text a runner build can hand to `checked_runtime`: `runtime()` and `runtime_prof()`, each with `fast` off
/// and on (`fast` is known only after the user C is built). The `fast` text is left out when the bytes fast path no longer
/// matches the runtime: that build keeps the assert of `checked_runtime_text`, as before.
fn runner_runtime_texts() -> Vec<String> {
    let mut v = Vec::new();
    for rt in [runtime(), runtime_prof()] {
        v.push(checked_runtime_text(rt, false).into_owned());
        if BYTES_FAST_SUBS.iter().all(|(from, _)| rt.contains(from)) {
            v.push(checked_runtime_text(rt, true).into_owned());
        }
    }
    v
}

/// `emit_for_runner` over the given runtime texts (lane 321, B-751): a text that the counter patch does not fit is an
/// ordinary emit error naming every missing anchor, found before the flags are set, so no state is left behind.
fn emit_for_runner_over(prog: &Program, texts: &[String]) -> R<String> {
    let mut missing: Vec<String> = Vec::new();
    for t in texts {
        if let Err(names) = runner_counters(t) {
            for n in names {
                if !missing.contains(&n) {
                    missing.push(n);
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "internal: runner counters: the runtime text changed; no match for: {}; update runner_counters in prototype/src/cgen.rs (B-751)",
            missing.join(", ")
        ));
    }
    PERF_COUNTERS.with(|c| c.set(true));
    RUNNER_UNITS.with(|c| c.set(true));
    let out = emit(prog);
    PERF_COUNTERS.with(|c| c.set(false));
    RUNNER_UNITS.with(|c| c.set(false));
    out
}

/// The runner's build with the open-loop rate code (lane 050, `caiman-proto bench --rate`).
pub fn emit_for_bench_rate(prog: &Program) -> R<String> {
    BENCH_RATE.with(|c| c.set(true));
    let out = emit_for_runner(prog);
    BENCH_RATE.with(|c| c.set(false));
    out
}

/// The runner's build on the profile build (lane 399, `caiman-proto bench --profile`): the counters and unit records of
/// `emit_for_runner` around `emit_profile(prog, None, program, true)`, so the rows run as `<bin> <unit id> <N> <mode>`.
pub fn emit_for_bench_profile(prog: &Program, program: &str) -> R<String> {
    PERF_COUNTERS.with(|c| c.set(true));
    RUNNER_UNITS.with(|c| c.set(true));
    let out = emit_profile(prog, None, program, true);
    PERF_COUNTERS.with(|c| c.set(false));
    RUNNER_UNITS.with(|c| c.set(false));
    out
}

/// Emit the C file for a program that passed the front end.
pub fn emit(prog: &Program) -> R<String> {
    emit_with(prog, |cg, i| cg.gen_fn(i))
}

/// `emit` with the function emitter as a parameter: the AST emitter (`gen_fn`) or the MIR emitter of lane 352 (`cgen_mir`). The
/// output of `emit` is the same text as before.
fn emit_with<F>(prog: &Program, mut gen: F) -> R<String>
where
    F: for<'x> FnMut(&mut Cg<'x>, usize) -> R<FnOut>,
{
    // Lane 192 (A5): the imported functions that nothing reaches are not emitted.
    let pruned = prune_unreached(prog);
    let prog = pruned.as_ref().unwrap_or(prog);
    let mut cg = Cg::new(prog)?;
    for i in 0..cg.fns.len() {
        let out = gen(&mut cg, i)?;
        cg.outs.push(out);
    }
    Ok(cg.assemble()?.single_file())
}

/// Emit freestanding library C and C header (`B-2389`, lane 184) using the AST emitter.
pub fn emit_lib(prog: &Program, stem: &str, file_hint: &str) -> R<(String, String)> {
    emit_lib_with(prog, stem, file_hint, |cg, i| cg.gen_fn(i))
}

/// Library emission parameterized by the per-function emitter (`cgen` AST or `cgen_mir`).
fn emit_lib_with<F>(prog: &Program, stem: &str, file_hint: &str, mut gen: F) -> R<(String, String)>
where
    F: for<'x> FnMut(&mut Cg<'x>, usize) -> R<FnOut>,
{
    if !prog.fns.iter().any(|f| f.export_attr().is_some()) {
        return Err(format!("cgen: library build requires at least one `@export` function in `{}`", file_hint));
    }
    let pruned = prune_unreached_lib(prog);
    let prog = pruned.as_ref().unwrap_or(prog);
    let mut cg = Cg::new_with_mode(prog, true)?;
    let header = cg.gen_export_header(stem)?;
    for i in 0..cg.fns.len() {
        let out = gen(&mut cg, i)?;
        cg.outs.push(out);
    }
    let c_text = cg.assemble()?.single_file();
    Ok((c_text, header))
}

/// The profile build: the runtime with the profiler blocks kept (`runtime_prof.c`). `--alloc-profile` (lane 020, `sites`
/// from `allocs::analyze` of the same program): a site number set before every allocating call (`RT_AT`) and the table
/// of sites. `--profile` (lane 024, `sampler`): the CPU, wall and riverflow sampler and the function table `rt_fn_tab`
/// (index = function index), with `rt_prof_anchor`. Either or both. `program` is the name written into the reports. The
/// default `emit` is unchanged, and so is each part that is not asked for.
pub fn emit_profile(prog: &Program, sites: Option<&[crate::allocs::Site]>, program: &str, sampler: bool) -> R<String> {
    let owned: Vec<crate::allocs::Site> = match sites {
        Some(s) => s.iter().filter(|s| s.kind.has_runtime_event()).cloned().collect(),
        None => Vec::new(),
    };
    // Lane 192 (A5): the alloc profile numbers the sites of every function, so it keeps them all.
    let pruned = if sites.is_some() { None } else { prune_unreached(prog) };
    let prog = pruned.as_ref().unwrap_or(prog);
    let mut cg = Cg::new(prog)?;
    if sites.is_some() {
        let mut prof = Prof::new(&owned);
        prof.reserve_root(cg.fn_idx["main"]);
        cg.prof = Some(prof);
    }
    cg.nofp = sampler;
    for i in 0..cg.fns.len() {
        let out = cg.gen_fn(i)?;
        cg.outs.push(out);
    }
    let fn_table = if sampler { Some(fn_table_text(&cg)) } else { None };
    let parts = cg.assemble()?;
    if let Some(p) = &parts.prof {
        if !p.miss.is_empty() {
            return Err(format!("cgen: alloc profile: no site for {} (the emitter and allocs.rs disagree)", p.miss.join(", ")));
        }
        let unused: Vec<String> = p
            .queues
            .iter()
            .filter(|(_, (v, next))| *next < v.len())
            .map(|((l, k, c), _)| format!("{} at line {} ({})", k, l, c))
            .collect();
        if !unused.is_empty() {
            let mut u = unused;
            u.sort();
            return Err(format!("cgen: alloc profile: sites never emitted: {}", u.join(", ")));
        }
    }
    let mut text = String::new();
    if sites.is_some() {
        text.push_str("#define RT_ALLOC_PROFILE 1\n");
        text.push_str(&format!("#define RT_NSITES {}\n", owned.len()));
        if DEBUG_HEAP.with(|d| d.get()) {
            text.push_str("#define RT_DEBUG_HEAP 1\n#define CAIMAN_DEBUG_HEAP_BUILD 1\n");
            text.push_str("static const char rt_debug_heap_mark[] __attribute__((used)) = \"CAIMAN_DEBUG_HEAP_BUILD\";\n");
        }
    }
    if sampler {
        text.push_str("#define RT_PROFILER 1\n");
        text.push_str(&format!("#define RT_NFN {}\n", parts.cnames.len()));
    }
    text.push_str(&format!("#define RT_PROF_PROGRAM \"{}\"\n", c_escape(program)));
    text.push_str(&with_blocking_runtime(with_test_clock(checked_runtime(runtime_prof(), parts.uses_be())), parts.uses_blocking));
    text.push('\n');
    text.push_str(&parts.foreign);
    if RUNNER_UNITS.with(|c| c.get()) {
        text.push_str(UNIT_BLOCK);
    }
    if sites.is_some() {
        text.push_str("static const rt_site_info rt_site_tab[RT_NSITES] = {\n");
        for s in &owned {
            text.push_str(&format!(
                "    {{0x{:016x}ULL, \"{}\", \"{}\", {}, \"{}\", \"{}\"}},\n",
                s.id,
                s.kind.name(),
                c_escape(&s.file),
                s.line,
                c_escape(&s.func),
                c_escape(&s.package)
            ));
        }
        text.push_str("};\n");
    }
    text.push_str(&parts.after_runtime());
    if let Some(t) = fn_table {
        text.push_str(&t);
    }
    Ok(text)
}

/// The function table of a profile build (lane 024): one entry per function index, the Caiman name `module.fn`, the C
/// name, the source file and line (from the source map), the package, whether it is a state machine, and the size of its
/// frame (0 for a plain function). Also `rt_prof_anchor`, whose address the profile reports as the binary's anchor.
fn fn_table_text(cg: &Cg<'_>) -> String {
    let mut t = String::from("static const rt_fn_info rt_fn_tab[RT_NFN] = {\n");
    for (i, f) in cg.fns.iter().enumerate() {
        let (file, line) = match src_pos(f.def.line) {
            Some((file, n)) => (file.to_string(), n),
            None => (String::new(), f.def.line),
        };
        let stem = std::path::Path::new(&file).file_stem().map_or(String::new(), |s| s.to_string_lossy().to_string());
        let name = format!("{}.{}", stem, f.def.name);
        let pkg = crate::allocs::package_of(&file);
        let cn = &cg.cnames[i];
        let (sm, fsz) = if f.sm { (1, format!("sizeof({}_frame)", cn)) } else { (0, "0".to_string()) };
        t.push_str(&format!(
            "    {{\"{}\", \"{}\", \"{}\", {}, \"{}\", {}, {}}},\n",
            c_escape(&name),
            c_escape(cn),
            c_escape(&file),
            line,
            c_escape(&pkg),
            sm,
            fsz
        ));
    }
    t.push_str("};\n");
    t.push_str("__attribute__((noinline, used)) void rt_prof_anchor(void) {}\n");
    t
}

/// The split emission (`--emit-c-split`): `rt.h`, then `m0.c, m1.c, ...` with `chunk_fns` consecutive
/// user functions each, then `main.c`. Returns (file name, text) in that order. Nothing in `rt.h` or in a
/// chunk depends on another function's body, so a change to one body changes only its chunk.
pub fn emit_split(prog: &Program, chunk_fns: usize) -> R<Vec<(String, String)>> {
    emit_split_with(prog, chunk_fns, |cg, i| cg.gen_fn(i))
}

/// Whether `prog` (already pruned) calls any clock/test-clock-affected builtin that is not shadowed by a user `fn`.
fn program_uses_clock(prog: &Program) -> bool {
    let user_fns: HashSet<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
    for f in &prog.fns {
        let mut sc = Scan::default();
        scan_block(&f.body, &mut sc);
        if sc.calls.iter().any(|name| {
            matches!(
                name.as_str(),
                "wall_clock_ms" | "monotonic_ms" | "test_clock_advance" | "net_deadline"
            ) && !user_fns.contains(name.as_str())
        }) {
            return true;
        }
    }
    false
}

/// `emit_split` with the function emitter as a parameter (see `emit_with`).
fn emit_split_with<F>(prog: &Program, chunk_fns: usize, mut gen: F) -> R<Vec<(String, String)>>
where
    F: for<'x> FnMut(&mut Cg<'x>, usize) -> R<FnOut>,
{
    if chunk_fns == 0 {
        return Err("cgen: --chunk-fns must be at least 1".to_string());
    }
    // Lane 192 (A5): the imported functions that nothing reaches are not emitted.
    let pruned = prune_unreached(prog);
    let prog = pruned.as_ref().unwrap_or(prog);
    // B-1374: refuse split builds only when `--test-clock` was explicitly requested, or when ambient
    // `CAIMAN_TEST_CLOCK=1` is set and the pruned program calls a clock/test-clock-affected builtin.
    let explicit_test_clock = TEST_CLOCK.with(|c| c.get());
    if explicit_test_clock || (test_clock_on() && program_uses_clock(prog)) {
        return Err("cgen: unsupported: the test clock (--test-clock, CAIMAN_TEST_CLOCK) in a split build".to_string());
    }
    let mut cg = Cg::new(prog)?;
    cg.split = true;
    cg.borrowed_ports.clear();
    for i in 0..cg.fns.len() {
        let out = gen(&mut cg, i)?;
        cg.outs.push(out);
    }
    let parts = cg.assemble()?;
    let (rt_header, rt_globals) = split_runtime(parts.uses_be(), parts.uses_blocking);
    let mut files = Vec::new();
    files.push(("rt.h".to_string(), parts.header(&rt_header)));
    for (k, chunk) in parts.fn_defs.chunks(chunk_fns).enumerate() {
        let first = chunk.first().map_or(0, |c| c.0);
        let last = chunk.last().map_or(0, |c| c.0);
        let mut body = String::new();
        let mut own = HashSet::new();
        for (fi, d) in chunk {
            body.push_str(d);
            own.insert(*fi);
        }
        let mut text = format!(
            "/* caiman C backend: generated file. Chunk m{}: user functions #{} to #{} of the program. */\n#include \"rt.h\"\n\n",
            k, first, last
        );
        text.push_str("#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility push(hidden)\n#endif\n");
        text.push_str(&parts.chan_defines_for(Some(&body)));
        text.push_str(&parts.unit_decls(&body, &own));
        text.push('\n');
        text.push_str(&body);
        text.push_str("#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility pop\n#endif\n");
        files.push((format!("m{}.c", k), text));
    }
    files.push(("main.c".to_string(), parts.main_c(&rt_globals)));
    Ok(files)
}

/// The runtime for a split build: `rt.h` gets the runtime text with each global turned into an `extern`
/// declaration, and the returned text holds the global definitions for `main.c`. Functions stay `static
/// inline` in the header; all runtime state lives in the globals, which exist once.
fn split_runtime_pass(rt: &str, header: &mut String, globals: &mut String) {
    // The preprocessor conditionals open at the current line, outermost first. Each frame holds its directive lines in
    // order (the `#if`/`#ifdef`/`#ifndef`, then any `#else`/`#elif` that followed it).
    let mut conds: Vec<Vec<String>> = Vec::new();
    for line in rt.lines() {
        if line.starts_with('#') {
            let name: String = line[1..].trim_start().chars().take_while(|c| c.is_ascii_alphabetic()).collect();
            match name.as_str() {
                "if" | "ifdef" | "ifndef" => conds.push(vec![line.to_string()]),
                "elif" | "else" => {
                    if let Some(top) = conds.last_mut() {
                        top.push(line.to_string());
                    }
                }
                "endif" => {
                    conds.pop();
                }
                _ => {}
            }
        }
        if line.starts_with("static ") && !line.starts_with("static inline") {
            let body = &line["static ".len()..];
            let decl = match body.find(" = ") {
                Some(i) => format!("{};", &body[..i]),
                None => body[..=body.find(';').expect("runtime global ends with ;")].to_string(),
            };
            header.push_str(&format!("extern {}\n", decl));
            // A global under a conditional is defined under the same conditions, so main.c sees the same typedefs
            // and macros as the header does.
            for frame in &conds {
                for d in frame {
                    globals.push_str(d);
                    globals.push('\n');
                }
            }
            globals.push_str(body);
            globals.push('\n');
            for _ in &conds {
                globals.push_str("#endif\n");
            }
        } else {
            header.push_str(line);
            header.push('\n');
        }
    }
}

fn split_runtime(fast: bool, uses_blocking: bool) -> (String, String) {
    let mut header = String::new();
    let mut globals = String::new();
    let rt = checked_runtime(runtime(), fast);
    let rt = if uses_blocking { patch_blocking_anchors(rt) } else { rt };
    split_runtime_pass(&rt, &mut header, &mut globals);
    if uses_blocking {
        split_runtime_pass(runtime_blocking(), &mut header, &mut globals);
    }
    (header, globals)
}

impl<'a> Cg<'a> {
    fn new(prog: &'a Program) -> R<Cg<'a>> {
        Cg::new_with_mode(prog, false)
    }

    fn new_with_mode(prog: &'a Program, lib_mode: bool) -> R<Cg<'a>> {
        let mut foreign_libs_used = HashSet::new();
        for f in &prog.fns {
            if let Some(lib) = f.foreign_lib() {
                foreign_libs_used.insert(lib.to_string());
            }
        }
        for s in &prog.structs {
            if s.is_handle() {
                if let Some(lib) = s.foreign_lib() {
                    foreign_libs_used.insert(lib.to_string());
                }
            }
        }
        let mut cg = Cg {
            ftypes: crate::types::ForeignTypes::of(prog),
            foreign_libs_used,
            plans: crate::layout::plans(prog),
            types: BTreeMap::new(),
            borrowed_ports: BTreeMap::new(),
            fns: Vec::new(),
            fn_idx: HashMap::new(),
            cnames: Vec::new(),
            type_cnames: HashMap::new(),
            static_cnames: HashMap::new(),
            statics: Vec::new(),
            uf: Vec::new(),
            refs: Vec::new(),
            tydefs: Vec::new(),
            fwds: Vec::new(),
            fwd_names: HashSet::new(),
            tynames: HashMap::new(),
            nres: 0,
            cur_fi: 0,
            tgroup: Default::default(),
            sm_height: Vec::new(),
            split: false,
            lib_mode,
            close_fail: crate::interp::close_fail(prog).map(|f| f.0),
            facts: ChanFacts::default(),
            active: HashSet::new(),
            helpers: HashMap::new(),
            helper_queue: Vec::new(),
            uw_opts: HashMap::new(),
            uw_regs: HashMap::new(),
            res_param_serials: HashMap::new(),
            uses_float: false,
            uses_cell: false,
            uses_par_threads: false,
            uses_syncx: false,
            syncx_emitted: false,
            fx: Fx::default(),
            outs: Vec::new(),
            unw: HashMap::new(),
            unw_list: Vec::new(),
            reach: Vec::new(),
            has_spawn: false,
            has_dl_unwind: false,
            can_fail: Vec::new(),
            textra: HashMap::new(),
            towes: HashSet::new(),
            owed_used: false,
            plain_called: Default::default(),
            plain_edges: Default::default(),
            prof: None,
            nofp: false,
            group: HashSet::new(),
            node_done: HashSet::new(),
            ref_args: HashMap::new(),
            rc_memo: std::cell::RefCell::new(HashMap::new()),
            uniq: prog.structs.iter().filter(|x| x.unique || x.resource).map(|x| x.name.clone()).chain(prog.enums.iter().filter(|x| x.unique).map(|x| x.name.clone())).collect(),
            glue: Default::default(),
        };
        for s in &prog.structs {
            cg.types.insert(
                s.name.clone(),
                TypeInfo { is_enum: false, fields: Vec::new(), variants: Vec::new(), resource: s.resource, closes: s.closes.clone() },
            );
        }
        for e in &prog.enums {
            if cg.types.contains_key(&e.name) {
                return unsup(&format!("duplicate type `{}`", e.name), e.line);
            }
            cg.types.insert(
                e.name.clone(),
                TypeInfo { is_enum: true, fields: Vec::new(), variants: Vec::new(), resource: false, closes: None },
            );
        }
        // An error type that is only named by `impl Error for X` has no fields and no value a program can
        // build; it still needs a C type for the `Result` that mentions it.
        for im in &prog.impls {
            let builtin = matches!(im.type_name.as_str(), "Int" | "Bool" | "Str" | "String" | "Unit");
            if !builtin && !cg.types.contains_key(&im.type_name) {
                cg.types.insert(
                    im.type_name.clone(),
                    TypeInfo { is_enum: false, fields: Vec::new(), variants: Vec::new(), resource: false, closes: None },
                );
            }
        }
        if !cg.types.contains_key("DecodeError") {
            // The error of `decode` (R-DER-7): a built-in field-less enum.
            cg.types.insert(
                "DecodeError".to_string(),
                TypeInfo {
                    is_enum: true,
                    fields: Vec::new(),
                    variants: vec![("Missing".to_string(), Vec::new()), ("Malformed".to_string(), Vec::new())],
                    resource: false,
                    closes: None,
                },
            );
        }
        if !cg.types.contains_key("IoError") {
            // The error of the host I/O builtins (R-IO-4): a built-in field-less enum.
            cg.types.insert(
                "IoError".to_string(),
                TypeInfo {
                    is_enum: true,
                    fields: Vec::new(),
                    variants: crate::types::IO_CAUSES.iter().map(|v| (v.to_string(), Vec::new())).collect(),
                    resource: false,
                    closes: None,
                },
            );
        }
        for hn in HOST_RESOURCES {
            // A host resource (R-IO-5): one descriptor (`f_fd`), a serial, and `close` returns Ok (R-OWN-7).
            if !cg.types.contains_key(*hn) {
                cg.types.insert(
                    hn.to_string(),
                    TypeInfo {
                        is_enum: false,
                        fields: vec![("fd".to_string(), Ty::Int(IntTy::Int))],
                        variants: Vec::new(),
                        resource: true,
                        closes: Some("IoError".to_string()),
                    },
                );
            }
        }
        if !cg.types.contains_key("ConvertError") {
            // The error of `parse_int` (R-CNV-1): a built-in field-less enum, in the order of the rule.
            cg.types.insert(
                "ConvertError".to_string(),
                TypeInfo {
                    is_enum: true,
                    fields: Vec::new(),
                    variants: vec![
                        ("Range".to_string(), Vec::new()),
                        ("Format".to_string(), Vec::new()),
                        ("Short".to_string(), Vec::new()),
                    ],
                    resource: false,
                    closes: None,
                },
            );
        }
        if !cg.types.contains_key("Full") {
            // The error of `send` on a full Fail channel (R-CHN-4): a built-in field-less enum.
            cg.types.insert(
                "Full".to_string(),
                TypeInfo {
                    is_enum: true,
                    fields: Vec::new(),
                    variants: vec![("Full".to_string(), Vec::new())],
                    resource: false,
                    closes: None,
                },
            );
        }
        for s in &prog.structs {
            let mut fields = Vec::new();
            for (n, t) in &s.fields {
                fields.push((n.clone(), cg.conv_ty(t, s.line)?));
            }
            cg.types.get_mut(&s.name).expect("declared").fields = fields;
        }
        for e in &prog.enums {
            let mut variants = Vec::new();
            for (n, ts) in &e.variants {
                let mut tys = Vec::new();
                for t in ts {
                    tys.push(cg.conv_ty(t, e.line)?);
                }
                variants.push((n.clone(), tys));
            }
            cg.types.get_mut(&e.name).expect("declared").variants = variants;
        }
        cg.group = cg.recursive_group();
        for st in &prog.statics {
            let ty = cg.conv_ty(&st.ty, st.line)?;
            let init = match &st.value {
                Lit::Int(n) => int_lit(*n),
                // Rust's Debug prints the shortest text that reads back as the same double (1e300, 5e-324, -0.0 included).
                Lit::Float(x) => format!("{:?}", x),
                Lit::Bool(b) => if *b { "1".to_string() } else { "0".to_string() },
                Lit::Str(s) => format!("{{ (const char*)\"{}\", {} }}", c_escape(s), s.len()),
            };
            cg.statics.push((st.name.clone(), ty, init));
        }
        for (i, f) in prog.fns.iter().enumerate() {
            let mut params = Vec::new();
            for p in &f.params {
                params.push(cg.conv_ty(&p.ty, f.line)?);
            }
            let ret = match &f.ret {
                Some(t) => cg.conv_ty(t, f.line)?,
                None => Ty::Unit,
            };
            cg.fn_idx.insert(f.name.clone(), i);
            cg.fns.push(FnInfo { def: f, params, ret, sm: false, rec: false, inl: false, wrap: false, unwinder: false });
        }
        if !lib_mode && !cg.fn_idx.contains_key("main") {
            return Err("cgen: unsupported: a program without `main`".to_string());
        }
        cg.cnames = mangle_names(&cg.fns);
        if lib_mode {
            let mut reserved: HashSet<String> = ["cm_runtime_init", "cm_runtime_shutdown"]
                .into_iter()
                .map(str::to_string)
                .collect();
            for f in &cg.fns {
                if let Some(sym) = f.def.export_symbol() {
                    reserved.insert(sym.to_string());
                }
            }
            for (i, cn) in cg.cnames.iter_mut().enumerate() {
                let mut fname: String = cg.fns[i]
                    .def
                    .name
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                    .collect();
                if fname.len() > 36 {
                    fname = format!("{}_{}", &fname[..30], short_hash(&cg.fns[i].def.name));
                }
                let mut cand = format!("__cm_impl_{}", fname);
                while reserved.contains(&cand) {
                    cand = format!("{}_{}", cand, short_hash(&format!("{}::{}::{}", i, cn, cand)));
                }
                reserved.insert(cand.clone());
                *cn = cand;
            }
        }
        cg.type_cnames = mangle_ident_map(cg.types.keys().map(String::as_str));
        cg.static_cnames = mangle_ident_map(cg.statics.iter().map(|(n, _, _)| n.as_str()));
        // The on_unwind of each resource type (R-OWN-9). Its function runs as a state machine, so the scheduler
        // can run it as a frame.
        for s in &prog.structs {
            if let Some(u) = &s.unwind {
                let fi = match cg.fn_idx.get(&u.fn_name) {
                    Some(&i) => i,
                    None => return unsup(&format!("on_unwind of `{}` without a function", s.name), s.line),
                };
                cg.unw.insert(s.name.clone(), cg.unw_list.len());
                cg.unw_list.push((s.name.clone(), fi, u.deadline));
            }
        }
        // A host resource unwinds by closing its descriptor (no on_unwind function, so the sentinel index).
        for hn in HOST_RESOURCES {
            cg.unw.insert(hn.to_string(), cg.unw_list.len());
            cg.unw_list.push((hn.to_string(), HOST_UNWIND, None));
        }
        // Classification (classify_sm): which functions are state machines.
        let scans = scan_fns(prog);
        if scans.iter().any(|s| s.calls.iter().any(|c| c.starts_with("__syncx_"))) {
            cg.uses_syncx = true;
            for sn in ["MutexGuard", "OnceTicket", "PoolInitTicket", "Lease", "SfLeader", "EgWorker", "OneshotTx", "OneshotRx"] {
                if !cg.types.contains_key(sn) {
                    cg.unw.insert(sn.to_string(), cg.unw_list.len());
                    cg.unw_list.push((sn.to_string(), SYNCX_UNWIND, None));
                }
            }
        }
        // A function on a call cycle recurses. Decision 103.60 (amending 22.3): one that cannot suspend recurses on the
        // C stack, with a bounded-stack check on entry; only the ones that can suspend are state machines (below).
        let callees = |i: usize| -> Vec<usize> { scans[i].calls.iter().filter_map(|c| cg.fn_idx.get(c).copied()).collect() };
        let mut rec = vec![false; scans.len()];
        for i in 0..scans.len() {
            let mut seen = vec![false; scans.len()];
            let mut stack = callees(i);
            while let Some(j) = stack.pop() {
                if j == i {
                    rec[i] = true;
                    break;
                }
                if !seen[j] {
                    seen[j] = true;
                    stack.extend(callees(j));
                }
            }
        }
        let sm = classify_sm(prog, &scans, &cg.fn_idx)?;
        cg.tgroup = crate::tailcall::group(prog);
        cg.textra = crate::interp::tail_extras(prog);
        for f in &prog.fns {
            for site in crate::tailcall::sites(f, &cg.tgroup).iter().filter(|s| s.reason.is_none()) {
                cg.towes.insert(f.name.clone());
                if let Some(c) = &site.callee {
                    cg.towes.insert(c.clone());
                }
            }
        }
        let unwinder: Vec<bool> = (0..sm.len()).map(|i| cg.unw_list.iter().any(|(_, fi, _)| *fi == i)).collect();
        let callee_idx: Vec<Vec<usize>> = (0..sm.len()).map(|i| callees(i)).collect();
        cg.sm_height = sm_heights(&sm, &callee_idx);
        let cnames = cg.cnames.clone();
        let cname_set: HashSet<&str> = cnames.iter().map(|n| n.as_str()).collect();
        for (i, f) in cg.fns.iter_mut().enumerate() {
            f.sm = sm[i];
            f.rec = rec[i] && !sm[i];
            let sc = &scans[i];
            let bytes_access = |c: &String| matches!(c.as_str(), "bytes_get_be" | "bytes_put_be");
            let is_defun_call = f.def.name.starts_with("Fn$") && f.def.name.ends_with("$call");
            let is_small_lam = f.def.name.contains("$lam") && sc.calls.len() <= 4;
            // The body's C name (`<cname>__body`) must not be another function's name (checked for the few roots only).
            let root = (!lib_mode && f.def.name == "main") || unwinder[i];
            f.wrap = root && qualifies_wrap(i, &scans, &sm, &rec, &callee_idx, root) && !cname_set.contains(format!("{}__body", cnames[i]).as_str());
            f.unwinder = unwinder[i];
            f.inl = !sm[i]
                && !rec[i]
                && !sc.loops
                && ((sc.calls.len() <= 4 && sc.calls.iter().any(bytes_access) && sc.calls.iter().all(|c| !cg.fn_idx.contains_key(c)))
                    || (is_defun_call && sc.calls.len() <= 64)
                    || is_small_lam);
        }
        // Reachability from the on_unwind functions through calls (not spawns: a spawned riverflow is not unwound
        // by this one's budget).
        let mut reach = vec![false; prog.fns.len()];
        let mut stack: Vec<usize> = cg.unw_list.iter().map(|(_, fi, _)| *fi).filter(|fi| *fi != HOST_UNWIND && *fi != SYNCX_UNWIND).collect();
        while let Some(j) = stack.pop() {
            if reach[j] {
                continue;
            }
            reach[j] = true;
            for c in &scans[j].calls {
                if let Some(&k) = cg.fn_idx.get(c) {
                    stack.push(k);
                }
            }
        }
        cg.reach = reach;
        cg.has_spawn = scans.iter().any(|s| !s.spawns.is_empty());
        cg.has_dl_unwind = cg.unw_list.iter().any(|(_, _, dl)| dl.is_some());
        let mut can_fail: Vec<bool> = cg
            .fns
            .iter()
            .map(|f| f.rec || f.def.foreign_symbol().is_some() || block_can_fail(&f.def.body, &cg))
            .collect();
        loop {
            let mut changed = false;
            for (i, sc) in scans.iter().enumerate() {
                if !can_fail[i] && sc.calls.iter().any(|c| cg.fn_idx.get(c).is_some_and(|&j| can_fail[j])) {
                    can_fail[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        cg.can_fail = can_fail;
        if !lib_mode { cg.collect_borrowed_ports(prog); }
        Ok(cg)
    }

    // A borrowed open port is a pair of pointers. The caller keeps the payload
    // alive. No box, retain, or drop is needed. The MIR switch can still use the
    // stable ordinal in the same table when walking the lowered dispatch arms.
    fn collect_borrowed_ports(&mut self, prog: &Program) {
        let scalar = |ty: &Ty| matches!(ty, Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit);
        for en in prog.enums.iter().filter(|e| e.borrowed_port) {
            let Some(tr) = en.name.strip_suffix("$dyn") else { continue };
            let Some(decl) = prog.traits.iter().find(|t| t.name == tr) else {
                continue;
            };
            if !en.variants.iter().all(|(name, _)| {
                self.types.get(name).is_some_and(|info| {
                    !info.resource && !info.is_enum && !self.group.contains(name) && info.fields.iter().all(|(_, ty)| scalar(ty))
                })
            }) {
                continue;
            }
            let mut slots = BTreeMap::new();
            let mut valid = true;
            for method in &decl.methods {
                let targets: Vec<_> = en
                    .variants
                    .iter()
                    .filter_map(|(name, _)| self.fn_idx.get(&format!("{tr}::{}[{name}]", method.name)).copied())
                    .collect();
                // Pruning can remove methods never called through the port.
                if targets.is_empty() {
                    continue;
                }
                if targets.len() != en.variants.len()
                    || targets.iter().any(|&i| {
                        let f = &self.fns[i];
                        f.sm || f.rec
                            || self.reach[i]
                            || !scalar(&f.ret)
                            || !f.def.params.first().is_some_and(|p| p.name == "self" && p.ty.name == "borrow")
                            || f.params.iter().skip(1).any(|t| !scalar(t))
                            || f.def.params.iter().any(|p| p.ty.name == "var")
                    })
                {
                    valid = false;
                    break;
                }
                slots.insert(method.name.clone(), targets);
            }
            if valid && !slots.is_empty() {
                self.borrowed_ports.insert(en.name.clone(), slots);
            }
        }
    }

    fn borrowed_layout(&mut self, n: &str) -> R<String> {
        let slots = self.borrowed_ports[n].clone();
        let cn = self.type_cn(n).to_owned();
        let vt = format!("cm_vt_{cn}");
        let mut fields = String::from("int tag;");
        let mut adapters = String::new();
        let mut rows: Vec<_> = (0..self.types[n].variants.len()).map(|vi| vi.to_string()).collect();
        for (method, targets) in slots {
            let result = self.cty(&self.fns[targets[0]].ret.clone())?;
            let params = self.fns[targets[0]].params.clone();
            let mut extra = String::new();
            let mut values = String::new();
            for (i, ty) in params.iter().enumerate().skip(1) {
                extra.push_str(&format!(", {} a{i}", self.cty(ty)?));
                values.push_str(&format!(", a{i}"));
            }
            fields.push_str(&format!(" {result} (*m_{method})(void *data{extra});"));
            for (vi, fi) in targets.iter().copied().enumerate() {
                let recv = self.cty(&self.fns[fi].params[0].clone())?;
                let target = &self.cnames[fi];
                let thunk = format!("cm_dispatch_{cn}_{vi}_{method}");
                adapters.push_str(&format!("{result} {target}({recv} self{extra});\nstatic {result} {thunk}(void *data{extra}) {{ return {target}(*({recv}*)data{values}); }}\n"));
                rows[vi].push_str(&format!(", {thunk}"));
            }
        }
        self.tydefs.push(format!("typedef struct {vt} {{ {fields} }} {vt};\n{adapters}"));
        for (vi, row) in rows.into_iter().enumerate() {
            self.tydefs.push(format!("static const {vt} {vt}_{vi} = {{ {row} }};\n"));
        }
        Ok(format!("void *data; const {vt} *vt;"))
    }

    fn borrowed_call(&mut self, n: &str, sp: &str, arms: &'a [Arm], line: usize) -> R<(String, Ty)> {
        let Some(ExprKind::Call { name, args, .. }) = arms.first().map(|arm| &arm.body.kind) else {
            return unsup("malformed open dispatch", line);
        };
        let Some(method) = name.split_once("::").and_then(|(_, m)| m.split_once('[')).map(|(m, _)| m) else {
            return unsup("missing open method", line);
        };
        let Some(targets) = self.borrowed_ports[n].get(method).cloned() else {
            return unsup("open method table", line);
        };
        let mut call_args = format!("{sp}.data");
        for arg in args.iter().skip(1) {
            let (val, ty) = self.expr(arg)?;
            if ty == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            call_args.push_str(&format!(", {val}"));
        }
        for &fi in &targets {
            self.facts.calls.push((self.cur_fi, fi));
            self.plain_called.insert(fi);
            self.plain_edges.insert((self.cur_fi, fi));
        }
        let ty = self.fns[targets[0]].ret.clone();
        let dest = self.tmp(ty.clone());
        self.emit(format!("{dest} = {sp}.vt->m_{method}({call_args});"));
        Ok((dest, ty))
    }

    pub(crate) fn plain_needs_clean(&self, fi: usize) -> bool {
        self.has_spawn && (self.can_fail.get(fi).copied().unwrap_or(true) || (self.has_dl_unwind && self.reach.get(fi).copied().unwrap_or(false)))
    }

    // ----- counted heap nodes (lane 120, DECISIONS 107.3) -----

    /// The named types a type refers to by value or through a variant payload. A `Cell`, a channel and a handle end the
    /// walk: a cell already holds a pointer (R-REG-5), a channel and a handle are integers.
    fn named_in(t: &Ty, out: &mut Vec<String>) {
        match t {
            Ty::Named(n) => out.push(n.clone()),
            Ty::Res(a, b) => {
                Cg::named_in(a, out);
                Cg::named_in(b, out);
            }
            Ty::Opt(a) | Ty::Vec(a) => Cg::named_in(a, out),
            _ => {}
        }
    }

    /// The types in a cycle of the type graph (R-OWN-8: a recursive type reaches itself through counted or `unique`
    /// fields). A type outside every cycle keeps its by-value C struct.
    fn recursive_group(&self) -> HashSet<String> {
        let mut edges: HashMap<&str, Vec<String>> = HashMap::new();
        for (n, ti) in &self.types {
            let mut out = Vec::new();
            for (_, ft) in &ti.fields {
                Cg::named_in(ft, &mut out);
            }
            for (_, vt) in &ti.variants {
                for x in vt {
                    Cg::named_in(x, &mut out);
                }
            }
            edges.insert(n.as_str(), out);
        }
        let mut group = HashSet::new();
        for n in self.types.keys() {
            let mut seen: HashSet<String> = HashSet::new();
            let mut stack: Vec<String> = edges.get(n.as_str()).cloned().unwrap_or_default();
            while let Some(m) = stack.pop() {
                if m == *n {
                    group.insert(n.clone());
                    break;
                }
                if seen.insert(m.clone()) {
                    if let Some(next) = edges.get(m.as_str()) {
                        stack.extend(next.iter().cloned());
                    }
                }
            }
        }
        group
    }

    /// Whether a value of the type is a pointer to a counted node.
    fn is_node(&self, t: &Ty) -> bool {
        !self.group.is_empty() && matches!(self.shallow(t), Ty::Named(n) if self.group.contains(&n))
    }

    /// `Option` of a node type is the node pointer itself, NULL for `None` (VALUE_LAYOUT L4).
    fn is_niche(&self, t: &Ty) -> bool {
        !self.group.is_empty() && matches!(self.shallow(t), Ty::Opt(x) if self.is_node(&x))
    }

    /// A node pointer or the niche option of one: the types whose retain is `rt_retain` and whose release empties a pointer.
    fn is_ptr(&self, t: &Ty) -> bool {
        self.is_node(t) || self.is_niche(t)
    }

    /// Whether a value of the type holds a counted node anywhere (directly, or inside a result, an option, a record or
    /// a variant that is not itself a node). Such a value is retained when it is stored and released with its owner.
    fn is_rc(&self, t: &Ty) -> bool {
        if self.group.is_empty() {
            return false;
        }
        match self.shallow(t) {
            Ty::Named(n) => {
                if self.group.contains(&n) {
                    return true;
                }
                if let Some(b) = self.rc_memo.borrow().get(&n) {
                    return *b;
                }
                self.rc_memo.borrow_mut().insert(n.clone(), false);
                let (fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.fields.clone(), ti.variants.clone()),
                    None => return false,
                };
                let r = fields.iter().any(|(_, ft)| self.is_rc(ft)) || variants.iter().any(|(_, vt)| vt.iter().any(|x| self.is_rc(x)));
                self.rc_memo.borrow_mut().insert(n, r);
                r
            }
            Ty::Res(a, b) => self.is_rc(&a) || self.is_rc(&b),
            Ty::Opt(a) => self.is_rc(&a),
            _ => false,
        }
    }

    /// Whether a type is counted, or still has an unresolved part that may turn out to be (`var o = None` names its
    /// element type later): such a place is registered and retained through helpers that do nothing for a type that is
    /// not counted (`RT_NOP`).
    fn maybe_rc(&self, t: &Ty) -> bool {
        if self.group.is_empty() {
            return false;
        }
        match self.shallow(t) {
            Ty::Var(_) => true,
            Ty::Opt(a) => self.maybe_rc(&a),
            Ty::Res(a, b) => self.maybe_rc(&a) || self.maybe_rc(&b),
            other => self.is_rc(&other),
        }
    }

    /// The expression for the struct a value of type `t` stands for: a node pointer is dereferenced.
    fn dv(&self, t: &Ty, p: &str) -> String {
        if self.is_node(t) { format!("(*{})", p) } else { p.to_string() }
    }

    /// Lane 532 (D1, B-893): before a take-out `memset` of a node field, one line `if (!(P)) __builtin_unreachable();` for every pointer
    /// `P` that the place dereferences (each `(*P)` group `dv` wrote into it, innermost first; nothing for a place with no `(*`). The field
    /// read just before the take-out dereferences the same pointers, so the line states what already holds: it emits no code in an optimised
    /// plain build, it is a check under `-fsanitize=undefined`, and it stops gcc from reaching the `memset` on the path where the retain's NULL
    /// test left the root NULL (`-Werror=array-bounds` on a 24-byte `memset` at address 8).
    /// Lane 883 (B-1977): every take-out `memset` through a node pointer goes through `take_out_memset`, which calls this first.
    fn assume_nodes(&mut self, place: &str) {
        let b = place.as_bytes();
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for i in 0..b.len().saturating_sub(1) {
            if b[i] == b'(' && b[i + 1] == b'*' {
                let mut depth = 0usize;
                let close = b[i..].iter().position(|&c| {
                    depth += usize::from(c == b'(');
                    depth -= usize::from(c == b')');
                    depth == 0
                });
                if let Some(k) = close {
                    groups.push((i + 2, i + k));
                }
            }
        }
        for &(from, to) in groups.iter().rev() {
            self.emit(format!("if (!({})) __builtin_unreachable();", &place[from..to]));
        }
    }

    /// Lane 883 (B-1977): the take-out `memset` of a place (a field of a node, through a node pointer or not). Every take-out `memset`
    /// through a node pointer goes through `take_out_memset`, so the `assume_nodes` hint is never left out of one.
    fn take_out_memset(&mut self, place: &str) {
        self.assume_nodes(place);
        self.emit(format!("memset(&{p}, 0, sizeof {p});", p = place));
    }

    /// `rt_retain` or the retain helper of a counted value `p` of type `t` (a statement).
    fn retain_code(&mut self, t: &Ty, p: &str) -> String {
        if self.maybe_rc(t) {
            let h = self.ph('R', t.clone());
            format!("{}({});", h, p)
        } else {
            String::new()
        }
    }

    /// A counted binding or temporary of this function: released when its scope ends, on every exit, and when a
    /// cancelled frame is dropped. `temp` entries end with their statement.
    fn own_rc(&mut self, place: &str, t: &Ty, temp: bool) {
        if !self.maybe_rc(t) {
            return;
        }
        let h = self.ph('L', t.clone());
        self.own_place(&format!("{}:{}:{}", if temp { "rct" } else { "rc" }, h, place));
    }

    /// A temporary of counted type that `expr` made: it holds one count, which its statement releases.
    fn reg_temp(&mut self, p: &str, t: &Ty) {
        if is_temp_name(p) && !self.fx.owned.iter().any(|e| entry_place(e) == p) {
            self.own_rc(p, t, true);
        }
    }

    /// Ends the statement that began with `mark` entries: its counted temporaries are released, its bindings stay. Lane 532 (D2): with
    /// `dead` the statement ended in a `return`, which released every owned entry before it (`free_for_return`): the temporaries leave
    /// `fx.owned` and their release lines, which would follow the `return`, are not emitted.
    fn flush_temps(&mut self, mark: usize, dead: bool) {
        if self.fx.owned.len() <= mark {
            return;
        }
        let tail = self.fx.owned.split_off(mark);
        let (temps, keep): (Vec<String>, Vec<String>) = tail
            .into_iter()
            .partition(|e| e.starts_with("rct:") || e.starts_with("cst:") || self.fx.borrow_temps.contains(e));
        for e in temps.iter().rev() {
            if !dead {
                let c = release(e);
                self.emit(c);
            }
            self.fx.borrow_temps.remove(e);
        }
        self.fx.owned.extend(keep);
    }

    /// `dst = src;` for a value that outlives `src`'s statement: the copy holds its own count.
    fn assign_rc(&mut self, dst: &str, src: &str, t: &Ty) {
        self.emit(format!("{} = {};", dst, src));
        let r = self.retain_code(t, dst);
        if !r.is_empty() {
            self.emit(r);
        }
    }

    fn conv_ty(&self, t: &Type, line: usize) -> R<Ty> {
        match t.name.as_str() {
            "Int" if t.args.is_empty() => Ok(Ty::Int(IntTy::Int)),
            "Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64" if t.args.is_empty() => {
                Ok(Ty::Int(int_ty_named(&t.name)))
            }
            "Float" if t.args.is_empty() => Ok(Ty::Float),
            "Bool" if t.args.is_empty() => Ok(Ty::Bool),
            "Str" | "String" if t.args.is_empty() => Ok(Ty::Str),
            "Unit" if t.args.is_empty() => Ok(Ty::Unit),
            "Result" if t.args.len() == 2 => {
                Ok(Ty::Res(Box::new(self.conv_ty(&t.args[0], line)?), Box::new(self.conv_ty(&t.args[1], line)?)))
            }
            "Option" if t.args.len() == 1 => Ok(Ty::Opt(Box::new(self.conv_ty(&t.args[0], line)?))),
            "Vec" | "Slice" if t.args.len() == 1 => Ok(Ty::Vec(Box::new(self.conv_ty(&t.args[0], line)?))),
            // A channel end has the run-time shape of the channel (lane 248, L2: finding 86; `let (tx, rx) = channel(..)` binds one value).
            "Channel" | "Sender" | "Receiver" if t.args.len() == 1 => Ok(Ty::Chan(Box::new(self.conv_ty(&t.args[0], line)?))),
            "Cell" if t.args.len() == 1 => Ok(Ty::Cell(Box::new(self.conv_ty(&t.args[0], line)?))),
            // A written `Handle[T]` is the type `spawn` gives (lane 460, B-859; ruling 118.14): the inferred path builds `Ty::Handle(ret)`.
            "Handle" if t.args.len() == 1 => Ok(Ty::Handle(Box::new(self.conv_ty(&t.args[0], line)?))),
            // An arena is a run-time handle to a C arena object (R-REG-6); struct values are copies (finding 60).
            "arena" if t.args.is_empty() => Ok(Ty::Int(IntTy::Int)),
            // Untyped input is text at run time (`raw_input` returns its string).
            "Raw" => Ok(Ty::Str),
            "Bytes" | "Slice" if t.args.is_empty() => Ok(Ty::Bytes),
            // Modes that do not change the run-time value (the interpreter keeps the value as it is).
            "borrow" | "unique" | "var" if t.args.len() == 1 => self.conv_ty(&t.args[0], line),
            // Lane 342 (D1): the Classified wrapper is erased; its C type is the one of the payload (`Int` or `Str`).
            "Classified" if t.args.len() == 1 => self.conv_ty(&t.args[0], line),
            n if !self.types.contains_key(n) && is_syncx_builtin_c(n, t.args.len()) => {
                let mut args = Vec::with_capacity(t.args.len());
                for a in &t.args {
                    args.push(self.conv_ty(a, line)?);
                }
                Ok(Ty::Syncx(n.to_string(), args))
            }
            n if t.args.is_empty() && self.types.contains_key(n) => Ok(Ty::Named(n.to_string())),
            n => unsup(&format!("type `{}`", n), line),
        }
    }

    // ----- unification -----

    fn fresh(&mut self) -> Ty {
        self.uf.push(None);
        Ty::Var(self.uf.len() - 1)
    }

    fn shallow(&self, t: &Ty) -> Ty {
        let mut cur = t.clone();
        while let Ty::Var(i) = cur {
            match &self.uf[i] {
                Some(x) => cur = x.clone(),
                None => break,
            }
        }
        cur
    }

    fn zonk(&self, t: &Ty) -> R<Ty> {
        Ok(match self.shallow(t) {
            // Nothing constrains it, so no value of it can reach the program's output. Unit is its C type.
            Ty::Var(_) => Ty::Unit,
            Ty::Res(e, x) => Ty::Res(Box::new(self.zonk(&e)?), Box::new(self.zonk(&x)?)),
            Ty::Opt(x) => Ty::Opt(Box::new(self.zonk(&x)?)),
            Ty::Vec(x) => Ty::Vec(Box::new(self.zonk(&x)?)),
            Ty::Chan(x) => Ty::Chan(Box::new(self.zonk(&x)?)),
            Ty::Handle(x) => Ty::Handle(Box::new(self.zonk(&x)?)),
            Ty::Cell(x) => Ty::Cell(Box::new(self.zonk(&x)?)),
            Ty::Syncx(n, args) => {
                let mut za = Vec::with_capacity(args.len());
                for a in args {
                    za.push(self.zonk(&a)?);
                }
                Ty::Syncx(n, za)
            }
            other => other,
        })
    }

    fn unify(&mut self, a: &Ty, b: &Ty, line: usize) -> R<()> {
        let a = self.shallow(a);
        let b = self.shallow(b);
        match (&a, &b) {
            (Ty::Never, _) | (_, Ty::Never) => Ok(()),
            (Ty::Var(i), Ty::Var(j)) if i == j => Ok(()),
            (Ty::Var(i), _) => {
                self.uf[*i] = Some(b.clone());
                Ok(())
            }
            (_, Ty::Var(j)) => {
                self.uf[*j] = Some(a.clone());
                Ok(())
            }
            (Ty::Res(e1, t1), Ty::Res(e2, t2)) => {
                self.unify(e1, e2, line)?;
                self.unify(t1, t2, line)
            }
            (Ty::Opt(x), Ty::Opt(y)) => self.unify(x, y, line),
            (Ty::Vec(x), Ty::Vec(y)) => self.unify(x, y, line),
            (Ty::Chan(x), Ty::Chan(y)) => self.unify(x, y, line),
            (Ty::Handle(x), Ty::Handle(y)) => self.unify(x, y, line),
            (Ty::Cell(x), Ty::Cell(y)) => self.unify(x, y, line),
            (Ty::Syncx(n1, a1), Ty::Syncx(n2, a2)) if n1 == n2 && a1.len() == a2.len() => {
                for (x, y) in a1.iter().zip(a2.iter()) {
                    self.unify(x, y, line)?;
                }
                Ok(())
            }
            _ if a == b => Ok(()),
            _ => unsup(&format!("type mismatch between {:?} and {:?}", a, b), line),
        }
    }

    // ----- placeholders and helper names -----

    fn ph(&mut self, kind: char, t: Ty) -> String {
        self.refs.push((kind, t));
        format!("\u{1}{}{}\u{2}", kind, self.refs.len() - 1)
    }

    /// A placeholder with a text operand, decided when the type is known (an `Option` whose element type is still a
    /// variable is a node pointer or an option struct depending on what it turns out to be).
    fn ph_arg(&mut self, kind: char, t: Ty, arg: String) -> String {
        let r = self.ph(kind, t);
        self.ref_args.insert(self.refs.len() - 1, arg);
        r
    }

    /// Whether an option type's element type is not known yet.
    fn opt_unresolved(&self, t: &Ty) -> bool {
        !self.group.is_empty() && matches!(self.shallow(t), Ty::Opt(x) if matches!(self.shallow(&x), Ty::Var(_)))
    }

    /// The name of the display (`F`) or equality (`E`) helper for a concrete type.
    fn helper(&mut self, kind: char, t: &Ty) -> R<String> {
        let key = format!("{}{:?}", kind, t);
        if let Some(n) = self.helpers.get(&key) {
            return Ok(n.clone());
        }
        let name = format!("{}{}", match kind { 'F' => "fmt", 'X' => "cdrop", 'Z' => "rdrop", 'C' => "cbox", 'Y' => "ddrop", 'U' => "uwq", 'R' => "rcr", 'L' => "rcl", 'H' => "rcs", 'N' => "rcn", _ => "eq" }, self.helpers.len());
        self.helpers.insert(key, name.clone());
        self.helper_queue.push((kind, name.clone(), t.clone()));
        Ok(name)
    }

    fn ensure_syncx_rt(&mut self) {
        self.uses_syncx = true;
        if !self.syncx_emitted {
            self.syncx_emitted = true;
            self.tydefs.push(RT_SYNCX_C.to_string());
        }
    }

    /// The C type of a concrete type. Registers the struct, enum and Result definitions it needs.
    fn cty(&mut self, t: &Ty) -> R<String> {
        let t = self.zonk(t)?;
        let key = format!("{:?}", t);
        match &t {
            Ty::Int(w) => Ok(c_int_type(*w).to_string()),
            Ty::Float => Ok("double".to_string()),
            Ty::Bool => Ok("bool".to_string()),
            Ty::Str => Ok("rt_str".to_string()),
            Ty::Bytes => Ok("rt_bytes".to_string()),
            Ty::Unit => Ok("rt_unit".to_string()),
            // A channel is its slot in rt_chans; a handle (lane 134) is the slot of its riverflow in the high half and the
            // riverflow's number in the low half, so a stale handle reads as a finished riverflow (rt_th).
            Ty::Chan(_) => Ok("int".to_string()),
            Ty::Handle(_) => Ok("int64_t".to_string()),
            Ty::Var(_) => Err("cgen: unsupported: a type that cannot be inferred".to_string()),
            Ty::Never => Err("cgen: unsupported: the value of a block that never ends".to_string()),
            Ty::SelNodes(n) => {
                if let Some(name) = self.tynames.get(&key) {
                    return Ok(name.clone());
                }
                let name = format!("rt_sel_nodes_{}", n);
                self.tynames.insert(key, name.clone());
                self.tydefs.push(format!("typedef struct {name} {{ rt_sel_node a[{n}]; }} {name};\n"));
                Ok(name)
            }
            Ty::Syncx(n, args) => {
                self.ensure_syncx_rt();
                if is_syncx_resource_c(n) {
                    return Ok("rt_syncx_res".to_string());
                }
                if n == "OneshotPair" {
                    return Ok("rt_syncx_oneshot_pair".to_string());
                }
                if matches!(n.as_str(), "WatchPair" | "BroadcastPair") {
                    return Ok("rt_syncx_pair".to_string());
                }
                if !matches!(n.as_str(), "OnceAcquire" | "PoolAcquire" | "SfOutcome") {
                    return Ok("int64_t".to_string());
                }
                if let Some(name) = self.tynames.get(&key) {
                    return Ok(name.clone());
                }
                let variants = syncx_enum_variants_c(n, args);
                let mut members = String::new();
                for (vi, (_, ptys)) in variants.iter().enumerate() {
                    if ptys.is_empty() {
                        continue;
                    }
                    members.push_str("struct {");
                    for (j, pt) in ptys.iter().enumerate() {
                        let c = self.cty(pt)?;
                        members.push_str(&format!(" {} a{};", c, j));
                    }
                    members.push_str(&format!(" }} v{};", vi));
                }
                if let Some(name) = self.tynames.get(&key) {
                    return Ok(name.clone());
                }
                self.nres += 1;
                let name = format!("SX{}_{}", self.nres, n);
                self.tynames.insert(key, name.clone());
                self.tydefs.push(format!("typedef struct {name} {{ int tag; union {{ {members} }} u; }} {name};\n"));
                Ok(name)
            }
            _ => {
                if let Some(n) = self.tynames.get(&key) {
                    return Ok(n.clone());
                }
                match t.clone() {
                    Ty::Cell(x) => {
                        // A pointer to the value, so the struct type does not contain itself by value.
                        let ci = match &*x {
                            Ty::Named(n) => {
                                let tag = format!("S_{}", self.type_cn(n));
                                if self.fwd_names.insert(tag.clone()) {
                                    self.fwds.push(format!("struct {};\n", tag));
                                }
                                format!("struct {}*", tag)
                            }
                            other => format!("{}*", self.cty(other)?),
                        };
                        self.nres += 1;
                        let name = format!("C{}", self.nres);
                        self.tynames.insert(key, name.clone());
                        self.tydefs.push(format!("typedef struct {n} {{ int set; {ci} v; }} {n};\n", n = name, ci = ci));
                        Ok(name)
                    }
                    Ty::Res(e, x) => {
                        let ce = self.cty(&e)?;
                        let cx = self.cty(&x)?;
                        // Lane 509 (D2, B-1685): converting the payload can declare this very `Result` (a recursive record's own
                        // field, `define_node`), so the key may be taken now: declare the struct once, under the name it has.
                        if let Some(n) = self.tynames.get(&key) {
                            return Ok(n.clone());
                        }
                        self.nres += 1;
                        let name = format!("R{}", self.nres);
                        self.tynames.insert(key, name.clone());
                        self.tydefs.push(format!(
                            "typedef struct {n} {{ unsigned char tag; union {{ {cx} ok; {ce} err; }} u; }} {n};\n",
                            n = name,
                            cx = cx,
                            ce = ce
                        ));
                        Ok(name)
                    }
                    // Vec stage A (lane 121): `{ T *data; int64_t len; int64_t cap; }`. Its elements are plain values: an element
                    // that is a node, a counted value or owns a buffer is not lowered yet (no drop glue for the elements).
                    Ty::Vec(x) => {
                        let zx = self.zonk(&x)?;
                        if self.is_node(&zx) || self.is_rc(&zx) || self.maybe_rc(&zx) || self.owns_bytes(&zx, &mut HashSet::new())? {
                            return unsup("a Vec of a counted or buffer-owning element", 0);
                        }
                        let cx = self.cty(&zx)?;
                        self.nres += 1;
                        let name = format!("V{}", self.nres);
                        self.tynames.insert(key, name.clone());
                        self.tydefs.push(format!("typedef struct {n} {{ {cx}* data; int64_t len; int64_t cap; }} {n};\n", n = name, cx = cx));
                        Ok(name)
                    }
                    // The niche (L4): an option of a node is the pointer, NULL for None.
                    Ty::Opt(x) if self.is_node(&x) => {
                        let c = self.cty(&x)?;
                        self.tynames.insert(key, c.clone());
                        Ok(c)
                    }
                    Ty::Opt(x) => {
                        let cx = self.cty(&x)?;
                        self.nres += 1;
                        let name = format!("O{}", self.nres);
                        self.tynames.insert(key, name.clone());
                        self.tydefs.push(format!("typedef struct {n} {{ unsigned char tag; {cx} some; }} {n};\n", n = name, cx = cx));
                        Ok(name)
                    }
                    Ty::Named(n) if self.group.contains(&n) => {
                        let cn = self.type_cn(&n).to_string();
                        let ptr = format!("S_{}*", cn);
                        if self.fwd_names.insert(format!("T_S_{}", cn)) {
                            self.fwds.push(format!("typedef struct S_{cn} S_{cn};\n", cn = cn));
                        }
                        if self.node_done.insert(n.clone()) {
                            self.define_node(&n)?;
                        }
                        self.tynames.insert(key, ptr.clone());
                        Ok(ptr)
                    }
                    Ty::Named(n) => {
                        let name = format!("S_{}", self.type_cn(&n));
                        if self.active.contains(&n) {
                            return unsup(&format!("recursive type `{}`", n), 0);
                        }
                        self.active.insert(n.clone());
                        let info = self.types.get(&n).expect("named types are declared");
                        let is_enum = info.is_enum;
                        let fields = info.fields.clone();
                        let variants = info.variants.clone();
                        let resource = info.resource;
                        let body = if self.borrowed_ports.contains_key(&n) {
                            self.borrowed_layout(&n)?
                        } else if is_enum {
                            let mut members = String::new();
                            let mut any = false;
                            for (vi, (_, tys)) in variants.iter().enumerate() {
                                if tys.is_empty() {
                                    continue;
                                }
                                any = true;
                                members.push_str("struct {");
                                for (j, pt) in tys.iter().enumerate() {
                                    let c = self.cty(pt)?;
                                    members.push_str(&format!(" {} a{};", c, j));
                                }
                                members.push_str(&format!(" }} v{};", vi));
                            }
                            if any {
                                format!("int tag; union {{ {} }} u;", members)
                            } else {
                                "int tag;".to_string()
                            }
                        } else {
                            let mut members = String::new();
                            for (f, ft) in &fields {
                                let c = self.cty(ft)?;
                                members.push_str(&format!(" {} f_{};", c, f));
                            }
                            // Lane 315 (D1): a foreign handle holds the C pointer its closer is called with; no Caiman code reads it.
                            if self.ftypes.is_handle(&n) {
                                members.push_str(" void *f_rt_handle;");
                            }
                            if resource {
                                members.push_str(" int64_t f_rt_serial;");
                            }
                            members
                        };
                        self.active.remove(&n);
                        self.tynames.insert(key, name.clone());
                        self.tydefs.push(format!("typedef struct {n} {{ {b} }} {n};\n", n = name, b = body));
                        Ok(name)
                    }
                    _ => unreachable!("handled above"),
                }
            }
        }
    }

    /// The node struct of a group type: the L1 header, then the tag and payload union (an enum) or the fields (a struct);
    /// its descriptor (name, size, drop and share glue); and one immortal static node for each nullary variant.
    fn define_node(&mut self, n: &str) -> R<()> {
        let info = self.types.get(n).expect("named types are declared");
        let (is_enum, fields, variants, resource) = (info.is_enum, info.fields.clone(), info.variants.clone(), info.resource);
        let mut body = String::from("rt_hdr h; ");
        if is_enum {
            body.push_str("int tag;");
            let mut members = String::new();
            for (vi, (_, tys)) in variants.iter().enumerate() {
                if tys.is_empty() {
                    continue;
                }
                members.push_str("struct {");
                for (j, pt) in tys.iter().enumerate() {
                    let c = self.cty(pt)?;
                    members.push_str(&format!(" {} a{};", c, j));
                }
                members.push_str(&format!(" }} v{};", vi));
            }
            if !members.is_empty() {
                body.push_str(&format!(" union {{ {} }} u;", members));
            }
        } else {
            for (f, ft) in &fields {
                let c = self.cty(ft)?;
                body.push_str(&format!("{} f_{}; ", c, f));
            }
            if resource {
                body.push_str("int64_t f_rt_serial; ");
            }
        }
        let cn = self.type_cn(n).to_string();
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        let mut text = format!("struct S_{cn} {{ {b} }};\n", cn = cn, b = body);
        text.push_str(&format!(
            "{vis}void rc_drop_S_{cn}(void* n_, void** wl);\n{vis}void rc_share_S_{cn}(void* n_, void*** stk, size_t* sn, size_t* scap);\nstatic const rt_desc rtd_S_{cn} __attribute__((unused)) = {{ \"{orig}\", sizeof(struct S_{cn}), rc_drop_S_{cn}, rc_share_S_{cn} }};\n",
            vis = vis,
            cn = cn,
            orig = c_escape(n)
        ));
        for (vi, (_, tys)) in variants.iter().enumerate() {
            if is_enum && tys.is_empty() {
                text.push_str(&format!(
                    "static struct S_{cn} rtn_S_{cn}_{vi} __attribute__((unused)) = {{ .h = {{ 0, RT_F_IMMORTAL, &rtd_S_{cn} }}, .tag = {vi} }};\n",
                    cn = cn,
                    vi = vi
                ));
            }
        }
        self.tydefs.push(text);
        // The glue (drop and share) is a helper, generated with the others.
        self.helper('N', &Ty::Named(n.to_string()))?;
        Ok(())
    }

    fn field_ty(&self, sn: &str, f: &str, line: usize) -> R<Ty> {
        let info = match self.types.get(sn) {
            Some(i) if !i.is_enum => i,
            _ => return unsup(&format!("field `{}` of `{}`", f, sn), line),
        };
        match info.fields.iter().find(|(n, _)| n == f) {
            Some((_, t)) => Ok(t.clone()),
            None => unsup(&format!("field `{}` of `{}`", f, sn), line),
        }
    }

    // ----- function emission -----

    fn pre(&self) -> &'static str {
        if self.fx.sm {
            "f->"
        } else {
            ""
        }
    }

    fn emit(&mut self, s: String) {
        if !self.fx.ld.is_empty() && !s.starts_with('#') {
            self.fx.body.push_str(&self.fx.ld);
            self.fx.body.push('\n');
        }
        self.fx.body.push_str(&s);
        self.fx.body.push('\n');
    }

    /// Profile build: the slot of the next site of this kind at this line (None in a normal build).
    fn site(&mut self, kind: &'static str, line: usize, callee: &str) -> Option<usize> {
        let fi = self.cur_fi;
        let func = &self.fns[fi].def.name;
        self.prof.as_mut().and_then(|p| p.take(kind, line, callee, fi, func))
    }

    /// Profile build: `RT_AT(slot);` before the statements of an allocating call; a no-op without a site.
    fn at(&mut self, slot: Option<usize>) {
        if let Some(k) = slot {
            self.emit(format!("RT_AT({});", k));
        }
    }

    fn at_end(&mut self, slot: Option<usize>) {
        if slot.is_some() {
            self.emit("RT_AT(0);".to_string());
        }
    }

    /// Lane 350 (D2): the shape of the counted value of type `t` (`cs_code`), or `None` when `t` holds nothing this lane counts. A
    /// `Str` is counted; an `Option` or a `Result` is counted when it holds one directly, and its other payload holds no buffer,
    /// handle or resource (those have their own owner). Anything not named here is never released by a counted holder: a Str that
    /// reaches it is pinned.
    fn cs_kind(&self, t: &Ty) -> Option<String> {
        match self.shallow(t) {
            Ty::Str => Some("S".to_string()),
            Ty::Opt(a) => {
                let k = self.cs_kind(&a)?;
                if self.is_niche(t) || self.is_rc(t) {
                    return None;
                }
                Some(format!("O{}", k))
            }
            // `Ty::Res(err, ok)`: the Err type comes first (as in `res_mask`).
            Ty::Res(b, a) => {
                let (ka, kb) = (self.cs_kind(&a), self.cs_kind(&b));
                if ka.is_none() && kb.is_none() {
                    return None;
                }
                if self.res_owns(t) || self.res_rec_payload(t) || self.is_rc(t) {
                    return None;
                }
                for (k, x) in [(&ka, &a), (&kb, &b)] {
                    let plain = matches!(self.shallow(x), Ty::Var(_)) || !(self.rec_holds_bytes(x) || self.holds_handle(x) || self.resource_of(x).is_some() || self.is_rc(x) || matches!(self.shallow(x), Ty::Bytes | Ty::Vec(_)));
                    if k.is_none() && !plain {
                        return None;
                    }
                }
                Some(format!("R{},{}", ka.as_deref().unwrap_or("_"), kb.as_deref().unwrap_or("_")))
            }
            // Lane 540 (D1): a plain record or enum that holds a counted part.
            Ty::Chan(_) => Some("H".to_string()),
            Ty::Named(n) => self.cs_named_kind(&n),
            _ => None,
        }
    }

    /// Lane 540 (D1): the `T<name>;` kind of the plain record or enum `n`, or `None` (its `Str` parts then pin, as before). It is a
    /// plain (not `unique`) record or enum, not a resource, a foreign handle, a lowered `dyn` or a counted node, every field and payload
    /// of which is a scalar, a `Bool`, a `Unit`, a `Str`, an `Option` or `Result` of such a type, or a plain record or enum of the same
    /// kind, and at least one part is counted. A type that is not named here keeps every `Str` in it pinned (D2).
    fn cs_named_kind(&self, n: &str) -> Option<String> {
        let ti = self.types.get(n)?;
        if self.uniq.contains(n) || ti.resource || n.ends_with("$dyn") || self.group.contains(n) || self.ftypes.is_handle(n) {
            return None;
        }
        if self.is_rc(&Ty::Named(n.to_string())) {
            return None;
        }
        let parts: Vec<&Ty> = if ti.is_enum { ti.variants.iter().flat_map(|(_, ts)| ts.iter()).collect() } else { ti.fields.iter().map(|(_, t)| t).collect() };
        let mut counted = false;
        for t in parts {
            if self.cs_kind(t).is_some() {
                counted = true;
            } else if !self.cs_plain_part(t) {
                return None;
            }
        }
        if !counted {
            return None;
        }
        self.glue.borrow_mut().insert(n.to_string());
        Some(format!("T{};", self.type_cn(n)))
    }

    pub(crate) fn type_cn<'b>(&'b self, n: &'b str) -> &'b str {
        self.type_cnames.get(n).map_or(n, String::as_str)
    }

    pub(crate) fn static_cn<'b>(&'b self, n: &'b str) -> &'b str {
        self.static_cnames.get(n).map_or(n, String::as_str)
    }

    /// Lane 540 (D1): whether a part of a plain record or enum holds nothing counted and nothing that needs an owner of its own: a scalar,
    /// a `Bool`, a `Unit`, an `Option` or a `Result` of such parts, or a plain record or enum of them.
    fn cs_plain_part(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit => true,
            Ty::Opt(a) => !self.is_node(&a) && self.cs_plain_part(&a),
            Ty::Res(a, b) => self.cs_plain_part(&a) && self.cs_plain_part(&b),
            Ty::Named(n) => {
                let Some(ti) = self.types.get(&n) else { return false };
                if self.uniq.contains(&n) || ti.resource || n.ends_with("$dyn") || self.group.contains(&n) || self.ftypes.is_handle(&n) {
                    return false;
                }
                if self.is_rc(&Ty::Named(n.clone())) {
                    return false;
                }
                let parts: Vec<&Ty> = if ti.is_enum { ti.variants.iter().flat_map(|(_, ts)| ts.iter()).collect() } else { ti.fields.iter().map(|(_, t)| t).collect() };
                parts.into_iter().all(|t| self.cs_plain_part(t))
            }
            _ => false,
        }
    }

    /// Lane 350 (D2): whether the value of `e` carries a count of its own (+1) that the one who takes it owns: a producer, a user
    /// function's result, a literal (static: nothing to count), and a block, `if` or `match` (every arm's value is made owned by
    /// `expr_cs`). Everything else (a name, a field, an element, `raw_input`, `?`, a method) is a borrow of someone else's count.
    /// A wrong "yes" here is a double release, so the list is closed.
    fn cs_owned_kind(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Str(_) | ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::With { .. } | ExprKind::TryBlock(_) => true,
            // B-1529: `join()` moves the task's result out via `rt_result_copy` (disarming `rdrop`), so the caller owns its count.
            ExprKind::Method { name, args, .. } if name == "join" && args.is_empty() => true,
            // Lane 583 (D1, B-2022): an `arena` value is its block's value, made owned by `expr_cs` in `block`; `arena_block` hands it on
            // with `assign_rc`, which adds no count to a counted kind, so the keeper takes the block's count and a reader releases it.
            // Lane 905 (B-2022) undid lane 583's narrowing to a Str value: the arm answers true for every type, because the block's value
            // always holds the block's own count (expr_cs in `block`) and the answer is read only behind cs_kind or cs_emit.
            ExprKind::Arena { .. } => true,
            // Lane 540 (D3 (a)): a literal or a constructor of a counted plain record or enum holds one count per part (`struct_lit`,
            // `variant`); one of any other type is as before (a node literal and a literal of a `None` kind: a wrong "yes" is a double release).
            ExprKind::StructLit { name, .. } => self.cs_named_kind(name).is_some(),
            // Lane 583 (D2, B-2022): an arena record of a counted plain kind holds one count per part, as the literal does (`new_in`
            // reads its values with `expr_cs`); the two go together: either alone is a double release or a leak.
            ExprKind::NewIn { ty, .. } => self.cs_named_kind(ty).is_some(),
            ExprKind::Variant { ty, .. } => self.cs_named_kind(ty).is_some(),
            ExprKind::Binary { op, .. } => *op == BinOp::Add,
            ExprKind::Call { name, args, .. } => {
                if name == "raw_input" && !self.fn_idx.contains_key(name) {
                    return args.first().is_some_and(|a| self.cs_owned_kind(a));
                }
                // Lane 545 (D1): `own(x)` of a counted value is the value of `x` for the counting, but only where a reader or a keeper
                // granted the call (`expr_ro`, `expr_cs_with`: the answer is read before they take the grant back). An `own` that nobody
                // granted keeps its count where it was: its argument is read ungranted, a name is pinned and a producer is pinned by `expr`.
                if name == "own" && !self.fn_idx.contains_key(name) {
                    return args.len() == 1 && self.fx.cs_grant.contains(&(e as *const Expr as usize)) && self.cs_owned_through_own(&args[0]);
                }
                self.fn_idx.contains_key(name) || matches!(name.as_str(), "int_str" | "str_from_bytes" | "path_from_bytes" | "Ok" | "Err" | "Some" | "None" | "arg" | "race" | "vec_pop" | "channel" | "recv" | "try_recv")
            }
            _ => false,
        }
    }

    /// Lane 545 (D1): `cs_owned_kind` of the argument of a granted `own`; a nested unshadowed `own` is granted by the one around it.
    fn cs_owned_through_own(&self, a: &Expr) -> bool {
        match &a.kind {
            ExprKind::Call { name, args, .. } if name == "own" && !self.fn_idx.contains_key(name) => args.len() == 1 && self.cs_owned_through_own(&args[0]),
            _ => self.cs_owned_kind(a),
        }
    }

    /// Whether a part of `t` is still an unresolved type variable.
    fn unresolved(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Var(_) => true,
            Ty::Opt(a) => self.unresolved(&a),
            Ty::Res(a, b) => self.unresolved(&a) || self.unresolved(&b),
            Ty::Syncx(_, args) => args.iter().any(|a| self.unresolved(a)),
            _ => false,
        }
    }

    /// Lane 350 (D2): the retain (`r`) or pin (`p`) of the value in `place`. A type that is not yet known may turn out to be a
    /// counted one (`var y = None`, then `y = Some(s)`): the operation is then left as a marker that `resolve_late` fills in at the
    /// end of the function, because a holder registered after the type is known releases the value, and that release needs the retain.
    fn cs_emit(&mut self, op: char, place: &str, t: &Ty) {
        if let Some(k) = self.cs_kind(t) {
            let c = cs_code(op, &k, place);
            self.emit(c);
        } else if self.unresolved(t) {
            let marker = format!("/*CSL{}*/", self.fx.late.len());
            self.emit(marker.clone());
            self.fx.late.push((marker, op, place.to_string(), t.clone()));
        }
    }

    /// Lane 350 (D2): fills in the markers of `cs_emit` with the types as they are at the end of the function.
    /// Lane 589 (117.589 D1, D2): the markers of `cs_late_temp` (ops `R` and `D`) are filled with the retain and the release of the final
    /// kind; with no kind each marker leaves with its line and the `#line` line `emit` wrote before it. The `D` entry of the frame's drop list
    /// (`fx.all_owned`) gets the final kind, or leaves, before the frame's drops are taken from it.
    fn resolve_late(&mut self) {
        for (marker, op, place, t) in std::mem::take(&mut self.fx.late) {
            if op == 'V' {
                let kind = self.vec_cs_kind(&t);
                let e = format!("vcs:{}:{}", marker, place);
                match &kind {
                    Some(k) => self.fx.all_owned.iter_mut().filter(|a| **a == e).for_each(|a| *a = format!("vcs:{}:{}", k, place)),
                    None => self.fx.all_owned.iter_mut().filter(|a| **a == e).for_each(|a| *a = format!("vec:{}", place)),
                }
                let rep = match kind {
                    Some(k) => release(&format!("vcs:{}:{}", k, place)),
                    None => release(&format!("vec:{}", place)),
                };
                self.fx.body = self.fx.body.replace(&marker, &rep);
                continue;
            }
            if op == 'C' {
                let code = self.cs_kind(&t).map(|k| format!("for (size_t i_ = 0; i_ < {p}.len; i_++) {{ {d} }}", p = place, d = cs_code('d', &k, &format!("{}.data[i_]", place)))).unwrap_or_default();
                self.fx.body = if code.is_empty() { drop_marker_lines(&self.fx.body, &marker) } else { self.fx.body.replace(&marker, &code) };
                continue;
            }
            if op == 'R' || op == 'D' {
                let kind = self.cs_kind(&t);
                if op == 'D' {
                    for prefix in ["cs", "cst"] {
                        let e = format!("{}:{}:{}", prefix, marker, place);
                        match &kind {
                            Some(k) => self.fx.all_owned.iter_mut().filter(|a| **a == e).for_each(|a| *a = format!("{}:{}:{}", prefix, k, place)),
                            None => self.fx.all_owned.retain(|a| *a != e),
                        }
                    }
                }
                let code = kind.map(|k| cs_code(op.to_ascii_lowercase(), &k, &place)).unwrap_or_default();
                self.fx.body = if code.is_empty() { drop_marker_lines(&self.fx.body, &marker) } else { self.fx.body.replace(&marker, &code) };
                continue;
            }
            let code = self.cs_kind(&t).map(|k| cs_code(op, &k, &place)).unwrap_or_default();
            self.fx.body = self.fx.body.replace(&marker, &code);
        }
    }

    /// Lane 350 (D2): registers the counted temporary `p` (which holds one count) to be released at the end of its statement, on
    /// every exit and when a cancelled frame is dropped.
    fn cs_reg_temp(&mut self, p: &str, t: &Ty) {
        if !is_temp_name(p) {
            return;
        }
        if let Some(k) = self.cs_kind(t) {
            let e = format!("cst:{}:{}", k, p);
            self.fx.owned.push(e.clone());
            self.fx.all_owned.push(e);
        }
    }

    /// Lane 589 (117.589 D1, D2): the retain of the late-typed read `p` and its registration as a temporary of the statement, for a type that is
    /// still unresolved. The retain is the marker `/*CSR<n>*/` and the entry is `cst:/*CSD<n>*/:<p>`, whose release (`release`) is the marker
    /// `/*CSD<n>*/`, so the statement's end, its exits and a cancelled frame's drop release it with the kind `resolve_late` reads at the end of
    /// the function. A kind with no count removes every marker with its line and the entry (D2: the C is then byte for byte the old one).
    fn cs_late_temp(&mut self, p: &str, t: &Ty) {
        if !is_temp_name(p) {
            return;
        }
        let n = self.fx.late.len();
        let (rm, dm) = (format!("/*CSR{}*/", n), format!("/*CSD{}*/", n));
        self.emit(rm.clone());
        self.fx.late.push((rm, 'R', p.to_string(), t.clone()));
        self.fx.late.push((dm.clone(), 'D', p.to_string(), t.clone()));
        let e = format!("cst:{}:{}", dm, p);
        self.fx.owned.push(e.clone());
        self.fx.all_owned.push(e);
    }

    /// B-1530: emits a late `D` marker releasing `place` with its final counted kind (or dropped if not counted).
    fn cs_emit_late_d(&mut self, place: &str, t: &Ty) {
        let dm = format!("/*CSD{}*/", self.fx.late.len());
        self.emit(dm.clone());
        self.fx.late.push((dm, 'D', place.to_string(), t.clone()));
    }

    /// B-1530: registers a late-typed binding `place` on the owned stack and frame drop list using a `cs:/*CSD<n>*/:<place>` marker.
    fn cs_late_place(&mut self, place: &str, t: &Ty) {
        let dm = format!("/*CSD{}*/", self.fx.late.len());
        self.fx.late.push((dm.clone(), 'D', place.to_string(), t.clone()));
        self.own_place(&format!("cs:{}:{}", dm, place));
    }

    /// Lane 350 (D2): `expr` or `expr_mv` of `e` where the reader only looks at a name's value: a granted read of a counted name is
    /// a borrow, not a pin. A producer's result that nobody keeps is released with its statement.
    fn expr_ro(&mut self, e: &'a Expr, mv: bool) -> R<(String, Ty)> {
        let k = e as *const Expr as usize;
        self.fx.cs_grant.insert(k);
        let r = if mv { self.expr_mv(e) } else { self.expr(e) };
        // Lane 545 (D1): the answer for a granted `own` is read while the grant is still set.
        let owned = r.is_ok() && self.cs_owned_kind(e);
        self.fx.cs_grant.remove(&k);
        let (p, t) = r?;
        // A literal is static text: nothing to release.
        if !p.is_empty() && owned && !matches!(e.kind, ExprKind::Str(_)) {
            self.cs_reg_temp(&p, &t);
        }
        Ok((p, t))
    }

    /// Lane 350 (D2): `expr_mv` of `e` for a consumer that keeps the value (a binding, a result, an arm's value, a payload): the
    /// value comes back with a count of its own, a borrowed one retained.
    fn expr_cs(&mut self, e: &'a Expr) -> R<(String, Ty)> {
        self.expr_cs_with(e, true)
    }

    /// Lane 443 with lane 350: `expr_cs`, where `mv == false` reads the value with `expr` (a `let` of a lent node field takes nothing
    /// out of the node). A counted value is retained either way: a Str has no take-out, so its binding is an ordinary counted owner.
    fn expr_cs_with(&mut self, e: &'a Expr, mv: bool) -> R<(String, Ty)> {
        let k = e as *const Expr as usize;
        self.fx.cs_grant.insert(k);
        let r = if mv { self.expr_mv(e) } else { self.expr(e) };
        // Lane 545 (D1): the answer for a granted `own` is read while the grant is still set.
        let owned = r.is_ok() && self.cs_owned_kind(e);
        self.fx.cs_grant.remove(&k);
        let (p, t) = r?;
        if !p.is_empty() && !owned {
            self.cs_emit('r', &p, &t);
        }
        Ok((p, t))
    }

    fn tmp(&mut self, t: Ty) -> String {
        self.fx.counter += 1;
        let n = format!("t{}", self.fx.counter);
        self.fx.decls.push((t, n.clone()));
        format!("{}{}", self.pre(), n)
    }

    /// A Bytes place this function owns and frees at the end of its block.
    fn own_place(&mut self, place: &str) {
        self.fx.owned.push(place.to_string());
        self.fx.all_owned.push(place.to_string());
    }

    /// Lane 320 (D1): the owned-stack entry that frees the buffers of a value in `place` of type `t`, and the statements that
    /// empty `place` (a move of the value out of it), for a value held in a frame temporary across a suspension; `None` when
    /// the type owns no buffer the cancel drop knows how to free.
    fn cancel_entry(&mut self, place: &str, t: &Ty) -> R<Option<(String, String)>> {
        if self.maybe_rc(t) {
            return Ok(None);
        }
        Ok(if self.shallow(t) == Ty::Bytes {
            Some((place.to_string(), format!("{p}.p = NULL; {p}.n = 0;", p = place)))
        } else if matches!(self.shallow(t), Ty::Vec(_)) {
            Some((self.vec_entry(place, t), format!("{}.data = NULL;", place)))
        } else if let Some(m) = self.res_mask(t) {
            Some((format!("res:{}:{}", m, place), self.clear_res(place, &m)))
        } else if self.dyn_owned(t) {
            let h = self.helper('Y', t)?;
            Some((format!("dyn:{}:{}", h, place), format!("{}(&{}, 0);", h, place)))
        } else {
            None
        })
    }

    /// Lane 508 (D1, B-1683, B-1551): the fields of the record type `ty` that a rest pattern (`let Q { k, .. } = q;`) leaves unbound, from
    /// the consumed record `pv` (a plain record, not a node: a node's glue frees what it keeps, F2). Each one that owns a buffer is copied
    /// to a hidden local that no source name reaches and goes through the registration a bound field of its type has (`own_place`,
    /// `own_vec`, `own_res`, `own_binder`), so the scope end frees it once on every exit the bound fields have, and a cancelled riverflow's
    /// frame drop frees it too. A counted field is left alone (`maybe_rc`, as `cancel_entry`) unless it is a holder whose buffers outside the nodes are freed by tag.
    fn own_unbound_fields(&mut self, ty: &str, bound: &[String], pv: &str, line: usize) -> R<()> {
        let all = match self.types.get(ty) {
            Some(i) if !i.is_enum => i.fields.clone(),
            _ => return unsup(&format!("destructuring of `{}`", ty), line),
        };
        for (f, ft) in all {
            if bound.iter().any(|b| *b == f) {
                continue;
            }
            let res = self.res_mask(&ft);
            let kind = self.shallow(&ft);
            let dyn_owned = self.dyn_owned(&ft);
            let cs_owned = !self.is_rc(&Ty::Named(ty.to_string())) && self.cs_kind(&ft).is_some();
            // A counted field is left alone (its node is released by its count) unless it is a holder whose buffers outside the nodes are
            // freed by tag (`dyn_owned`, lane 445): those are this binding's alone.
            let owned = if self.maybe_rc(&ft) { dyn_owned } else { kind == Ty::Bytes || matches!(kind, Ty::Vec(_)) || res.is_some() || dyn_owned || cs_owned };
            if !owned {
                continue;
            }
            let place = self.local(ft.clone());
            self.emit(format!("{} = {}.f_{};", place, pv, f));
            self.emit(format!("(void){};", place));
            if kind == Ty::Bytes {
                self.own_place(&place);
            } else if matches!(kind, Ty::Vec(_)) {
                self.own_vec(&place, &ft);
            } else if let Some(m) = res {
                self.own_res(&place, &m);
            } else {
                self.own_binder(&place, &ft)?;
            }
        }
        Ok(())
    }

    /// Counted element kind of a `Vec`, if its elements carry counts (`Vec[Str]`, etc.).
    fn vec_cs_kind(&self, t: &Ty) -> Option<String> {
        match self.shallow(t) {
            Ty::Vec(elem) => self.cs_kind(&elem),
            _ => None,
        }
    }

    /// Owned entry for a `Vec` place (`vcs:<kind>:<place>` when elements are counted, or late `'V'` marker if unresolved, else `vec:<place>`).
    fn vec_entry(&mut self, place: &str, t: &Ty) -> String {
        match self.shallow(t) {
            Ty::Vec(elem) => {
                if let Some(k) = self.cs_kind(&elem) {
                    format!("vcs:{}:{}", k, place)
                } else if self.unresolved(&elem) {
                    let dm = format!("/*VCS{}*/", self.fx.late.len());
                    self.fx.late.push((dm.clone(), 'V', place.to_string(), t.clone()));
                    format!("vcs:{}:{}", dm, place)
                } else {
                    format!("vec:{}", place)
                }
            }
            _ => format!("vec:{}", place),
        }
    }

    /// A Vec place this function owns (lane 121): freed with its buffer on every exit, like a Bytes place.
    fn own_vec(&mut self, place: &str, t: &Ty) {
        let e = self.vec_entry(place, t);
        self.fx.owned.push(e.clone());
        self.fx.all_owned.push(e);
    }

    /// A handle place this function holds (lane 134): its riverflow is detached when the binding's scope ends, on every exit, and when
    /// a cancelled frame is dropped (`rf:` entry, `release`), unless the function may hold copies of a handle (`handle_shared`, the
    /// macro `RT_HS_<function>_` in the release). A move of the handle empties the place (`expr_mv`).
    /// Lane 928 (B-2205): also every by-value `Handle` parameter of a function (`gen_fn_body`), so the callee detaches the handle it was
    /// given; a move out of the parameter empties its place (`expr_mv`), so the detach does nothing then.
    fn own_handle(&mut self, place: &str) {
        self.fx.hs_used = true;
        let entry = format!("rf:{}:{}", self.fx.hs, place);
        self.own_place(&entry);
    }

    /// Lane 904 (B-1934), lane 928 (B-2269, B-2270), B-2220: the by-tag drop of the result of a handle of type `t`,
    /// when the result is counted, owns a buffer, or holds a resource (DECISIONS 118.72: runs `on_unwind` / closes
    /// host resources when the abandoned result is dropped).
    fn handle_drop(&mut self, t: &Ty) -> R<Option<String>> {
        let inner = match self.shallow(t) {
            Ty::Handle(x) => self.zonk(&x)?,
            _ => return Ok(None),
        };
        if !self.is_rc(&inner)
            && !self.owns_bytes(&inner, &mut HashSet::new())?
            && !self.owns_resource(&inner, &mut HashSet::new())
            && self.cs_kind(&inner).is_none()
            && !self.owns_cs_outside_nodes(&inner, &mut HashSet::new())?
        {
            return Ok(None);
        }
        Ok(Some(self.helper('Z', &inner)?))
    }

    /// Whether `t` contains a `Channel` anywhere.
    pub(crate) fn has_chan(&self, t: &Ty) -> bool {
        fn has(c: &Cg<'_>, t: &Ty, seen: &mut HashSet<String>) -> bool {
            match c.shallow(t) {
                Ty::Chan(_) => true,
                Ty::Opt(a) | Ty::Vec(a) | Ty::Cell(a) | Ty::Handle(a) => has(c, &a, seen),
                Ty::Res(a, b) => has(c, &a, seen) || has(c, &b, seen),
                Ty::Named(n) => {
                    if !seen.insert(n.clone()) {
                        return false;
                    }
                    c.types.get(&n).map_or(false, |ti| {
                        ti.fields.iter().any(|(_, ft)| has(c, ft, seen))
                            || ti.variants.iter().any(|(_, vt)| vt.iter().any(|x| has(c, x, seen)))
                    })
                }
                _ => false,
            }
        }
        has(self, t, &mut HashSet::new())
    }

    fn expr_has_chan_hint(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var(n) => self.lookup(n).map_or(false, |(_, t)| self.has_chan(&t)),
            ExprKind::StructLit { name, .. } | ExprKind::NewIn { ty: name, .. } | ExprKind::Variant { ty: name, .. } => self.has_chan(&Ty::Named(name.clone())),
            ExprKind::Call { name, args, .. } => match name.as_str() {
                "channel" => true,
                "Some" | "Ok" | "Err" | "own" | "raw_input" | "recv" | "try_recv" => args.first().is_some_and(|a| self.expr_has_chan_hint(a)),
                _ => self.fn_idx.get(name).map_or(false, |&fi| self.has_chan(&self.fns[fi].ret)),
            },
            ExprKind::Method { recv, name, .. } if name == "clone" => self.expr_has_chan_hint(recv),
            ExprKind::Field { base, .. } => self.expr_has_chan_hint(base),
            ExprKind::Block(b) => b.tail.as_ref().is_some_and(|t| self.expr_has_chan_hint(t)),
            ExprKind::If { then, els, .. } => {
                then.tail.as_ref().is_some_and(|t| self.expr_has_chan_hint(t))
                    || els.as_ref().and_then(|b| b.tail.as_ref()).is_some_and(|t| self.expr_has_chan_hint(t))
            }
            ExprKind::Match { arms, .. } => arms.iter().any(|a| self.expr_has_chan_hint(&a.body)),
            _ => false,
        }
    }

    fn task_hold_chans(&mut self, h: &str, p: &str, t: &Ty, seen: &mut HashSet<String>) -> R<()> {
        let t = self.zonk(t)?;
        if self.is_rc(&t) || self.dyn_owned(&t) {
            return Ok(());
        }
        match t {
            Ty::Chan(_) => {
                self.emit(format!("if ({p} > 0) rt_task_hold({h}, (int)({p} - 1));", p = p, h = h));
            }
            Ty::Opt(a) => {
                if self.has_chan(&a) {
                    self.emit(format!("if ({p}.tag == 1) {{", p = p));
                    self.task_hold_chans(h, &format!("{}.some", p), &a, seen)?;
                    self.emit("}".to_string());
                }
            }
            Ty::Res(a, b) => {
                if self.has_chan(&b) {
                    self.emit(format!("if ({p}.tag == 0) {{", p = p));
                    self.task_hold_chans(h, &format!("{}.u.ok", p), &b, seen)?;
                    self.emit("}".to_string());
                }
                if self.has_chan(&a) {
                    self.emit(format!("if ({p}.tag == 1) {{", p = p));
                    self.task_hold_chans(h, &format!("{}.u.err", p), &a, seen)?;
                    self.emit("}".to_string());
                }
            }
            Ty::Named(n) => {
                if !seen.insert(n.clone()) {
                    return Ok(());
                }
                let (is_enum, fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.is_enum, ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(()),
                };
                if is_enum {
                    for (vi, (_, ptys)) in variants.iter().enumerate() {
                        if ptys.iter().any(|pt| self.has_chan(pt)) {
                            self.emit(format!("if ({p}.tag == {vi}) {{", p = p, vi = vi));
                            for (j, pt) in ptys.iter().enumerate() {
                                self.task_hold_chans(h, &format!("{}.u.v{}.a{}", p, vi, j), pt, seen)?;
                            }
                            self.emit("}".to_string());
                        }
                    }
                } else {
                    for (f, ft) in &fields {
                        self.task_hold_chans(h, &format!("{}.f_{}", p, f), ft, seen)?;
                    }
                }
                seen.remove(&n);
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether an expression is a bare name of a handle binding (a move of it is `expr_mv`'s drop flag).
    fn is_handle_name(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var(name) => self.lookup(name).map_or(false, |(_, t)| matches!(self.shallow(&t), Ty::Handle(_))),
            _ => false,
        }
    }

    /// Whether a type holds a handle (lane 134): a handle, or a `Result`, `Option` or `Cell` that holds one. A type not yet known
    /// counts: it may turn out to be one.
    fn holds_handle(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Handle(_) | Ty::Var(_) => true,
            Ty::Res(a, b) => self.holds_handle(&a) || self.holds_handle(&b),
            Ty::Opt(a) | Ty::Cell(a) => self.holds_handle(&a),
            _ => false,
        }
    }

    /// Which payloads of a `Result` type are buffers it owns, if any: Bytes (`o` the Ok payload, `e` the Err payload) and
    /// Vec (lane 121: `O` and `E`).
    fn res_mask(&self, t: &Ty) -> Option<String> {
        match self.shallow(t) {
            // Lane 320 (D2, B-887): a payload that is a unique record holding Bytes is freed by tag with the whole `Result`
            // (`dyn_owned`, the `ddrop` helper), which also frees a Bytes or Vec payload of the same `Result`.
            _ if self.res_rec_payload(t) || self.res_holder_payload(t) => None,
            Ty::Res(e, x) => {
                let mut m = String::new();
                match self.shallow(&x) {
                    Ty::Bytes => m.push('o'),
                    Ty::Vec(_) => m.push('O'),
                    _ => {}
                }
                match self.shallow(&e) {
                    Ty::Bytes => m.push('e'),
                    Ty::Vec(_) => m.push('E'),
                    _ => {}
                }
                if m.is_empty() { None } else { Some(m) }
            }
            _ => None,
        }
    }

    /// Lane 320 (D2): whether `t` is a `Result` with a payload that is a plain unique record or enum holding a buffer. Such a
    /// `Result` is owned through the `ddrop` helper of the whole type (`dyn_owned`), not through a `res:` mask.
    fn res_rec_payload(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Res(e, x) => [&e, &x].iter().any(|p| self.rec_holds_bytes(p) || self.vec_cs_kind(p).is_some())
                || ([&e, &x].iter().any(|p| self.rec_holds_owned(p)) && [&e, &x].iter().any(|p| self.rec_holds_bytes(p) || matches!(self.shallow(p), Ty::Bytes | Ty::Vec(_)))),
            _ => false,
        }
    }

    /// Whether `t` is a plain (not resource, not counted, not node) record or enum that holds a Bytes or a Vec, directly or
    /// through other such records, a `Result` or an `Option`.
    fn rec_holds_bytes(&self, t: &Ty) -> bool {
        fn holds(c: &Cg<'_>, t: &Ty, seen: &mut HashSet<String>) -> bool {
            match c.shallow(t) {
                Ty::Bytes | Ty::Vec(_) => true,
                Ty::Res(a, b) => holds(c, &a, seen) || holds(c, &b, seen),
                Ty::Opt(a) => holds(c, &a, seen),
                Ty::Named(n) => {
                    if !seen.insert(n.clone()) {
                        return false;
                    }
                    match c.types.get(&n) {
                        Some(ti) => ti.fields.iter().any(|(_, ft)| holds(c, ft, seen)) || ti.variants.iter().any(|(_, v)| v.iter().any(|x| holds(c, x, seen))),
                        None => false,
                    }
                }
                _ => false,
            }
        }
        match self.shallow(t) {
            Ty::Named(n) if self.types.get(&n).is_some_and(|ti| !ti.resource) && !self.is_rc(t) && !self.is_node(t) => holds(self, t, &mut HashSet::new()),
            _ => false,
        }
    }

    /// B-1945: whether `t` is a plain or unique non-node record/enum holding Bytes, Vec, or Str outside nodes.
    fn rec_holds_owned(&self, t: &Ty) -> bool {
        fn holds(c: &Cg<'_>, t: &Ty, seen: &mut HashSet<String>) -> bool {
            match c.shallow(t) {
                Ty::Bytes | Ty::Vec(_) | Ty::Str | Ty::Chan(_) => true,
                Ty::Res(a, b) => holds(c, &a, seen) || holds(c, &b, seen),
                Ty::Opt(a) => holds(c, &a, seen),
                Ty::Named(n) => {
                    if !seen.insert(n.clone()) {
                        return false;
                    }
                    match c.types.get(&n) {
                        Some(ti) => ti.fields.iter().any(|(_, ft)| holds(c, ft, seen)) || ti.variants.iter().any(|(_, v)| v.iter().any(|x| holds(c, x, seen))),
                        None => false,
                    }
                }
                _ => false,
            }
        }
        match self.shallow(t) {
            Ty::Named(n) if self.types.get(&n).is_some_and(|ti| !ti.resource) && !self.is_rc(t) && !self.is_node(t) => holds(self, t, &mut HashSet::new()),
            _ => false,
        }
    }

    /// Lane 445 fix round 445b (B-697): whether `t` is a `Result` that is counted and has a payload that is a holder (a record or
    /// enum that is not itself a node, holds one, and owns a buffer outside every node: the counted `Ty::Named` arm of `dyn_owned`).
    /// Such a `Result` is owned through the `ddrop` helper of the whole type, as a `Result` of a plain record is (`res_rec_payload`):
    /// the helper frees the buffers by tag, and the counts are released by their own entries (`own_rc`), once each.
    fn res_holder_payload(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Res(e, x) => self.is_rc(t) && [&e, &x].iter().any(|p| self.holder_holds_bytes(p)),
            _ => false,
        }
    }

    /// Whether `t` is a holder: a record or enum, not a resource and not a node, that holds a counted node and also a Bytes or a Vec
    /// outside every node (directly, or through other plain records, a `Result` or an `Option`).
    fn holder_holds_bytes(&self, t: &Ty) -> bool {
        fn holds(c: &Cg<'_>, t: &Ty, seen: &mut HashSet<String>) -> bool {
            match c.shallow(t) {
                Ty::Bytes | Ty::Vec(_) => true,
                Ty::Res(a, b) => holds(c, &a, seen) || holds(c, &b, seen),
                Ty::Opt(a) => holds(c, &a, seen),
                Ty::Named(n) => {
                    if c.is_node(&Ty::Named(n.clone())) || !seen.insert(n.clone()) {
                        return false;
                    }
                    match c.types.get(&n) {
                        Some(ti) => ti.fields.iter().any(|(_, ft)| holds(c, ft, seen)) || ti.variants.iter().any(|(_, v)| v.iter().any(|x| holds(c, x, seen))),
                        None => false,
                    }
                }
                _ => false,
            }
        }
        match self.shallow(t) {
            Ty::Named(n) if self.types.get(&n).is_some_and(|ti| !ti.resource) && self.is_rc(t) && !self.is_node(t) => holds(self, t, &mut HashSet::new()),
            _ => false,
        }
    }

    /// Lane 904 (B-1932): `holder_holds_bytes` through nested `Option` layers (`Some(Some(h))`: the payload of the outer `Option` is itself an `Option`).
    fn opt_holder_deep(&self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Opt(x) => self.opt_holder_deep(&x),
            _ => self.holder_holds_bytes(t),
        }
    }

    /// Whether a `Result` type owns a Bytes or a resource in either payload, or an `Option` holds a resource (matched in place).
    fn res_owns(&self, t: &Ty) -> bool {
        self.res_mask(t).is_some()
            || self.opt_res_of(t).is_some()
            || match self.shallow(t) {
                Ty::Res(e, x) => self.resource_of(&e).is_some() || self.resource_of(&x).is_some(),
                _ => false,
            }
    }

    /// A `Result` place that owns Bytes payloads: freed (by tag) at the end of its block, on every exit, and when the
    /// riverflow is cancelled, like an owned Bytes place. A move out of it clears the payloads (`clear_res`).
    fn own_res(&mut self, place: &str, mask: &str) {
        self.own_place(&format!("res:{}:{}", mask, place));
    }

    /// The statements that empty the Bytes payloads of a `Result` place whose value was moved out of it.
    fn clear_res(&self, place: &str, mask: &str) -> String {
        let mut s = String::new();
        if mask.contains('o') {
            s.push_str(&format!("if ({p}.tag == 0) {{ {p}.u.ok.p = NULL; {p}.u.ok.n = 0; }} ", p = place));
        }
        if mask.contains('e') {
            s.push_str(&format!("if ({p}.tag == 1) {{ {p}.u.err.p = NULL; {p}.u.err.n = 0; }} ", p = place));
        }
        if mask.contains('O') {
            s.push_str(&format!("if ({p}.tag == 0) {{ {p}.u.ok.data = NULL; }} ", p = place));
        }
        if mask.contains('E') {
            s.push_str(&format!("if ({p}.tag == 1) {{ {p}.u.err.data = NULL; }} ", p = place));
        }
        s
    }

    fn local(&mut self, t: Ty) -> String {
        self.fx.counter += 1;
        let n = format!("v{}", self.fx.counter);
        self.fx.decls.push((t, n.clone()));
        format!("{}{}", self.pre(), n)
    }

    fn unit(&mut self) -> (String, Ty) {
        let t = self.tmp(Ty::Unit);
        self.emit(format!("{} = 0;", t));
        (t, Ty::Unit)
    }

    fn new_state(&mut self) -> usize {
        self.fx.nstate += 1;
        let k = self.fx.nstate;
        self.fx.resumes.push(k);
        k
    }

    /// The builtin `slice(b, off, n)` (R-SLC-1), unless the program defines its own `slice`: its value is a view of
    /// someone else's buffer, so it is never freed (not as a `let`, and not as a call temporary).
    fn is_slice_call(&self, e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Call { name, .. } if name == "slice") && !self.fn_idx.contains_key("slice")
    }

    /// Whether the Vec that `e` gives (through `expr`) is a buffer nothing else owns (lane 121): a call's or a literal's
    /// result, a `?` of a fresh value, or an `if`, `match` or block whose every value is one. A `slice` of a Vec is a copy,
    /// and a `borrow` call returns a copy too (`call_user` copies an alias). A name is read in place.
    /// Lane 511 (D1): so is the result of a `join` (the task's result is copied out, and no one else holds the buffer), and a field
    /// that `field` already read as the owner of a call result that nothing else names (`bag(k).items`, `mko(k).inner.items`): the
    /// read freed the record's other fields, so the Vec is the reader's to free. A field of a name, of a `borrow` and of a lent
    /// place was not recorded and is read in place.
    fn fresh_vec(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Call { .. } | ExprKind::VecLit(_) => true,
            ExprKind::Method { name, args, .. } if name == "join" && args.is_empty() => true,
            ExprKind::Field { .. } => self.fx.fresh_field_vecs.contains(&crate::tailcall::key(e)),
            ExprKind::Try(inner, _) => self.fresh_moved(inner),
            ExprKind::If { then, els, .. } => self.fresh_block(then) && els.as_ref().map_or(true, |b| self.fresh_block(b)),
            ExprKind::Block(b) | ExprKind::With { body: b, .. } => self.fresh_block(b),
            ExprKind::Match { arms, .. } => arms.iter().all(|a| self.fresh_moved(&a.body)),
            _ => false,
        }
    }

    /// Lane 928 (B-2272): a `join` call with no arguments. Its result is a copy moved out of the task record (`rt_result_copy`), and no
    /// name holds it, so a temporary read by a borrow is freed after the read, as an owned call result is.
    fn is_join(&self, e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Method { name, args, .. } if name == "join" && args.is_empty())
    }

    /// Lane 928 (B-2272): an owned call result or a joined result that no name holds (`owned_call`, see `is_join`).
    fn owned_call(&self, e: &Expr) -> bool {
        (matches!(e.kind, ExprKind::Call { .. }) || self.is_join(e)) && !self.is_borrow_expr(e)
    }

    /// Lane 516: a struct literal or an enum variant constructor builds a value no name owns yet (`struct_lit` and `variant` move every
    /// field in), so a `borrow` parameter it is given to lends a temporary the call site must free.
    fn fresh_literal(&self, e: &Expr) -> bool {
        matches!(e.kind, ExprKind::StructLit { .. } | ExprKind::Variant { .. })
    }

    /// Lane 516: the type is the lowering of a `dyn` (lane 507 builds `Trait$dyn::Impl(value)` around a value the caller may only lend).
    fn is_dyn_wrapper(&self, t: &Ty) -> bool {
        matches!(self.shallow(t), Ty::Named(n) if n.ends_with("$dyn"))
    }

    /// A value read by `expr_mv` (a block or arm tail, or a `?` operand): a name moves out of its place unless it borrows.
    fn fresh_moved(&self, e: &Expr) -> bool {
        // Lane 443 (fix round 443d): a tail that reads a name bound lent is not a buffer anything made.
        if self.yields_lent(e) {
            return false;
        }
        match &e.kind {
            ExprKind::Var(_) if self.yields_owned(e) => true,
            ExprKind::Var(n) => self.lookup(n).map_or(false, |(p, _)| !self.fx.borrowed.contains(&p)),
            _ => self.fresh_vec(e),
        }
    }

    /// Lane 443: the last `let` of `stmts` that binds `n` has a field read as its value, or the name of such a binding.
    fn binds_field_read(stmts: &[Stmt], n: &str) -> bool {
        match stmts.iter().rposition(|s| binds_name(s, n)) {
            Some(i) => match &stmts[i] {
                Stmt::Let { value, .. } => match &value.kind {
                    ExprKind::Field { .. } => true,
                    ExprKind::Var(m) => Self::binds_field_read(&stmts[..i], m),
                    _ => false,
                },
                _ => false,
            },
            None => false,
        }
    }

    /// Lane 443 (fix round 443b): `e`, read at the end of the blocks `scopes` (outermost first; each holds the statements of one block,
    /// whose scope is gone when the caller asks), can yield a name that a `let` of `scopes` binds, through `let` copies, blocks, `if`s and
    /// `match`es (every arm, whatever its pattern), to a node field read that lends (`node_field_place`). A name an arm pattern binds is
    /// the binder inside that arm, not the `let` (fix round 443d).
    fn traces_node_field(&self, scopes: &[&[Stmt]], e: &Expr) -> bool {
        let tail = |b: &Block| {
            let mut inner = scopes.to_vec();
            inner.push(&b.stmts);
            b.tail.as_ref().map_or(false, |t| self.traces_node_field(&inner, t))
        };
        match &e.kind {
            ExprKind::Var(n) => match let_binding_in(n, scopes) {
                Some((value, visible)) => self.node_field_place(value) || self.traces_node_field(&visible, value),
                None => false,
            },
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => tail(b),
            ExprKind::If { then, els, .. } => tail(then) || els.as_ref().map_or(false, |b| tail(b)),
            // Fix round 443d: every arm, whatever its pattern. A name the pattern binds is another variable inside the arm (`arm_shadow`).
            ExprKind::Match { arms, .. } => arms.iter().any(|a| {
                let shadow = arm_shadow(&a.pat);
                let mut inner = scopes.to_vec();
                inner.push(&shadow);
                self.traces_node_field(&inner, &a.body)
            }),
            _ => false,
        }
    }

    /// Lane 464 (D3): a name that a tail of the generated block, `if` or `match` `e` reads, that a `let` or an arm pattern inside `e` binds,
    /// and whose read was not recorded as lent or owned: its class cannot be read from a recorded read, and the old name
    /// lookup after its scope is gone is the bug this lane removes, so the caller refuses it instead of guessing.
    fn unclassified_tail(&self, e: &Expr) -> Option<(String, usize)> {
        if self.fx.borrowed.is_empty() {
            return None;
        }
        self.unclassified_in(&[], e)
    }

    fn unclassified_in(&self, scopes: &[&[Stmt]], e: &Expr) -> Option<(String, usize)> {
        let tail = |b: &Block| {
            let mut inner = scopes.to_vec();
            inner.push(&b.stmts);
            b.tail.as_ref().and_then(|t| self.unclassified_in(&inner, t))
        };
        match &e.kind {
            ExprKind::Var(n) => {
                let k = crate::tailcall::key(e);
                let known = self.fx.lent_reads.contains(&k) || self.fx.owned_reads.contains(&k);
                (!known && let_binding_in(n, scopes).is_some()).then(|| (n.clone(), e.line))
            }
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => tail(b),
            ExprKind::If { then, els, .. } => tail(then).or_else(|| els.as_ref().and_then(|b| tail(b))),
            ExprKind::Match { arms, .. } => arms.iter().find_map(|a| {
                let shadow = arm_shadow(&a.pat);
                let mut inner = scopes.to_vec();
                inner.push(&shadow);
                self.unclassified_in(&inner, &a.body)
            }),
            _ => None,
        }
    }

    /// Lane 443 (fix round 443d): `e`, already generated, can yield a read of a name bound lent (`fx.lent`): through blocks, `if`s and
    /// `match`es of any pattern kind. The reads were resolved when they were generated, with the real scopes (a shadowing `let`, an arm
    /// binder, an outer name of the same text), so this walks the syntax only and never looks a name up. Nothing is recorded before the
    /// expression is generated, so a caller that asks earlier gets `false` and keeps its syntactic judgement.
    fn yields_lent(&self, e: &Expr) -> bool {
        if self.fx.lent_reads.is_empty() {
            return false;
        }
        let tail = |b: &Block| b.tail.as_ref().map_or(false, |t| self.yields_lent(t));
        match &e.kind {
            // Lane 465: a node field read in place (`expr_mv`) is recorded too. A read is recorded lent or owned, never both: one in
            // both records is a bug of the recording, not of the program, and the answer would depend on which record is asked first.
            ExprKind::Var(_) | ExprKind::Field { .. } => {
                let k = crate::tailcall::key(e);
                assert!(
                    !(self.fx.lent_reads.contains(&k) && self.fx.owned_reads.contains(&k)),
                    "cgen invariant (lane 465): the read at line {} is recorded both lent and owned",
                    e.line
                );
                self.fx.lent_reads.contains(&k)
            }
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => tail(b),
            ExprKind::If { then, els, .. } => tail(then) || els.as_ref().map_or(false, |b| tail(b)),
            ExprKind::Match { arms, .. } => arms.iter().any(|a| self.yields_lent(&a.body)),
            _ => false,
        }
    }

    /// Lane 464 (D1): the read `e`, already generated, is a read of a name whose place is not a borrow (`owned_reads`).
    fn yields_owned(&self, e: &Expr) -> bool {
        matches!(e.kind, ExprKind::Var(_)) && self.fx.owned_reads.contains(&crate::tailcall::key(e))
    }

    /// Lane 443 (fix round 443d): records the read `e` of a name when the name's place is lent (see `yields_lent`). Lane 464 (D1): a
    /// read of a name whose place is not a borrow is recorded too (`owned_reads`), so the owned direction never needs a lookup either.
    /// While the function has no borrowed place every read is owned, so it is recorded without a lookup.
    fn note_lent_read(&mut self, e: &Expr) {
        if let ExprKind::Var(n) = &e.kind {
            // While the function has no borrowed place every name is owned, so the read is recorded without a lookup: a borrowed place
            // that a later `let` adds must not make a read generated before it look unrecorded (the refusal of `unclassified_tail`).
            if self.fx.borrowed.is_empty() {
                self.fx.owned_reads.insert(crate::tailcall::key(e));
                return;
            }
            if let Some((p, _)) = self.lookup(n) {
                let k = crate::tailcall::key(e);
                if self.fx.lent.contains(&p) {
                    self.fx.lent_reads.insert(k);
                } else if !self.fx.borrowed.contains(&p) {
                    self.fx.owned_reads.insert(k);
                }
                // A read of a `var` parameter (a place in `borrowed` that is not lent) is not recorded: its name is bound outside every
                // block that could shadow it, so a lookup after the scopes are gone finds it. A `borrow` parameter is lent (lane 465).
            }
        }
    }

    fn fresh_block(&self, b: &Block) -> bool {
        // Lane 443: a tail name that the block's own `let` binds (through `let` copies of names) to a field read that lends is not a buffer
        // the block made, whatever an outer name of the same text is (the block's scope is gone when this is asked). A `slice` or a call
        // result bound the same way is a copy the binding owns, as the `Let` arm treats it: not covered here.
        if let Some(t) = b.tail.as_deref().filter(|t| matches!(t.kind, ExprKind::Var(_))) {
            let ExprKind::Var(n) = &t.kind else { unreachable!() };
            if Self::binds_field_read(&b.stmts, n) && self.local_borrow(&b.stmts, t, false) {
                return false;
            }
        }
        // Lane 443 (fix round 443b): the same through a nested block, `if` or `match` (`{ let w = nd.v; let t = { w }; t }`).
        if let Some(t) = b.tail.as_deref() {
            if self.traces_node_field(&[&b.stmts], t) && self.local_borrow(&b.stmts, t, false) {
                return false;
            }
        }
        b.tail.as_ref().map_or(true, |t| self.fresh_moved(t))
    }

    /// Lane 927 (B-2215): the owned Bytes value `p` of `a` is only read by a text (`raw_line`, `print`, `log`, `eprint`), so the
    /// reader frees it: a call result that is not a slice or a borrow, or a block, `if` or `match` whose value is fresh.
    fn owned_bytes_read(&self, a: &Expr, p: &str) -> bool {
        is_temp_name(p)
            && (self.fx.owned_try_ok.contains(p)
                || match &a.kind {
                    ExprKind::Call { .. } => !self.is_slice_call(a) && !self.is_borrow_expr(a),
                    ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } => self.is_fresh_yield(a),
                    // Lane 928 (B-2272): a joined result read by a borrow is freed after the read.
                    _ => self.is_join(a) && !self.is_borrow_expr(a),
                })
    }

    /// B-683: a block, `if` or `match` whose every value is an owned buffer the expression itself made: a moved
    /// block-local (a `let` or `var` whose own value is fresh), an owned call result, or a nested yield of the same.
    /// Anything else is not approved: a method call (a Cell `get` lends its buffer), a field, an index, a borrow, or a
    /// name bound by a `let` of a borrow. The caller of a `borrow` parameter then owns that temporary and frees it after
    /// the call. Arena and `with` blocks are not included.
    fn is_fresh_yield(&self, e: &Expr) -> bool {
        self.fresh_yield_in(e, &[], true)
    }

    /// Lane 903 (B-2092): `is_fresh_yield` for a `with` value, looked through to its body's tail (a `with` is not a fresh yield on its
    /// own: the close of its resource belongs to the `with`). Used by the comparison operand and the `borrow` argument release only.
    fn fresh_with_yield(&self, e: &Expr) -> bool {
        self.fresh_with_yield_in(e, &[])
    }

    /// Lane 903 (B-2092, fix round 2): `fresh_with_yield` for a value inside the blocks `scopes`. A block whose tail is a `with` (`{ with d = mk(i)?
    /// { mkn(i).o } }`, the braces a comparison operand or a `borrow` argument wraps it in) is looked through to the `with`'s body.
    fn fresh_with_yield_in(&self, e: &Expr, scopes: &[&[Stmt]]) -> bool {
        match &e.kind {
            ExprKind::With { body, .. } => self.fresh_block_yield(body, scopes, true),
            ExprKind::Block(b) => {
                let mut inner: Vec<&[Stmt]> = scopes.to_vec();
                inner.push(&b.stmts);
                b.tail.as_ref().map_or(false, |t| self.fresh_with_yield_in(t, &inner))
            }
            _ => false,
        }
    }

    /// `is_fresh_yield` for an expression read inside the blocks `scopes` (outermost first; each holds the statements
    /// before the point of the read, because the block scopes are gone when the caller asks). `owned_binds` says whether
    /// a name that no `let` and no scope binds is a pattern binding that moves an owned value out (see `Match`).
    fn fresh_yield_in(&self, e: &Expr, scopes: &[&[Stmt]], owned_binds: bool) -> bool {
        match &e.kind {
            ExprKind::Block(b) => self.fresh_block_yield(b, scopes, owned_binds),
            ExprKind::If { then, els, .. } => {
                self.fresh_block_yield(then, scopes, owned_binds)
                    && els.as_ref().map_or(false, |b| self.fresh_block_yield(b, scopes, owned_binds))
            }
            ExprKind::Match { scrut, arms } => {
                // An arm's pattern binds a part of the scrutinee: an owned call result moves it out, a borrow does not.
                let binds = owned_binds && matches!(scrut.kind, ExprKind::Call { .. }) && !self.is_borrow_expr(scrut);
                !arms.is_empty() && arms.iter().all(|a| self.fresh_value_in(&a.body, scopes, binds))
            }
            _ => false,
        }
    }

    fn fresh_block_yield(&self, b: &Block, scopes: &[&[Stmt]], owned_binds: bool) -> bool {
        let mut inner: Vec<&[Stmt]> = scopes.to_vec();
        inner.push(&b.stmts);
        b.tail.as_ref().map_or(false, |t| self.fresh_value_in(t, &inner, owned_binds))
    }

    /// One value of a yielding expression (see `is_fresh_yield`). A name bound by a `let` or `var` of the expression's
    /// blocks is fresh when that binding's own value is an owned call result (or a fresh yield); a name bound by no
    /// scope is a pattern binding, owned only when `owned_binds`; any other outer name is fresh unless it is a borrow.
    fn fresh_value_in(&self, v: &Expr, scopes: &[&[Stmt]], owned_binds: bool) -> bool {
        if self.yields_lent(v) {
            return false;
        }
        match &v.kind {
            ExprKind::Var(n) => match let_binding_in(n, scopes) {
                Some((value, visible)) => match &value.kind {
                    ExprKind::Call { .. } => !self.is_borrow_expr(value),
                    // Lane 510 (D1, B-1350): a record built by a struct literal is a value the binding owns.
                    ExprKind::StructLit { .. } => true,
                    ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } => {
                        self.fresh_yield_in(value, &visible, owned_binds)
                    }
                    // Lane 903 (B-2092): a `let` chain (`let y = x; y`) is as fresh as the `let` it copies; a field the `let` took out
                    // of a node is an owned value (the Field arm below).
                    // Lane 924 (B-2247, B-2266): the Var/Field arm of `fresh_value_in` treats a field read as fresh only while the checker keeps it a borrow
                    // (E0102, E0103); tests/own_contract_a2b2.rs pins those refusals. Re-run leak_901 to leak_903 before relaxing one.
                // The other two sites are the statement-end free and `hand_on` in `field` (B-2247, B-2282).
                    ExprKind::Var(_) | ExprKind::Field { .. } => self.fresh_value_in(value, &visible, owned_binds),
                    _ => false,
                },
                // Lane 464 (D1): a read recorded as owned is fresh without a lookup after its scope is gone.
                None if self.yields_owned(v) => true,
                None => match self.lookup(n) {
                    Some((p, _)) => !self.fx.borrowed.contains(&p),
                    None => owned_binds,
                },
            },
            ExprKind::Call { .. } => !self.is_borrow_expr(v),
            ExprKind::StructLit { .. } => true,
            // Lane 510 (D1, B-1347): a field `expr_mv` took out of a node (the node is bound inside the expression, or the read was not in
            // place) is an owned value the read made: the node keeps an empty field.
            ExprKind::Field { .. } => self.fx.taken_reads.contains(&crate::tailcall::key(v)),
            ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } => self.fresh_yield_in(v, scopes, owned_binds),
            _ => false,
        }
    }

    /// The expression yields a borrow of a buffer someone else owns: a call returning `borrow[..]`, a `Cell` `get`, a
    /// borrowed place, a field read of a place that lends or of a borrow (lane 290), or an `if`, `match` or block whose
    /// value is one of those. Every site that frees, drops or owns the value of an expression asks this first (117.298).
    fn is_borrow_expr(&self, e: &Expr) -> bool {
        // Lane 443 (fix round 443d): a value that reads a name bound lent is a borrow, whatever the syntax between (`yields_lent`).
        if self.yields_lent(e) {
            return true;
        }
        match &e.kind {
            // Lane 464 (D1): a read recorded as owned is not a borrow, whatever a name of the same text outside its scope is.
            ExprKind::Var(_) if self.yields_owned(e) => false,
            ExprKind::Var(n) => self.lookup(n).map_or(false, |(p, _)| self.fx.borrowed.contains(&p)),
            ExprKind::Call { name, .. } if self.is_slice_call(e) => {
                let _ = name;
                true
            }
            ExprKind::Call { name, .. } => self
                .fns
                .iter()
                .find(|f| f.def.name == *name)
                .map_or(false, |f| f.def.ret.as_ref().map_or(false, |r| r.name == "borrow")),
            ExprKind::If { then, els, .. } => self.tail_borrow(then, false) || els.as_ref().map_or(false, |b| self.tail_borrow(b, false)),
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => self.tail_borrow(b, false),
            ExprKind::Match { arms, .. } => arms.iter().any(|a| self.is_borrow_expr(&a.body)),
            // Lane 298 (117.298 A1): a `Cell` `get` lends the cell's value. After mono.rs every user method is a plain call, so a
            // `get` with no argument that reaches cgen is the builtin (`method` refuses any other).
            ExprKind::Method { name, args, .. } if name == "get" && args.is_empty() => true,
            // Lane 290 (B-806, R-OWN-11): a field read never moves. Bound by a `let`, a field of a place that lends (a
            // chain of fields on a name that does not go through a lane 120 node) or of a borrow (a `borrow` call)
            // is a borrow of the root's buffer, so the binding frees nothing; a field of an owned call result is not.
            ExprKind::Field { base, .. } => match self.field_chain(e) {
                Ok(Some((_, _, via))) => !via,
                _ => self.is_borrow_expr(base),
            },
            _ => false,
        }
    }

    /// Every value `e` can give is a borrow (117.298 A3): `is_borrow_expr` for a leaf, every tail for an `if`, block or `match`.
    fn all_borrow(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::If { then, els, .. } => self.tail_borrow(then, true) && els.as_ref().map_or(false, |b| self.tail_borrow(b, true)),
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => self.tail_borrow(b, true),
            ExprKind::Match { arms, .. } => arms.iter().all(|a| self.all_borrow(&a.body)),
            _ => self.is_borrow_expr(e),
        }
    }

    /// The tail of a block yields a borrow (`all`: wholly). A name the block's own `let` binds is out of scope when this is
    /// asked, so it is judged by that `let`: its declared `borrow` type or its value (117.298 A1: `{ let t = idr(r); t }`).
    fn tail_borrow(&self, b: &Block, all: bool) -> bool {
        b.tail.as_ref().map_or(false, |t| self.local_borrow(&b.stmts, t, all))
    }

    fn local_borrow(&self, stmts: &[Stmt], e: &Expr, all: bool) -> bool {
        self.local_borrow_in(&[], stmts, e, all)
    }

    /// `local_borrow` for a read inside blocks nested in `outer` (the statements of the enclosing blocks before the point of the read,
    /// outermost first; their scopes are gone when the caller asks): a name that `stmts` do not bind is looked up there (lane 443).
    fn local_borrow_in(&self, outer: &[&[Stmt]], stmts: &[Stmt], e: &Expr, all: bool) -> bool {
        // Lane 443 (fix round 443b): a block, `if` or `match` whose tails reach a name bound to a lent node field read is judged by those
        // tails with the enclosing statements in scope (`{ let t = nd.buf; match k { 0 => t, _ => t } }`).
        if matches!(e.kind, ExprKind::Block(_) | ExprKind::Arena { .. } | ExprKind::With { .. } | ExprKind::If { .. } | ExprKind::Match { .. }) {
            let mut sc = outer.to_vec();
            sc.push(stmts);
            if self.traces_node_field(&sc, e) {
                return self.value_borrow(outer, stmts, e, all);
            }
        }
        if let ExprKind::Var(n) = &e.kind {
            let bound = |ss: &[Stmt]| ss.iter().rposition(|s| binds_name(s, n));
            let mut found = bound(stmts).map(|i| (outer.len(), &stmts[..i], &stmts[i]));
            if found.is_none() {
                found = (0..outer.len()).rev().find_map(|k| bound(outer[k]).map(|i| (k, &outer[k][..i], &outer[k][i])));
            }
            match found {
                // A Vec a `borrow` call returns is a copy the binding owns (`call_user`), as at the `let` itself.
                Some((k, pre, Stmt::Let { ty, value, .. })) => {
                    let copy = matches!(&value.kind, ExprKind::Call { name, .. } if self.fns.iter().any(|f| f.def.name == *name && matches!(f.ret, Ty::Vec(_))));
                    // Lane 443 (D1): a name the block's own `let` binds to a node field read lends too (`{ let t = nd.buf; t }`).
                    return ty.as_ref().map_or(false, |d| d.name == "borrow")
                        || (!copy && (self.node_field_place(value) || self.value_borrow(&outer[..k.min(outer.len())], pre, value, all)));
                }
                Some(_) => return false,
                None => {}
            }
        }
        if all { self.all_borrow(e) } else { self.is_borrow_expr(e) }
    }

    /// The value `v` of a `let` that follows the statements `pre`, inside the blocks `outer`: a block or `if` is judged by its tails with
    /// `pre` and its own statements in scope (`{ let t = nd.buf; let u = { t }; u }`).
    fn value_borrow(&self, outer: &[&[Stmt]], pre: &[Stmt], v: &Expr, all: bool) -> bool {
        let tail = |b: &Block| {
            b.tail.as_ref().map_or(false, |t| {
                let mut o = outer.to_vec();
                o.push(pre);
                self.local_borrow_in(&o, &b.stmts, t, all)
            })
        };
        match &v.kind {
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => tail(b),
            ExprKind::If { then, els, .. } if all => tail(then) && els.as_ref().map_or(false, |b| tail(b)),
            ExprKind::If { then, els, .. } => tail(then) || els.as_ref().map_or(false, |b| tail(b)),
            // Fix round 443d: every arm, whatever its pattern; a name the pattern binds is the binder inside the arm (`arm_shadow`).
            ExprKind::Match { arms, .. } => {
                let arm = |a: &Arm| {
                    let shadow = arm_shadow(&a.pat);
                    let mut o = outer.to_vec();
                    o.push(pre);
                    self.local_borrow_in(&o, &shadow, &a.body, all)
                };
                if all { !arms.is_empty() && arms.iter().all(arm) } else { arms.iter().any(arm) }
            }
            _ => self.local_borrow_in(outer, pre, v, all),
        }
    }

    /// The tails of `e` (an `if`, block or `match` whose tails mix a borrow and an owned value) that are wholly a borrow, into
    /// `out` (`Fx::scrub`); a tail that mixes is followed into its own tails.
    fn borrow_tails(&self, e: &Expr, out: &mut Vec<usize>) {
        let mut tail = |t: &Expr| {
            if self.all_borrow(t) {
                out.push(crate::tailcall::key(t));
            } else if self.is_borrow_expr(t) {
                self.borrow_tails(t, out);
            }
        };
        match &e.kind {
            ExprKind::If { then, els, .. } => {
                for b in std::iter::once(then).chain(els.as_ref()) {
                    if let Some(t) = &b.tail {
                        tail(t);
                    }
                }
            }
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => {
                if let Some(t) = &b.tail {
                    if !self.all_borrow(t) {
                        self.borrow_tails(t, out);
                    }
                }
            }
            ExprKind::Match { arms, .. } => arms.iter().for_each(|a| tail(&a.body)),
            _ => {}
        }
    }

    /// The copy of a borrowed tail that `place` (an `if` or `match` result) received owns nothing: empty its buffers (117.298 A3).
    fn scrub_copy(&mut self, tail: &Expr, place: &str, t: &Ty) -> R<()> {
        if !self.fx.scrub.contains(&crate::tailcall::key(tail)) {
            return Ok(());
        }
        if let Some(m) = self.res_mask(t) {
            let c = self.clear_res(place, &m);
            self.emit(c);
        } else if self.dyn_owned(t) {
            let h = self.helper('Y', t)?;
            self.emit(format!("{}(&{}, 0);", h, place));
        }
        Ok(())
    }

    /// Lane 318: the name a chain of field reads starts from.
    fn root_name(e: &Expr) -> Option<&str> {
        match &e.kind {
            ExprKind::Var(n) => Some(n),
            ExprKind::Field { base, .. } => Self::root_name(base),
            _ => None,
        }
    }

    /// Lane 318: the scope index of the binding a chain of field reads starts from.
    fn root_index(&self, e: &Expr) -> Option<usize> {
        if !matches!(e.kind, ExprKind::Field { .. }) {
            return None;
        }
        let n = Self::root_name(e)?;
        let i = self.fx.scopes.iter().rposition(|(s, _, _)| s == n)?;
        // Lane 495 (D1): a copy of a call-result node binding was bound where its chain began, as far as a read position is concerned: the
        // node outlives a block that the first binding of the chain outlives.
        Some(self.fx.shared.get(&self.fx.scopes[i].1).map_or(i, |o| (*o).min(i)))
    }

    /// Lane 495 (D1): the scope index of the first binding of the chain that the value `e` of a `let` being bound at index `own` belongs
    /// to, when `e` reads a node field off a call result (`shared_fields`) or a name in `shared` (`shared_reads`), through blocks, `if`s and
    /// `match`es: the highest index of its tails (the arms may hold different nodes, and the youngest first binding bounds them all). `None`
    /// for any other value.
    fn shared_origin(&self, e: &Expr, own: usize) -> Option<usize> {
        let tail = |b: &Block| b.tail.as_ref().and_then(|t| self.shared_origin(t, own));
        match &e.kind {
            ExprKind::Var(_) => self.fx.shared_reads.get(&crate::tailcall::key(e)).copied(),
            ExprKind::Field { .. } => self.fx.shared_fields.contains(&crate::tailcall::key(e)).then_some(own),
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => tail(b),
            ExprKind::If { then, els, .. } => [tail(then), els.as_ref().and_then(|b| tail(b))].into_iter().flatten().max(),
            ExprKind::Match { arms, .. } => arms.iter().filter_map(|a| self.shared_origin(&a.body, own)).max(),
            _ => None,
        }
    }

    /// Lane 318: `e` reads a field through a lane 120 node, which a consuming position takes out (`expr_mv`), from a binding
    /// that was in scope before the read position (`bound`: the names a block or arm inside it binds, which die with it, each with
    /// whether it is a `borrow` alias).
    /// Lane 510 (D2, B-1346): a field read through a name the read position binds as an alias of a borrow (`{ let d = lend(c); d.more }`)
    /// is a read of the owner's field too: `expr_mv` never takes a field out through a lent root (`lent_root`), so the copy shares the
    /// owner's buffer and the scrutinee must own nothing. The alias is a `let` of a borrow (`let_is_alias`), judged by its own `let`
    /// because its scope is gone when this is asked, so no type is needed (a plain record's field read is lent the same way).
    fn node_field(&self, e: &Expr, bound: &[(String, bool)]) -> bool {
        if !matches!(e.kind, ExprKind::Field { .. }) {
            return false;
        }
        match Self::root_name(e).map(|n| bound.iter().rev().find(|(b, _)| b == n)) {
            None => false,
            Some(Some((_, alias))) => *alias,
            Some(None) => matches!(self.field_chain(e), Ok(Some((_, _, true)))),
        }
    }

    /// Lane 510: the `let` that binds a name after the statements `pre` is a `borrow` alias: its declared type is `borrow`, or its value
    /// lends (`local_borrow_in`: a call returning `borrow`, a name or node field read that lends, a block, `if` or `match` of those), or
    /// it copies a name that is an alias: one an enclosing construct of the read position binds (`bound`, with its own flag), or one bound
    /// before the read position whose place is lent (`fx.lent`: `let a = lend(e); ... { let b = a; b.more }`).
    fn let_is_alias(&self, pre: &[Stmt], bound: &[(String, bool)], ty: &Option<Type>, value: &Expr) -> bool {
        let copy = matches!(&value.kind, ExprKind::Call { name, .. } if self.fns.iter().any(|f| f.def.name == *name && matches!(f.ret, Ty::Vec(_))));
        // Lane 885 (B-1884): a name bound earlier in the same block is looked up in `bound` first, where `block_binds` has already pushed
        // its flag, so `let e = b;` after `let b = a;` (a lent `a`) is an alias too. Only a name that `pre` binds and `bound` lacks is
        // answered false: it is not the outer lent local, and falling through to `lookup` would take the outer name's flag.
        let alias_copy = match &value.kind {
            ExprKind::Var(n) => match bound.iter().rev().find(|(b, _)| b == n) {
                Some((_, alias)) => *alias,
                None if pre.iter().any(|s| binds_name(s, n)) => false,
                None => self.lookup(n).map_or(false, |(p, _)| self.fx.lent.contains(&p)),
            },
            _ => false,
        };
        alias_copy || ty.as_ref().map_or(false, |d| d.name == "borrow") || (!copy && (self.node_field_place(value) || self.value_borrow(&[], pre, value, false)))
    }

    /// The names a block binds with its statements, each with whether it is a `borrow` alias (`let_is_alias`).
    fn block_binds(&self, b: &Block, bound: &mut Vec<(String, bool)>) {
        for (i, s) in b.stmts.iter().enumerate() {
            match s {
                Stmt::Let { name, ty, value, .. } => {
                    let alias = self.let_is_alias(&b.stmts[..i], bound, ty, value);
                    bound.push((name.clone(), alias));
                }
                Stmt::Var { name, .. } => bound.push((name.clone(), false)),
                Stmt::LetPair { tx, rx, .. } => bound.extend([(tx.clone(), false), (rx.clone(), false)]),
                Stmt::LetFields { fields, .. } => bound.extend(fields.iter().map(|f| (f.clone(), false))),
                _ => {}
            }
        }
    }

    /// The names an arm pattern binds.
    fn arm_binds(p: &Pat, bound: &mut Vec<(String, bool)>) {
        match p {
            Pat::Bind(n) => bound.push((n.clone(), false)),
            Pat::Variant { binds, .. } => bound.extend(binds.iter().map(|n| (n.clone(), false))),
            _ => {}
        }
    }

    /// Lane 318: every value `e` can give is a node field read in place when `e` is a read position (the tails that
    /// `read_tail` reaches: blocks, `if` and `match` only).
    fn all_read(&self, e: &Expr, bound: &mut Vec<(String, bool)>) -> bool {
        let tail = |b: &Block, bound: &mut Vec<(String, bool)>| {
            let mark = bound.len();
            self.block_binds(b, bound);
            let r = b.tail.as_ref().map_or(false, |t| self.all_read(t, bound));
            bound.truncate(mark);
            r
        };
        match &e.kind {
            ExprKind::If { then, els, .. } => tail(then, bound) && els.as_ref().map_or(false, |b| tail(b, bound)),
            ExprKind::Block(b) => tail(b, bound),
            // Lane 486 (D1): an `arena` or `with` block is read through to its block's tail; its own name is bound inside it.
            ExprKind::Arena { name, block, .. } | ExprKind::With { name, body: block, .. } => {
                bound.push((name.clone(), false));
                let r = tail(block, bound);
                bound.pop();
                r
            }
            ExprKind::Match { arms, .. } => arms.iter().all(|a| {
                let mark = bound.len();
                Self::arm_binds(&a.pat, bound);
                let r = self.all_read(&a.body, bound);
                bound.truncate(mark);
                r
            }),
            _ => self.node_field(e, bound),
        }
    }

    /// Lane 318: the tails of `e` (an `if`, block or `match` that mixes node fields and other values) that are wholly node
    /// fields read in place, into `out` (`Fx::scrub`); a tail that mixes is followed into its own tails.
    fn read_tails(&self, e: &Expr, bound: &mut Vec<(String, bool)>, out: &mut Vec<usize>) {
        let mark = bound.len();
        match &e.kind {
            ExprKind::If { then, els, .. } => {
                for b in std::iter::once(then).chain(els.as_ref()) {
                    let m = bound.len();
                    self.block_binds(b, bound);
                    if let Some(t) = &b.tail {
                        self.read_tail_of(t, bound, out);
                    }
                    bound.truncate(m);
                }
            }
            ExprKind::Block(b) => {
                self.block_binds(b, bound);
                if let Some(t) = &b.tail {
                    if !self.all_read(t, bound) {
                        self.read_tails(t, bound, out);
                    }
                }
            }
            // Lane 486 (D1): the wrapper of an `arena` or `with` block is looked through, as a block (its own name bound inside it).
            ExprKind::Arena { name, block: b, .. } | ExprKind::With { name, body: b, .. } => {
                bound.push((name.clone(), false));
                self.block_binds(b, bound);
                if let Some(t) = &b.tail {
                    if !self.all_read(t, bound) {
                        self.read_tails(t, bound, out);
                    }
                }
            }
            ExprKind::Match { arms, .. } => {
                for a in arms {
                    let m = bound.len();
                    Self::arm_binds(&a.pat, bound);
                    self.read_tail_of(&a.body, bound, out);
                    bound.truncate(m);
                }
            }
            _ => {}
        }
        bound.truncate(mark);
    }

    fn read_tail_of(&self, t: &Expr, bound: &mut Vec<(String, bool)>, out: &mut Vec<usize>) {
        if self.all_read(t, bound) {
            out.push(crate::tailcall::key(t));
        } else {
            self.read_tails(t, bound, out);
        }
    }

    fn lookup(&self, name: &str) -> Option<(String, Ty)> {
        self.fx.scopes.iter().rev().find(|(n, _, _)| n == name).map(|(_, p, t)| (p.clone(), t.clone()))
    }

    fn fn_index(&self, name: &str, line: usize) -> R<usize> {
        match self.fn_idx.get(name) {
            Some(&i) => Ok(i),
            None => unsup(&format!("call of `{}`", name), line),
        }
    }

    fn require_sm(&self, what: &str, line: usize) -> R<()> {
        if self.fx.sm {
            Ok(())
        } else {
            unsup(&format!("internal: {} outside a state machine", what), line)
        }
    }

    /// Count `n` operations of the interpreter against the running on_unwind deadline (see `rt_tick`).
    fn tk(&mut self, n: usize) {
        if self.fx.ticks {
            self.emit(format!("rt_tick({});", n));
        }
    }

    /// A tail call skips `extra` operations of the plain call it replaces (the caller's jumps, pops and return). They
    /// run after the callee returns, so `tc_owed` collects them and the plain call that started the chain pays them.
    fn owe(&mut self, extra: usize) {
        if self.fx.ticks && extra > 0 {
            self.owed_used = true;
            self.emit(format!("tc_owed += {};", extra));
        }
    }

    /// The call of the C closer of the foreign handle type `res` on the hidden pointer of `place` (lane 315 D1), with a leading
    /// space for the inline form; empty for every other resource.
    fn handle_close_code(&self, res: &str, place: &str) -> String {
        match res {
            "DeadlineScope" | "CancelScope" if self.types.contains_key(res) => {
                format!(" rt_ctx_scope_exit(({p}).f_stack_serial, ({p}).f_owned_cancel_handle);", p = place)
            }
            _ if is_syncx_resource_c(res) && !self.types.contains_key(res) => {
                format!(" rt_syncx_close_res(({p}).handle, ({p}).kind);", p = place)
            }
            _ => match self.ftypes.closer(res) {
                Some(c) if self.ftypes.is_handle(res) => format!(" {}(({}).f_rt_handle);", c, place),
                _ => String::new(),
            },
        }
    }

    /// The resource type a type is, if it is one.
    fn resource_of(&self, t: &Ty) -> Option<String> {
        match self.shallow(t) {
            Ty::Named(n) if self.types.get(&n).map_or(false, |i| i.resource) => Some(n),
            Ty::Syncx(n, _) if is_syncx_resource_c(&n) => Some(n),
            _ => None,
        }
    }

    fn res_close_err_ty(&self, res: &str, line: usize) -> R<Ty> {
        if let Some(closes) = self.types.get(res).and_then(|i| i.closes.clone()) {
            return self.conv_ty(&Type { name: closes, args: Vec::new(), source: None, region: None }, line);
        }
        if is_syncx_resource_c(res) {
            if self.types.contains_key("SyncxErr") {
                return Ok(Ty::Named("SyncxErr".to_string()));
            }
            return Ok(Ty::Unit);
        }
        self.conv_ty(&Type { name: String::new(), args: Vec::new(), source: None, region: None }, line)
    }

    /// A resource binding in a state machine's frame (or a failing plain frame when spawns exist) is registered for unwinding (R-OWN-9).
    fn bind_resource(&mut self, place: &str, t: &Ty) {
        if !self.fx.sm && (!self.plain_needs_clean(self.cur_fi) || self.fns[self.cur_fi].unwinder || self.fx.borrowed.contains(place)) {
            return;
        }
        // Lane 590: the frame place this place was just copied from, if any (`Fx::uw_alias`), read before the registration is emitted.
        let src = {
            let mut lines = self.fx.body.lines().rev().filter(|l| !l.starts_with('#'));
            match (lines.next(), lines.next()) {
                (Some(v), Some(a)) if v == format!("(void){};", place) => a
                    .strip_prefix(&format!("{} = ", place))
                    .and_then(|r| r.strip_suffix(';'))
                    .filter(|s| s.starts_with("f->") || (s.starts_with('v') && s.len() > 1 && s[1..].bytes().all(|b| b.is_ascii_digit())))
                    .map(str::to_string),
                _ => None,
            }
        };
        let nparts = self.node_res_parts(place, t);
        if nparts.is_empty() {
            for stmt in self.resource_regs(place, t) {
                self.emit(stmt);
            }
        } else {
            let mut entries = Vec::new();
            for (node_expr, tag_opt, _, k) in nparts {
                let ser = self.local(Ty::Int(IntTy::Int));
                let init = match tag_opt {
                    Some(tag) => format!("{ser} = ({p}.tag == {tag} && {ne} != NULL) ? (*{ne}).f_rt_serial : 0;", ser = ser, p = place, tag = tag, ne = node_expr),
                    None => format!("{ser} = ({ne} != NULL) ? (*{ne}).f_rt_serial : 0;", ser = ser, ne = node_expr),
                };
                self.emit(init);
                self.emit(format!("rt_slot_push(&{ne}, &{ser}, sizeof({ne}), {k});", ne = node_expr, ser = ser, k = k));
                entries.push((node_expr, tag_opt, ser, k));
            }
            self.fx.res_serials.insert(place.to_string(), entries);
        }
        // Lane 590 (B-2043): the frame's drop leaves the counts of this place to a queued copy of its payload (`frame_release`).
        if let Some(q) = self.uw_queued_test(place, t) {
            self.fx.uw_regs.insert(place.to_string(), q);
            if let Some(s) = src {
                self.fx.uw_alias.push((place.to_string(), s));
            }
        }
    }

    /// B-2047: resource parts inside `place` (of type `t`) whose resource type is a recursive node (`S_R*`).
    fn node_res_parts(&self, place: &str, t: &Ty) -> Vec<(String, Option<usize>, String, usize)> {
        let mut parts = Vec::new();
        if let Some(n) = self.resource_of(t) {
            if self.is_node(&Ty::Named(n.clone())) {
                parts.push((place.to_string(), None, n.clone(), self.unw[&n]));
            }
            return parts;
        }
        if let Some(n) = self.opt_res_of(t) {
            if self.is_node(&Ty::Named(n.clone())) {
                parts.push((place.to_string(), None, n.clone(), self.unw[&n]));
            }
            return parts;
        }
        if let Ty::Res(e, x) = self.shallow(t) {
            for (tag, part, field) in [(0, *x, "ok"), (1, *e, "err")] {
                if let Some(n) = self.resource_of(&part) {
                    if self.is_node(&Ty::Named(n.clone())) {
                        parts.push((format!("{}.u.{}", place, field), Some(tag), n.clone(), self.unw[&n]));
                    }
                }
            }
        }
        parts
    }

    fn clear_node_serial(&mut self, place: &str) {
        if let Some(entries) = self.fx.res_serials.get(place).cloned() {
            for (_, _, ser, _) in entries {
                self.emit(format!("{} = 0;", ser));
            }
        }
    }

    fn res_has_node_res(&self, t: &Ty) -> bool {
        matches!(self.shallow(t), Ty::Res(e, x) if self.resource_of(&e).is_some_and(|n| self.is_node(&Ty::Named(n))) || self.resource_of(&x).is_some_and(|n| self.is_node(&Ty::Named(n))))
    }

    /// Lane 590 (B-2043, ruling 118.48 (4)): the C test that is 1 while the running riverflow's unwind queue holds a copy of a payload
    /// that `resource_regs` registers for `place` (of type `t`) and that holds a counted node: the `uwq` helper of the payload's
    /// resource type on its serial, behind the tag of an `Option` or of a `Result`'s variant, one term per such payload. `None` when no
    /// registered payload holds a counted node, so the frame's drop of a place whose resources hold none is as before.
    fn uw_queued_test(&mut self, place: &str, t: &Ty) -> Option<String> {
        // (resource type, tag test, payload, is_node): the payloads `resource_regs` registers, in its order.
        let mut parts: Vec<(String, String, String, bool)> = Vec::new();
        if let Some(n) = self.resource_of(t) {
            let nd = self.is_node(&Ty::Named(n.clone()));
            parts.push((n, if nd { format!("{} != NULL", place) } else { String::new() }, place.to_string(), nd));
        }
        if let Some(n) = self.opt_res_of(t) {
            let nd = self.is_node(&Ty::Named(n.clone()));
            if nd {
                parts.push((n, format!("{} != NULL", place), place.to_string(), true));
            } else {
                parts.push((n, format!("{}.tag == 1", place), format!("{}.some", place), false));
            }
        }
        if let Ty::Res(e, x) = self.shallow(t) {
            for (tag, part, field) in [(0, *x, "ok"), (1, *e, "err")] {
                if let Some(n) = self.resource_of(&part) {
                    let nd = self.is_node(&Ty::Named(n.clone()));
                    let pl = format!("{}.u.{}", place, field);
                    let tag_chk = if nd { format!("{}.tag == {} && {} != NULL", place, tag, pl) } else { format!("{}.tag == {}", place, tag) };
                    parts.push((n, tag_chk, pl, nd));
                }
            }
        }
        let mut terms = Vec::new();
        for (n, tag, payload, nd) in parts {
            if !self.is_rc(&Ty::Named(n.clone())) {
                continue;
            }
            let q = self.helper('U', &Ty::Named(n)).ok()?;
            let ser = if nd { format!("{}->f_rt_serial", payload) } else { format!("{}.f_rt_serial", payload) };
            terms.push(if tag.is_empty() {
                format!("{}({})", q, ser)
            } else {
                format!("{} && {}({})", tag, q, ser)
            });
        }
        match terms.len() {
            0 => None,
            1 => terms.pop(),
            _ => Some(terms.iter().map(|t| format!("({})", t)).collect::<Vec<_>>().join(" || ")),
        }
    }

    /// `(cond, val_expr, serial_expr, uw_idx)` for every resource slot inside `place` of type `t`.
    fn resource_slot_specs(&self, place: &str, t: &Ty) -> Vec<(Option<String>, String, String, usize)> {
        let mut slots = Vec::new();
        if let Some(n) = self.resource_of(t) {
            slots.push((None, place.to_string(), format!("{place}.f_rt_serial"), self.unw[&n]));
        }
        if let Some(n) = self.opt_res_of(t) {
            slots.push((Some(format!("{place}.tag == 1")), format!("{place}.some"), format!("{place}.some.f_rt_serial"), self.unw[&n]));
        }
        if let Ty::Res(e, x) = self.shallow(t) {
            for (tag, part, field) in [(0, *x, "ok"), (1, *e, "err")] {
                if let Some(n) = self.resource_of(&part) {
                    slots.push((Some(format!("{place}.tag == {tag}")), format!("{place}.u.{field}"), format!("{place}.u.{field}.f_rt_serial"), self.unw[&n]));
                }
            }
        }
        slots
    }

    /// The statements that register the resources `place` (of type `t`) holds for unwinding: the one text of a state
    /// machine's state-0 prologue (`bind_resource`) and of the `_enter` function of a spawn target (`assemble`, lane 522), which
    /// registers the parameters of a riverflow cancelled before its first step.
    fn resource_regs(&self, place: &str, t: &Ty) -> Vec<String> {
        let mut regs = Vec::new();
        if let Some(n) = self.resource_of(t) {
            let k = self.unw[&n];
            regs.push(format!("rt_slot_push(&{p}, &{p}.f_rt_serial, sizeof({p}), {k});", p = place, k = k));
        }
        // An `Option[R]` of a resource registers its payload when it is `Some` (lane 315 for handles, lane 533 for every resource: a
        // cancelled or failed riverflow unwinds it).
        if let Some(n) = self.opt_res_of(t) {
            let k = self.unw[&n];
            regs.push(format!(
                "if ({p}.tag == 1) rt_slot_push(&{p}.some, &{p}.some.f_rt_serial, sizeof({p}.some), {k});",
                p = place, k = k
            ));
        }
        // A `Result` that holds a resource registers the payload of its live variant (lane 038).
        if let Ty::Res(e, x) = self.shallow(t) {
            for (tag, part, field) in [(0, *x, "ok"), (1, *e, "err")] {
                if let Some(n) = self.resource_of(&part) {
                    let k = self.unw[&n];
                    regs.push(format!(
                        "if ({p}.tag == {tag}) rt_slot_push(&{p}.u.{f}, &{p}.u.{f}.f_rt_serial, sizeof({p}.u.{f}), {k});",
                        p = place, tag = tag, f = field, k = k
                    ));
                }
            }
        }
        regs
    }

    /// The resource type an `Option[R]` holds, if it is one: a user `resource type`, a host `File`, `Conn` or `Listener`, or a
    /// foreign handle (lane 533, B-1026: R-OWN-9 unwinds a resource by the riverflow that owns it, not by the shape that holds
    /// it; lane 315 fix B1 had limited this to handles). One predicate for the places that treat an `Option` payload as a
    /// resource in a frame: `resource_regs` registers it, `unregister_res` clears it on a move, `res_owns` matches it in place and
    /// `own_dyn` leaves a payload that owns a buffer to its unwound copy in the frame's drop (T62 interaction fix). A resource type
    /// that holds a counted node is named too (lane 590, ruling 118.48 (4) lifts (3)'s exception): the frame's drop leaves the
    /// payload's counts to its queued copy (`uw_queued_test`, `frame_release`), as for the bare and `Result` forms.
    fn opt_res_of(&self, t: &Ty) -> Option<String> {
        if let Ty::Opt(x) = self.shallow(t) {
            return self.resource_of(&x);
        }
        None
    }

    /// The statements that deactivate the unwind registration of the resource payloads of a `Result` place whose value
    /// moved elsewhere (the new owner registers its own copy).
    fn unregister_res(&self, place: &str, t: &Ty) -> String {
        let mut s = String::new();
        if let Some(n) = self.opt_res_of(t) {
            if self.is_node(&Ty::Named(n)) {
                s.push_str(&format!("{p} = NULL; ", p = place));
            } else {
                s.push_str(&format!("if ({p}.tag == 1 && {p}.some.f_rt_serial != 0) {p}.some.f_rt_serial = 0; ", p = place));
            }
        }
        if let Ty::Res(e, x) = self.shallow(t) {
            for (tag, part, field) in [(0, *x, "ok"), (1, *e, "err")] {
                if let Some(n) = self.resource_of(&part) {
                    if self.is_node(&Ty::Named(n)) {
                        s.push_str(&format!("if ({p}.tag == {tag} && {p}.u.{f} != NULL) {p}.u.{f} = NULL; ", p = place, tag = tag, f = field));
                    } else {
                        s.push_str(&format!("if ({p}.tag == {tag} && {p}.u.{f}.f_rt_serial != 0) {p}.u.{f}.f_rt_serial = 0; ", p = place, tag = tag, f = field));
                    }
                }
            }
        }
        s
    }

    /// An expression in a move position (interp.rs `expr_move`): a bare name is moved out of its binding, so a
    /// resource value moved here is not unwound by its old owner (R-OWN-9). A Bytes name moved here empties its
    /// place (the NULL pointer is the drop flag), so its owner's scope-end free is a no-op (F25).
    fn expr_mv(&mut self, e: &'a Expr) -> R<(String, Ty)> {
        // Lane 318: a field read in a read position is not a take-out; any other kind goes to `expr`, which hands the flag on.
        let rd = std::mem::take(&mut self.fx.read_tail);
        self.note_lent_read(e);
        if let ExprKind::Var(name) = &e.kind {
            if let Some((place, lty)) = self.lookup(name) {
                // A `unique` counted value (it owns a Bytes) moves; a shareable one is copied (R-OWN-8).
                // Lane 485 (D1): a lent place (`fx.lent`: a node `let` of a borrow, which holds a count of its own but is not in
                // `fx.borrowed`) is never emptied: the checker refuses every consuming use of it, so a copy of it is a read, which
                // retains the node (the copy's count is released at the end of its scope) and leaves the source readable. Every
                // emptying line below tests `held`; only a counted place (a node, or a record, enum or `Option` that holds one and owns
                // no buffer outside its nodes) can be lent without being borrowed (Stmt::Let).
                // Lane 495 (D1): nor is a node binding of a call-result field, or a copy of one (`fx.shared`); its read is recorded for `shared_origin`.
                let shared = self.fx.shared.get(&place).copied();
                if let Some(o) = shared {
                    self.fx.shared_reads.insert(crate::tailcall::key(e), o);
                }
                // Lanes 884, 911 and 917 (B-2104, B-2248): a block-local call-result field that leaves its block as the block's value is not
                // taken out here. The value stays a borrow of the field (the checker refuses an owning consumer of it), and the call-result
                // owner that lane 923 kept (`call_owners`, `split_kept`) frees the buffer once at the enclosing level, also on every jump.
                // Lane 884's take (emptying the owner here) left the buffer unowned in `match` arms whose tail is a nested block or a
                // `let w = { t }` copy: the outer `let` does not register the value as owned, so nothing freed it (B-2248).
                let held = self.fx.borrowed.contains(&place) || self.fx.lent.contains(&place) || shared.is_some();
                // Lane 485 (D4, within D1): the read of a lent place is recorded lent even while the function has no borrowed place
                // (`note_lent_read` then records every read owned, but a node `let` of a borrow is lent without being borrowed), so a
                // copy of it (`let x = v;`, `{ let x = v; x.buf }`) is lent too: never emptied, and no field is taken out through it.
                if self.fx.lent.contains(&place) {
                    let k = crate::tailcall::key(e);
                    self.fx.owned_reads.remove(&k);
                    self.fx.lent_reads.insert(k);
                }
                let is_res_move = self.resource_of(&lty).is_some() || self.opt_res_of(&lty).is_some() || self.res_has_node_res(&lty);
                let mv = !self.group.is_empty()
                    && self.is_rc(&lty)
                    && !held
                    && (is_res_move || self.owns_bytes(&lty, &mut HashSet::new())?);
                self.fx.cs_ok = self.fx.cs_grant.contains(&(e as *const Expr as usize));
                let (t, ty) = self.var_rc(name, e.line, mv)?;
                if !self.group.is_empty() {
                    self.reg_temp(&t, &ty);
                }
                if self.resource_of(&ty).is_some() && !held {
                    if self.is_node(&ty) {
                        self.emit(format!("{} = NULL;", place));
                    } else {
                        self.emit(format!("if ({p}.f_rt_serial != 0) {p}.f_rt_serial = 0;", p = place));
                    }
                    self.clear_node_serial(&place);
                }
                if self.shallow(&ty) == Ty::Bytes && !held {
                    self.emit(format!("{p}.p = NULL; {p}.n = 0;", p = place));
                }
                if matches!(self.shallow(&ty), Ty::Vec(_)) && !held {
                    self.emit(format!("{p}.data = NULL;", p = place));
                }
                // A handle moved out of its binding leaves 0 behind (lane 134): the old place's scope-end `rt_detach` then does
                // nothing, so the new holder's riverflow stays attached until its own scope ends. The value was copied above.
                if matches!(self.shallow(&ty), Ty::Handle(_)) && !held {
                    self.emit(format!("{} = 0;", place));
                }
                // A `Result` that owns a Bytes payload is moved whole: its place no longer owns the buffer.
                if let Some(m) = self.res_mask(&ty) {
                    if !held {
                        let c = self.clear_res(&place, &m);
                        self.emit(c);
                    }
                }
                // A lowered `unique dyn` that owns Bytes is moved whole too (lane 129, B-653).
                if !held && self.dyn_owned(&ty) {
                    let h = self.helper('Y', &ty)?;
                    self.emit(format!("{}(&{}, 0);", h, place));
                }
                // ... and one that holds a resource is no longer unwound through its old place.
                if !held {
                    let c = self.unregister_res(&place, &ty);
                    if !c.is_empty() {
                        self.emit(c);
                    }
                    self.clear_node_serial(&place);
                }
                return Ok((t, ty));
            }
        }
        // A field of a node that owns a Bytes (directly or in a Result) and is read in a consuming position is moved out:
        // the node keeps an empty field, so its drop glue frees what is left once (R-OWN-11 take-out).
        // Lane 465: nor is a field read through a lent root (a `borrow` parameter, a name bound to a borrow): this function owns nothing
        // of that node. A node field read in place is a borrow of the node's buffer, recorded so that the `let`, block, `if` or `match`
        // that yields it is judged lent (`yields_lent`) and frees nothing.
        let in_place = rd.map_or(false, |d| self.root_index(e).map_or(false, |i| i < d)) || self.lent_root(e);
        if in_place && !self.group.is_empty() && matches!(self.field_chain(e), Ok(Some((_, _, true)))) {
            self.fx.lent_reads.insert(crate::tailcall::key(e));
        }
        if !self.group.is_empty() && !in_place {
            if let ExprKind::Field { .. } = &e.kind {
                let r = self.expr(e)?;
                if !self.is_rc(&r.1) && (self.owns_bytes(&r.1, &mut HashSet::new())? || self.dyn_owned(&r.1)) {
                    if let Some((place, _, true)) = self.field_chain(e)? {
                        self.take_out_memset(&place);
                        self.fx.taken_reads.insert(crate::tailcall::key(e));
                    }
                }
                return Ok(r);
            }
        }
        self.fx.read_tail = rd;
        self.expr(e)
    }

    /// Lane 443 (D1): `e` is a field read of a name's chain of fields that goes through a lane 120 node (a place, not a call result).
    /// A `Result` or `Option` field is not one: the checker reads a `let` of it as the take-out (types.rs `take_out`, 117.293 A1, which
    /// moves the node), so its take-out stays (b684_ok10).
    fn node_field_place(&self, e: &Expr) -> bool {
        matches!(e.kind, ExprKind::Field { .. })
            && matches!(self.field_chain(e), Ok(Some((_, ft, true))) if !matches!(self.shallow(&ft), Ty::Res(..) | Ty::Opt(_)))
    }

    /// Lane 465: `e` is a chain of field reads whose root name's place is lent (`fx.lent`: a `borrow` parameter, a `let` of a borrow).
    fn lent_root(&self, e: &Expr) -> bool {
        matches!(e.kind, ExprKind::Field { .. })
            && Self::root_name(e).and_then(|n| self.lookup(n)).map_or(false, |(p, _)| self.fx.lent.contains(&p))
    }

    /// Lane 465: a tail of the block, `if` or `match` `e` (through blocks, `if`s and `match`es) is a field read of a `Result` or
    /// `Option` type, which a `let` takes out (`node_field_place`), so the `let` keeps the take-out for its tails as well.
    fn res_opt_field_tail(&self, e: &Expr) -> bool {
        let tail = |b: &Block| b.tail.as_ref().map_or(false, |t| self.res_opt_field_tail(t));
        match &e.kind {
            ExprKind::Field { .. } => {
                matches!(self.field_chain(e), Ok(Some((_, ft, _))) if matches!(self.shallow(&ft), Ty::Res(..) | Ty::Opt(_)))
            }
            ExprKind::Block(b) | ExprKind::Arena { block: b, .. } | ExprKind::With { body: b, .. } => tail(b),
            ExprKind::If { then, els, .. } => tail(then) || els.as_ref().map_or(false, |b| tail(b)),
            ExprKind::Match { arms, .. } => arms.iter().any(|a| self.res_opt_field_tail(&a.body)),
            _ => false,
        }
    }

    /// The C place of a chain of field reads on a name, its type, and whether the chain goes through a node.
    fn field_chain(&self, e: &Expr) -> R<Option<(String, Ty, bool)>> {
        match &e.kind {
            ExprKind::Var(v) => Ok(self.lookup(v).map(|(place, ty)| (place, ty, false))),
            ExprKind::Field { base, name } => {
                let (bp, bt, via) = match self.field_chain(base)? {
                    Some(x) => x,
                    None => return Ok(None),
                };
                let sn = match self.shallow(&bt) {
                    Ty::Named(n) => n,
                    _ => return Ok(None),
                };
                let ft = self.field_ty(&sn, name, e.line)?;
                let place = format!("{}.f_{}", self.dv(&bt, &bp), name);
                Ok(Some((place, ft, via || self.is_node(&bt))))
            }
            _ => Ok(None),
        }
    }

    /// Whether an expression is a bare name of a Bytes binding (a move of it is `expr_mv`'s clearing).
    fn is_bytes_name(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Var(name) => self.lookup(name).map_or(false, |(_, t)| self.shallow(&t) == Ty::Bytes),
            _ => false,
        }
    }

    /// Code that returns from a state machine (its slots are released first).
    fn ret_sm(&self, value_code: &str) -> String {
        if self.fx.sm {
            format!("f->ret = {}; rt_slot_pop(f->smark); return RT_RET;", value_code)
        } else {
            format!("/*RT_PLAIN_EXIT*/ return {};", value_code)
        }
    }

    /// The initializer of a plain function's local: `{0}`, or `{}` for a struct with no field (`{0}` has an excess element
    /// there, which `-Wall -Werror` rejects; an on_unwind body can hold one, e.g. an `AppError` temporary).
    fn zero_init(&self, t: &Ty) -> &'static str {
        match self.shallow(t) {
            Ty::Named(n) if self.types.get(&n).map_or(false, |i| !i.is_enum && i.fields.is_empty()) => "{}",
            _ => "{0}",
        }
    }

    fn gen_fn(&mut self, fi: usize) -> R<FnOut> {
        // The allocation profile numbers its sites in emission order: a body generated twice (below) would miss them, so an
        // on_unwind function is not wrapped in a profile build.
        if self.prof.is_some() && self.fns[fi].unwinder {
            self.fns[fi].wrap = false;
        }
        let out = self.gen_fn_body(fi)?;
        // A wrapped on_unwind function that owns a buffer would lose it when the deadline abandons the unwind (the abandon
        // jumps out of the plain body; a frame's drop frees only what the frame holds): it stays a state machine.
        if out.wrap && self.fns[fi].unwinder && !out.drops.is_empty() {
            self.fns[fi].wrap = false;
            return self.gen_fn_body(fi);
        }
        Ok(out)
    }

    fn gen_fn_body(&mut self, fi: usize) -> R<FnOut> {
        self.cur_fi = fi;
        let def: &'a FnDef = self.fns[fi].def;
        let wrap = self.fns[fi].wrap;
        let sm = self.fns[fi].sm && !wrap;
        let ret = self.fns[fi].ret.clone();
        let ptys = self.fns[fi].params.clone();
        let borrow_vec_ret = def.ret.as_ref().map_or(false, |r| r.name == "borrow") && matches!(ret, Ty::Vec(_));
        self.fx = Fx { sm, ret: ret.clone(), borrow_vec_ret, ticks: self.reach[fi], hs: self.cnames[fi].clone(), ..Fx::default() };
        let mut param_places = Vec::new();
        for (p, t) in def.params.iter().zip(ptys.iter()) {
            self.fx.counter += 1;
            let bare = format!("v{}", self.fx.counter);
            let place = format!("{}{}", self.pre(), bare);
            // A `var` parameter is a pointer to the caller's slot (R-VAR-3): its place is the slot itself.
            let is_var = p.ty.name == "var";
            self.fx.params.push((t.clone(), bare.clone(), is_var));
            let place = if is_var { format!("(*{})", place) } else { place };
            if is_var {
                self.fx.cs_vars.insert(place.clone());
            }
            if p.ty.name == "borrow" || is_var {
                self.fx.borrowed.insert(place.clone());
            }
            // Lane 465 (D1 (c)): a `borrow` parameter is recorded lent where it is registered, so `note_lent_read` records every read of
            // it and a node field read through it is never taken out of the caller's node (`expr_mv`). A `var` parameter is not: the
            // function may move out of the caller's slot.
            if p.ty.name == "borrow" {
                self.fx.lent.insert(place.clone());
            }
            self.fx.scopes.push((p.name.clone(), place.clone(), t.clone()));
            param_places.push((place, t.clone()));
        }
        // Lane 221 (DECISIONS 116.183 D2; docs/design/FFI_DESIGN.md section 4): the C body of a `@foreign` function is the call
        // of its symbol, each buffer lowered to a pointer and a `size_t` length; its Caiman body (a stand-in, or the generated
        // stop) is for the interpreter only and is not emitted.
        if let Some(sym) = def.foreign_symbol() {
            return self.gen_foreign_body(fi, &sym, &param_places);
        }
        if let Some(spec) = crate::rodata_lib::ro_fn_spec(&def.name) {
            return self.gen_ro_synthetic_body(fi, &spec);
        }
        if self.fns[fi].rec {
            self.emit(format!("RT_STACK_CHECK(\"{}\");", c_escape(&def.name)));
        }
        if sm {
            self.emit("f->smark = rt_slot_mark();".to_string());
            for (place, t) in &param_places {
                self.bind_resource(place, t);
            }
            self.fx.res_param_serials = self.fx.res_serials.clone();
        } else if self.plain_needs_clean(fi) && !self.fns[fi].unwinder {
            for (place, t) in &param_places {
                if !self.fx.borrowed.contains(place) {
                    self.bind_resource(place, t);
                }
            }
        }
        // A Bytes parameter is owned by the function: the caller gave up its buffer by moving it in (R-OWN-2).
        // `unique Bytes` is the same value and the same move, so it is owned the same way. A move of the parameter
        // in the body clears its place. It sits at the bottom of the owned stack.
        for (p, (place, _)) in def.params.iter().zip(param_places.iter()) {
            let plain_bytes = |t: &Type| t.name == "Bytes" && t.args.is_empty();
            let owned_bytes = plain_bytes(&p.ty) || (p.ty.name == "unique" && p.ty.args.len() == 1 && plain_bytes(&p.ty.args[0]));
            if owned_bytes {
                self.own_place(&place);
            }
        }
        // A by-value Vec parameter (lane 121) is owned by the callee, as a Bytes parameter is.
        for (p, (place, t)) in def.params.iter().zip(param_places.iter()) {
            if p.ty.name != "borrow" && p.ty.name != "var" && matches!(self.shallow(t), Ty::Vec(_)) {
                self.own_vec(place, t);
            }
        }
        // A counted parameter (lane 120) was given a count of its own by the caller (`call_user`, `spawn`): this function
        // releases it. A `borrow` or `var` parameter is the caller's.
        for (p, (place, t)) in def.params.iter().zip(param_places.iter()) {
            if p.ty.name != "borrow" && p.ty.name != "var" {
                let t = t.clone();
                self.own_rc(place, &t, false);
            }
        }
        // Lane 928 (B-2205): a by-value `Handle` parameter is the callee's (the checker keeps a handle a move type, so the callee is its only
        // owner); a move out of it empties the place (`expr_mv`), so the detach at the scope end does nothing then.
        for (p, (place, t)) in def.params.iter().zip(param_places.iter()) {
            if p.ty.name != "borrow" && p.ty.name != "var" && matches!(self.shallow(t), Ty::Handle(_)) {
                self.own_handle(place);
            }
        }
        // A `unique dyn` parameter whose implementors hold Bytes is owned the same way (lane 129, B-653).
        for (p, (place, t)) in def.params.iter().zip(param_places.iter()) {
            if p.ty.name != "borrow" && p.ty.name != "var" && self.dyn_owned(t) {
                self.own_dyn(place, t)?;
            }
        }
        // A `Result` parameter that carries a Bytes payload is owned the same way (lane 038).
        for ((p, (place, t)), _) in def.params.iter().zip(param_places.iter()).zip(0..) {
            if p.ty.name != "borrow" && p.ty.name != "var" {
                if let Some(m) = self.res_mask(t) {
                    self.own_res(place, &m);
                }
            }
        }
        // Whether the body's value is an alias (a borrowed parameter's buffer) that the caller must not free: it is copied.
        let alias = self.fx.borrow_vec_ret && !self.fresh_block(&def.body);
        // R-TCE-1: a lowered self tail call assigns the parameters and jumps here (after the stack check and parameters).
        if !sm {
            self.fx.tail = crate::tailcall::lowered(def, &self.tgroup);
            self.fx.self_musttail = crate::tailcall::sites(def, &self.tgroup).iter().any(|s| s.reason.is_none() && s.callee.is_some());
            // Lane 927 (B-2209, B-2214): a lowered self tail call gives each Str parameter a count of its own (`tail_self_call`), and
            // the jump to `tc_top` leaves the parameter's previous buffer to its slot `tco_i`. The slot starts empty and is released
            // at every exit the emitter knows, so the count the call put in the parameter is never without an owner.
            if !self.fx.tail.is_empty() && !self.fx.self_musttail {
                for (p, (_, t)) in def.params.iter().zip(param_places.iter()) {
                    if p.ty.name != "var" && self.shallow(t) == Ty::Str {
                        let l = self.local(Ty::Str);
                        if self.lib_mode {
                            self.emit(format!("{} = (rt_str){{ (const char*)\"\", 0, NULL }};", l));
                        } else {
                            self.emit(format!("{} = (rt_str){{ (const char*)\"\", 0 }};", l));
                        }
                        self.own_place(&format!("cs:S:{}", l));
                        self.fx.tco.push(Some(l));
                    } else {
                        self.fx.tco.push(None);
                    }
                }
            }
        }
        let label_at = self.fx.body.len();
        let (bp, bt) = self.block(&def.body)?;
        self.unify(&bt, &ret, def.line)?;
        // The lowering decision is tailcall.rs's alone: a call it accepted that cgen did not lower is a compiler bug.
        if !sm && self.fx.tail_done != self.fx.tail {
            return unsup(&format!("internal: `{}`: tailcall.rs accepts {} tail call(s), cgen lowered {}", def.name, self.fx.tail.len(), self.fx.tail_done.len()), def.line);
        }
        if self.fx.tail_used {
            self.fx.body.insert_str(label_at, "tc_top: ;\n");
        }
        // The body's last operation is the function's implicit return (interp.rs compile_fn).
        if bt != Ty::Never {
            self.tk(1);
            let bp = self.free_for_return(bp, &bt, alias);
            if sm {
                self.emit(format!("f->ret = {};", bp));
                self.emit("rt_slot_pop(f->smark);".to_string());
                self.emit("return RT_RET;".to_string());
            } else {
                self.emit(format!("/*RT_PLAIN_EXIT*/ return {};", bp));
            }
        } else if sm {
            self.emit("return RT_RET;".to_string());
        } else {
            let z = self.tmp(ret.clone());
            self.emit(format!("/*RT_PLAIN_EXIT*/ return {};", z));
        }
        self.resolve_late();
        let fx = std::mem::take(&mut self.fx);
        self.res_param_serials.insert(fi, fx.res_param_serials);
        // T62 interaction fix (lane 533): what this state machine's drop leaves to the unwound copies (`frame_release`).
        self.uw_opts.insert(fi, fx.uw_opts);
        // Lane 590: the registered places whose counts the drop leaves to a queued copy (`frame_release`). A registered place that owns
        // no counted entry (a `with` place) leaves the count of the place it was copied from (`Fx::uw_alias`), once that place owns one.
        let counted = |p: &str| fx.all_owned.iter().any(|e| (e.starts_with("rc:") || e.starts_with("rct:")) && entry_place(e) == p);
        let mut regs = fx.uw_regs;
        for (place, src) in &fx.uw_alias {
            if !counted(place) && counted(src) && !regs.contains_key(src) {
                if let Some(q) = regs.get(place).cloned() {
                    regs.insert(src.clone(), q);
                }
            }
        }
        self.uw_regs.insert(fi, regs);
        // gcc -O2 inlines a `goto` loop into a function holding a musttail (ICE), and leaves a musttail outside a return
        // position when a function is inlined at a plain call site; `assemble` applies rule R (lane 065g, DECISIONS 103.68
        // update 7) once every call site is known.
        let has_musttail = fx.body.contains("__attribute__((musttail))");
        Ok(FnOut {
            has_goto: fx.tail_used,
            has_musttail,
            has_loop: fx.tail_used || fx.has_while,
            // Lane 134: the whole function's `handle_shared` is only known now, after its last statement was emitted.
            hs: if fx.hs_used { Some(fx.handle_shared) } else { None },
            index: fi,
            sm,
            wrap,
            params: fx.params,
            decls: fx.decls,
            ret,
            body: fx.body,
            resumes: fx.resumes,
            direct_resumes: fx.direct_resumes,
            drops: fx.all_owned,
            preamble: String::new(),
        })
    }

    /// Emits a synthetic `.rodata` accessor body (`B-2487`): immortal non-owning descriptor for read-only
    /// uses (`cap == 0`, 0 heap allocations) or exact-capacity heap copy (`alloc_grow == 0`) for mutable uses.
    fn gen_ro_synthetic_body(&mut self, fi: usize, spec: &crate::rodata_lib::RoFnSpec) -> R<FnOut> {
        let ret = self.fns[fi].ret.clone();
        let ret_c = self.cty(&ret)?;
        if spec.is_bytes {
            if spec.is_mut {
                let cap = spec.bytes_cap.max(spec.len);
                if spec.all_zero {
                    if cap == spec.len {
                        self.emit(format!("return rt_bytes_new({}LL);", spec.len));
                    } else {
                        self.emit(format!(
                            "rt_bytes b_ = rt_bytes_with_cap({c}LL); memset(b_.p, 0, (size_t){n}ULL); b_.n = {n}LL; return b_;",
                            c = cap,
                            n = spec.len
                        ));
                    }
                } else {
                    let sym = spec.array_sym.as_deref().expect("non-zero Bytes rodata symbol");
                    self.emit(format!(
                        "rt_bytes b_ = rt_bytes_with_cap({c}LL); b_.n = {n}LL; memcpy(b_.p, {s} + 64, (size_t){n}ULL); return b_;",
                        c = cap,
                        n = spec.len,
                        s = sym
                    ));
                }
            } else {
                let sym = spec.array_sym.as_deref().expect("read-only Bytes rodata symbol");
                self.emit(format!(
                    "return (rt_bytes){{ (uint8_t*)(uintptr_t)({s} + 64), {n}LL }};",
                    s = sym,
                    n = spec.len
                ));
            }
        } else if spec.is_mut {
            if spec.all_zero {
                self.emit(format!(
                    "{r} v_; v_.len = {n}LL; v_.cap = {n}LL; v_.data = ({e}*)rt_alloc((size_t){n}ULL * sizeof({e})); return v_;",
                    r = ret_c,
                    n = spec.len,
                    e = spec.c_elem_ty
                ));
            } else {
                let sym = spec.array_sym.as_deref().expect("non-zero Vec rodata symbol");
                self.emit(format!(
                    "{r} v_; v_.len = {n}LL; v_.cap = {n}LL; v_.data = ({e}*)rt_alloc((size_t){n}ULL * sizeof({e})); memcpy(v_.data, {s}, (size_t){n}ULL * sizeof({e})); return v_;",
                    r = ret_c,
                    n = spec.len,
                    e = spec.c_elem_ty,
                    s = sym
                ));
            }
        } else {
            let sym = spec.array_sym.as_deref().expect("read-only Vec rodata symbol");
            self.emit(format!(
                "return ({r}){{ ({e}*)(uintptr_t){s}, {n}LL, 0 }};",
                r = ret_c,
                e = spec.c_elem_ty,
                s = sym,
                n = spec.len
            ));
        }
        let fx = std::mem::take(&mut self.fx);
        Ok(FnOut {
            index: fi,
            sm: false,
            wrap: false,
            params: fx.params,
            decls: fx.decls,
            ret,
            body: fx.body,
            resumes: Vec::new(),
            direct_resumes: Vec::new(),
            drops: Vec::new(),
            has_goto: false,
            has_musttail: false,
            has_loop: false,
            hs: None,
            preamble: String::new(),
        })
    }

    /// Lane 221 (DECISIONS 116.183 D2; docs/design/FFI_DESIGN.md section 4): the C body of a `@foreign` function calls its symbol.
    /// Each argument is lowered by its ABI class (`types::foreign_param_abi`): a scalar by value, a `borrow Str` as its pointer
    /// and length, a `borrow Bytes` and a `var Bytes` as a pointer and a `size_t` length. A `var` parameter's place is `(*vN)`,
    /// so its fields read through the pointer. A Unit result is called for its effect, and the body returns the unit value.
    fn gen_foreign_body(&mut self, fi: usize, sym: &str, places: &[(String, Ty)]) -> R<FnOut> {
        let def: &'a FnDef = self.fns[fi].def;
        if crate::types::is_foreign_blocking(def) {
            return self.gen_blocking_foreign_body(fi, sym, places);
        }
        if self.fns[fi].sm {
            return unsup("a `@foreign` function that suspends (stage F1 calls are synchronous)", def.line);
        }
        let mut args = Vec::new();
        for (p, (place, _)) in def.params.iter().zip(places.iter()) {
            let abi = crate::types::foreign_param_abi(&p.ty, &self.ftypes).map_err(|e| format!("cgen: internal: {} at line {}", e, def.line))?;
            args.push(match abi {
                // Lane 315 D2: a lent handle is the hidden C pointer.
                crate::types::CAbi::BorrowHandle(_) => format!("{}.f_rt_handle", place),
                // Lane 315 D4: a `@repr(c)` struct by value, built field by field in the C type's own layout.
                crate::types::CAbi::Repr(sname) => {
                    let ext = self.ftypes.repr(&sname).is_some_and(|r| r.ctype.is_some());
                    let fields: Vec<String> = self
                        .ftypes
                        .repr(&sname)
                        .map(|r| {
                            r.fields
                                .iter()
                                .map(|(f, _)| if ext { format!(".{f} = {place}.f_{f}", f = f, place = place) } else { format!(".f_{f} = {place}.f_{f}", f = f, place = place) })
                                .collect()
                        })
                        .unwrap_or_default();
                    format!("({}){{ {} }}", self.repr_ctname(&sname), fields.join(", "))
                }
                crate::types::CAbi::Scalar => place.clone(),
                crate::types::CAbi::BorrowStr => format!("({p}.p ? {p}.p : \"\"), {p}.n", p = place),
                crate::types::CAbi::BorrowBytes => format!("({p}.p ? (const uint8_t*){p}.p : (const uint8_t*)\"\"), (size_t){p}.n", p = place),
                crate::types::CAbi::VarBytes | crate::types::CAbi::UniqueBytes => format!("({p}.p ? {p}.p : &rt_foreign_empty_byte), (size_t){p}.n", p = place),
                crate::types::CAbi::BorrowSliceFloat
                | crate::types::CAbi::VarSliceFloat
                | crate::types::CAbi::BorrowSliceInt
                | crate::types::CAbi::VarSliceInt => {
                    return Err(format!("cgen: internal: Slice parameter ABI is `@export`-only at line {}", def.line));
                }
            });
        }
        let call = format!("{}({})", sym, args.join(", "));
        let ret = self.fns[fi].ret.clone();
        let rabi = match &def.ret {
            Some(t) => crate::types::foreign_result_abi(t, &self.ftypes).map_err(|e| format!("cgen: internal: {} at line {}", e, def.line))?,
            None => crate::types::CResult::Unit,
        };
        let name = c_escape(&def.name);
        match rabi {
            crate::types::CResult::Unit | crate::types::CResult::Blocking { .. } => {
                self.emit(format!("{};", call));
                let (unit, _) = self.unit();
                self.emit(format!("return {};", unit));
            }
            crate::types::CResult::Scalar => self.emit(format!("return {};", call)),
            // Lane 315 D4: the C struct the library returns, copied field by field into the Caiman struct.
            crate::types::CResult::Repr(sname) => {
                let t = self.tmp(ret.clone());
                let ext = self.ftypes.repr(&sname).is_some_and(|r| r.ctype.is_some());
                let copies: Vec<String> = self
                    .ftypes
                    .repr(&sname)
                    .map(|r| {
                        r.fields
                            .iter()
                            .map(|(f, _)| if ext { format!("{t}.f_{f} = c_.{f};", t = t, f = f) } else { format!("{t}.f_{f} = c_.f_{f};", t = t, f = f) })
                            .collect()
                    })
                    .unwrap_or_default();
                self.emit(format!("memset(&{t}, 0, sizeof {t}); {{ {ct} c_ = {call}; {copies} }}", t = t, ct = self.repr_ctname(&sname), call = call, copies = copies.join(" ")));
                self.emit(format!("return {};", t));
            }
            // Lane 315 D2: the C pointer becomes the handle; a NULL is `None`, or for a plain `H` a named run-time stop before
            // any Caiman code holds it. The handle gets the next serial as a built resource does.
            crate::types::CResult::Handle(h) => {
                let t = self.tmp(ret.clone());
                self.emit(format!(
                    "{{ void *p_ = {call}; if (p_ == NULL) rt_fail_s(\"foreign function `{n}` returned NULL for the handle `{h}`; declare the result as Option[{h}] when C can return NULL\"); memset(&{t}, 0, sizeof {t}); {t}.f_rt_handle = p_; {t}.f_rt_serial = ++rt_serial_ctr; }}",
                    call = call, n = name, h = c_escape(&h), t = t
                ));
                self.emit(format!("return {};", t));
            }
            crate::types::CResult::OptHandle(_) => {
                let t = self.tmp(ret.clone());
                self.emit(format!(
                    "memset(&{t}, 0, sizeof {t}); {{ void *p_ = {call}; if (p_ != NULL) {{ {t}.tag = 1; {t}.some.f_rt_handle = p_; {t}.some.f_rt_serial = ++rt_serial_ctr; }} }}",
                    call = call, t = t
                ));
                self.emit(format!("return {};", t));
            }
            // Lane 315 D5: the C-owned text is copied into a Caiman Str the way `str_from_bytes` does it (it must be UTF-8).
            crate::types::CResult::Str | crate::types::CResult::OptStr => {
                let opt = rabi_is_opt_str(&ret);
                let t = self.tmp(ret.clone());
                let dst = if opt { format!("{}.some", t) } else { t.clone() };
                let on_null = if opt {
                    String::new()
                } else {
                    format!("rt_fail_s(\"foreign function `{n}` returned NULL for a Str result; declare the result as Option[Str] when C can return NULL\"); ", n = name)
                };
                let some = if opt { format!("{}.tag = 1; ", t) } else { String::new() };
                self.emit(format!(
                    "memset(&{t}, 0, sizeof {t}); {{ const char *s_ = {call}; if (s_ != NULL) {{ size_t n_ = strlen(s_); char *q_; if (!rt_utf8_ok((const unsigned char*)s_, n_)) rt_fail_s(\"foreign function `{n}` returned text that is not valid UTF-8; a Str holds UTF-8\"); {dst} = rt_str_new(n_, &q_); if (n_ > 0) memcpy(q_, s_, n_); {some}}} else {{ {on_null}}} }}",
                    t = t, call = call, n = name, dst = dst, some = some, on_null = on_null
                ));
                self.emit(format!("return {};", t));
            }
        }
        let fx = std::mem::take(&mut self.fx);
        Ok(FnOut {
            index: fi,
            sm: false,
            wrap: self.fns[fi].wrap,
            params: fx.params,
            decls: fx.decls,
            ret,
            body: fx.body,
            resumes: fx.resumes,
            direct_resumes: fx.direct_resumes,
            drops: fx.all_owned,
            has_goto: false,
            has_musttail: false,
            has_loop: false,
            // Lane 134 (train T20): a foreign body holds no handle, so this is None unless it mentions `RT_HS_`.
            hs: if fx.hs_used { Some(fx.handle_shared) } else { None },
            preamble: String::new(),
        })
    }

    /// Stage F3 (B-974): state-machine lowering for `@foreign(..., blocking: true, deadline: N)`.
    fn gen_blocking_foreign_body(&mut self, fi: usize, sym: &str, places: &[(String, Ty)]) -> R<FnOut> {
        use crate::types::{CAbi, CResult};
        let def: &'a FnDef = self.fns[fi].def;
        if !self.fx.sm {
            return Err(format!("cgen: internal: blocking `@foreign` function `{}` must be a state machine at line {}", def.name, def.line));
        }
        let cname = self.cnames[fi].clone();
        let dl = crate::types::foreign_deadline_ms(def).ok_or_else(|| format!("cgen: internal: blocking `@foreign` function `{}` missing deadline at line {}", def.name, def.line))?;
        let includes = self.foreign_includes_for();
        let mut scalar_fields: Vec<(String, String, String)> = Vec::new();
        let mut tramp_args: Vec<String> = Vec::new();
        let mut buf_place: Option<String> = None;
        for (idx, (p, (place, ty))) in def.params.iter().zip(places.iter()).enumerate() {
            let abi = crate::types::foreign_param_abi_for(&p.ty, &self.ftypes, true)
                .map_err(|e| format!("cgen: internal: {} at line {}", e, def.line))?;
            match abi {
                CAbi::Scalar => {
                    let d = self.cty(ty)?;
                    let ct = foreign_long_c_type(&includes, sym, Some(idx), &d).map(str::to_string).unwrap_or(d);
                    let fname = format!("p{}", idx);
                    tramp_args.push(format!("ctx_->{}", fname));
                    scalar_fields.push((fname, ct, place.clone()));
                }
                CAbi::UniqueBytes => {
                    buf_place = Some(place.clone());
                    tramp_args.push("(ctx_->buf.p ? ctx_->buf.p : &empty_), (size_t)ctx_->buf.n".to_string());
                }
                other => {
                    return Err(format!("cgen: internal: unsupported blocking param ABI {:?} at line {}", other, def.line));
                }
            }
        }
        let has_buf = buf_place.is_some();
        if let Some(ref bp) = buf_place {
            self.own_place(bp);
        }
        let ret = self.fns[fi].ret.clone();
        let rabi = match &def.ret {
            Some(t) => crate::types::foreign_result_abi_for(t, &self.ftypes, true, has_buf)
                .map_err(|e| format!("cgen: internal: {} at line {}", e, def.line))?,
            None => return Err(format!("cgen: internal: blocking `@foreign` function `{}` missing return type at line {}", def.name, def.line)),
        };
        let status_ty = match rabi {
            CResult::Blocking { status_ty, .. } => status_ty,
            other => return Err(format!("cgen: internal: unsupported blocking result ABI {:?} at line {}", other, def.line)),
        };
        let ret_field_c = match &status_ty {
            Some(st) => {
                let sty = self.conv_ty(&crate::parser::Type { name: st.clone(), args: Vec::new(), source: None, region: None }, def.line)?;
                let d = self.cty(&sty)?;
                Some(foreign_long_c_type(&includes, sym, None, &d).map(str::to_string).unwrap_or(d))
            }
            None => None,
        };
        let mut preamble = String::new();
        preamble.push_str(&format!("typedef struct cm_blk_{}_ctx {{\n", cname));
        for (fname, ct, _) in &scalar_fields {
            preamble.push_str(&format!("    {} {};\n", ct, fname));
        }
        if has_buf {
            preamble.push_str("    rt_bytes buf;\n");
        }
        if let Some(ref rc) = ret_field_c {
            preamble.push_str(&format!("    {} ret;\n", rc));
        }
        if scalar_fields.is_empty() && !has_buf && ret_field_c.is_none() {
            preamble.push_str("    int dummy_;\n");
        }
        preamble.push_str(&format!("}} cm_blk_{}_ctx;\n", cname));
        preamble.push_str(&format!("static void cm_blk_{}_tramp(void* p_) {{\n", cname));
        preamble.push_str(&format!("    cm_blk_{}_ctx* ctx_ = (cm_blk_{}_ctx*)p_;\n", cname, cname));
        if has_buf {
            preamble.push_str("    uint8_t empty_ = 0;\n");
        }
        if ret_field_c.is_some() {
            preamble.push_str(&format!("    ctx_->ret = {}({});\n", sym, tramp_args.join(", ")));
        } else {
            preamble.push_str(&format!("    {}({});\n", sym, tramp_args.join(", ")));
        }
        preamble.push_str("}\n");

        let blk_job = self.local(Ty::Int(IntTy::Int));
        let t_res = self.local(ret.clone());
        let clear_res = if has_buf {
            match self.cancel_entry(&t_res, &ret)? {
                Some((drop_entry, clear_stmt)) => {
                    self.own_place(&drop_entry);
                    Some(clear_stmt)
                }
                None => None,
            }
        } else {
            None
        };
        let k = self.new_state();
        self.emit("f->smark = rt_slot_mark();".to_string());
        self.emit("{".to_string());
        self.emit(format!("    cm_blk_{}_ctx* ctx_ = (cm_blk_{}_ctx*)calloc(1, sizeof *ctx_);", cname, cname));
        self.emit("    if (ctx_ == NULL) rt_fail_s(\"out of memory\");".to_string());
        for (fname, _, place) in &scalar_fields {
            self.emit(format!("    ctx_->{} = {};", fname, place));
        }
        if let Some(ref bp) = buf_place {
            self.emit(format!("    ctx_->buf = {};", bp));
        }
        let buf_arg = match &buf_place {
            Some(bp) => format!("1, &{}", bp),
            None => "0, NULL".to_string(),
        };
        self.emit("    int job_id_ = -1;".to_string());
        self.emit(format!(
            "    int rc_ = rt_blocking_submit(cm_blk_{}_tramp, ctx_, {}, INT64_C({}), &job_id_);",
            cname, buf_arg, dl
        ));
        self.emit("    if (rc_ == 1) {".to_string());
        if let Some(ref bp) = buf_place {
            self.emit(format!("        rt_bytes_free({}); {} = (rt_bytes){{NULL, 0}};", bp, bp));
        }
        self.emit("        free(ctx_);".to_string());
        self.emit("        memset(&f->ret, 0, sizeof f->ret);".to_string());
        self.emit("        f->ret.tag = 1; f->ret.u.err.tag = 0;".to_string());
        self.emit("        rt_slot_pop(f->smark);".to_string());
        self.emit("        return RT_RET;".to_string());
        self.emit("    }".to_string());
        self.emit(format!("    {} = (int64_t)job_id_;", blk_job));
        self.emit(format!("    f->h.state = {};", k));
        self.emit("    return RT_SUSP;".to_string());
        self.emit("}".to_string());

        self.emit(format!("R{}: ;", k));
        self.emit("{".to_string());
        self.emit("    rt_bytes out_b_ = {NULL, 0};".to_string());
        self.emit("    void* out_ctx_v_ = NULL;".to_string());
        self.emit(format!("    int prc_ = rt_blocking_poll((int){}, &out_b_, &out_ctx_v_);", blk_job));
        self.emit("    if (prc_ == 2) return RT_SUSP;".to_string());
        self.emit(format!("    memset(&{}, 0, sizeof {});", t_res, t_res));
        self.emit("    if (prc_ == 0) {".to_string());
        self.emit(format!("        cm_blk_{}_ctx* ctx_ = (cm_blk_{}_ctx*)out_ctx_v_;", cname, cname));
        if has_buf {
            self.emit(format!("        {}.tag = 0;", t_res));
            self.emit(format!("        {}.u.ok.f_status = ctx_->ret;", t_res));
            self.emit(format!("        {}.u.ok.f_buf = out_b_;", t_res));
        } else if ret_field_c.is_some() {
            self.emit(format!("        {}.tag = 0;", t_res));
            self.emit(format!("        {}.u.ok = ctx_->ret;", t_res));
        } else {
            self.emit(format!("        {}.tag = 0;", t_res));
        }
        self.emit("        free(ctx_);".to_string());
        self.emit("    } else {".to_string());
        self.emit(format!("        {}.tag = 1; {}.u.err.tag = 0;", t_res, t_res));
        self.emit("    }".to_string());
        self.emit("    if (rt_forced(rt_cur)) { rt_begin_unwind(); return RT_UNWOUND; }".to_string());
        self.emit(format!("    f->ret = {};", t_res));
        if let Some(clear_stmt) = clear_res {
            self.emit(format!("    {}", clear_stmt));
        }
        self.emit("    rt_slot_pop(f->smark);".to_string());
        self.emit("    return RT_RET;".to_string());
        self.emit("}".to_string());

        let fx = std::mem::take(&mut self.fx);
        Ok(FnOut {
            index: fi,
            sm: true,
            wrap: false,
            params: fx.params,
            decls: fx.decls,
            ret,
            body: fx.body,
            resumes: fx.resumes,
            direct_resumes: fx.direct_resumes,
            drops: fx.all_owned,
            has_goto: false,
            has_musttail: false,
            has_loop: false,
            hs: if fx.hs_used { Some(fx.handle_shared) } else { None },
            preamble,
        })
    }

    /// Lane 221 (DECISIONS 116.183 D2/D7; FFI_DESIGN.md section 4): the foreign block of the output, placed after the runtime.
    /// Each library header is `#include`d, so cc checks the prototypes below against it; then one prototype per `@foreign`
    /// symbol: its C result (`void` for a Unit result) and each parameter's C form by ABI class. Empty when the program has
    /// no header and no `@foreign` function.
    /// B-2124: Caiman `Int` / `Int64` / `UInt64` emit as `int64_t` / `uint64_t` (`long long` on macOS, `long` on Linux).
    /// When an `#include`d C header declares a bound function with `long` or `unsigned long` (`ldiv`, `crc32_z`, and sibling
    /// POSIX/libc/zlib functions), emitting `int64_t` / `uint64_t` in the duplicate prototype fails with conflicting types on
    /// macOS unless the C `long` / `unsigned long` type is emitted directly (which matches `<header>` identically on both Linux
    /// and macOS without wrapper headers, while non-`long` programs remain byte-identical).
    fn foreign_includes_for(&self) -> Vec<String> {
        let mut includes: Vec<String> = Vec::new();
        FOREIGN_LIB_HEADERS.with(|h| {
            for (lib, hdr) in h.borrow().iter() {
                if self.foreign_libs_used.contains(lib.as_str()) && !includes.contains(hdr) {
                    includes.push(hdr.clone());
                }
            }
        });
        FOREIGN_HEADERS.with(|h| {
            for hdr in h.borrow().iter() {
                if !includes.contains(hdr) {
                    includes.push(hdr.clone());
                }
            }
        });
        includes
    }

    fn foreign_block(&mut self) -> R<String> {
        use crate::types::{CAbi, CResult};
        let includes = self.foreign_includes_for();
        let mut protos: Vec<String> = Vec::new();
        let mut has_var_bytes = false;
        // Lane 315: the `@repr(c)` structs the signatures use (typedef or `ctype:` asserts) and the closer of each handle.
        let mut reprs: Vec<String> = Vec::new();
        for fi in 0..self.fns.len() {
            let def: &'a FnDef = self.fns[fi].def;
            let Some(sym) = def.foreign_symbol() else { continue };
            let blocking = crate::types::is_foreign_blocking(def);
            let mut has_buf = false;
            let params = self.fns[fi].params.clone();
            let mut cs = Vec::new();
            for (idx, (p, t)) in def.params.iter().zip(params.iter()).enumerate() {
                let abi = crate::types::foreign_param_abi_for(&p.ty, &self.ftypes, blocking)
                    .map_err(|e| format!("cgen: internal: {} at line {}", e, def.line))?;
                cs.push(match abi {
                    // The shim symbol has no header prototype, so a handle is a plain `void *` (D3).
                    CAbi::BorrowHandle(_) => "void *".to_string(),
                    CAbi::Repr(s) => {
                        if !reprs.contains(&s) {
                            reprs.push(s.clone());
                        }
                        self.repr_ctname(&s)
                    }
                    CAbi::Scalar => {
                        let d = self.cty(t)?;
                        foreign_long_c_type(&includes, &sym, Some(idx), &d).map(str::to_string).unwrap_or(d)
                    }
                    CAbi::BorrowStr => "const char*, size_t".to_string(),
                    CAbi::BorrowBytes => "const uint8_t*, size_t".to_string(),
                    CAbi::VarBytes => {
                        has_var_bytes = true;
                        "uint8_t*, size_t".to_string()
                    }
                    CAbi::UniqueBytes => {
                        has_buf = true;
                        "uint8_t*, size_t".to_string()
                    }
                    CAbi::BorrowSliceFloat | CAbi::VarSliceFloat | CAbi::BorrowSliceInt | CAbi::VarSliceInt => {
                        return Err(format!("cgen: internal: Slice parameter ABI is `@export`-only at line {}", def.line));
                    }
                });
            }
            let rabi = match &def.ret {
                Some(t) => crate::types::foreign_result_abi_for(t, &self.ftypes, blocking, has_buf)
                    .map_err(|e| format!("cgen: internal: {} at line {}", e, def.line))?,
                None => CResult::Unit,
            };
            let ret = self.fns[fi].ret.clone();
            let ret_c = match &rabi {
                CResult::Unit => "void".to_string(),
                CResult::Scalar => {
                    let d = self.cty(&ret)?;
                    foreign_long_c_type(&includes, &sym, None, &d).map(str::to_string).unwrap_or(d)
                }
                CResult::Handle(_) | CResult::OptHandle(_) => "void *".to_string(),
                CResult::Str | CResult::OptStr => "const char *".to_string(),
                CResult::Repr(s) => {
                    if !reprs.contains(s) {
                        reprs.push(s.clone());
                    }
                    self.repr_ctname(s)
                }
                CResult::Blocking { status_ty: None, .. } => "void".to_string(),
                CResult::Blocking { status_ty: Some(st), .. } => {
                    let sty = self.conv_ty(&crate::parser::Type { name: st.clone(), args: Vec::new(), source: None, region: None }, def.line)?;
                    let d = self.cty(&sty)?;
                    foreign_long_c_type(&includes, &sym, None, &d).map(str::to_string).unwrap_or(d)
                }
            };
            let plist = if cs.is_empty() { "void".to_string() } else { cs.join(", ") };
            let proto = format!("{} {}({});", ret_c, sym, plist);
            if !protos.contains(&proto) {
                protos.push(proto);
            }
        }
        let mut layouts = String::new();
        for s in &reprs {
            layouts.push_str(&self.repr_layout(s)?);
        }
        // The C closer of every foreign handle type: `void c_name(void *);`.
        let mut closers: Vec<String> = Vec::new();
        for st in self.ftypes.closers() {
            let proto = format!("void {}(void *);", st);
            if !closers.contains(&proto) {
                closers.push(proto);
            }
        }
        if includes.is_empty() && protos.is_empty() && closers.is_empty() {
            return Ok(String::new());
        }
        let mut text = String::from("/* foreign functions (lane 221, DECISIONS 116.183): each library header, then the generated prototypes, which cc checks against them */\n");
        for h in &includes {
            text.push_str(&format!("#include <{}>\n", h));
        }
        text.push_str(&layouts);
        if has_var_bytes {
            text.push_str("static uint8_t rt_foreign_empty_byte __attribute__((unused)) = 0;\n");
        }
        for p in &protos {
            text.push_str(p);
            text.push('\n');
        }
        for c in &closers {
            text.push_str(c);
            text.push('\n');
        }
        Ok(text)
    }

    /// The C type a `@repr(c)` struct crosses the boundary as: the library's own type (`ctype:`), or the generated typedef
    /// `cm_repr_<S>`, which cannot collide with the Caiman struct's own `S_<S>`.
    fn repr_ctname(&self, s: &str) -> String {
        match self.ftypes.repr(s).and_then(|r| r.ctype.clone()) {
            Some(c) => c,
            None => format!("cm_repr_{}", self.type_cn(s)),
        }
    }

    /// The layout text of the `@repr(c)` struct `s` (lane 315 D4): without `ctype:` a typedef of its fields in order; with it
    /// no typedef, but a `_Static_assert` for the size, for every field offset and for every field width (padding can hide a
    /// width mismatch from the size and offset checks), each message naming the type, so a mismatch is a cc error.
    fn repr_layout(&mut self, s: &str) -> R<String> {
        let Some(r) = self.ftypes.repr(s).cloned() else { return Ok(String::new()) };
        let mut fields = Vec::new();
        let mut off = 0usize;
        let mut align = 1usize;
        for (f, t) in &r.fields {
            let w = c_scalar_width(&t.name);
            off = (off + w - 1) / w * w;
            fields.push((f.clone(), t.name.clone(), self.cty(&self.conv_ty(t, 0)?)?, off, w));
            off += w;
            align = align.max(w);
        }
        let size = (off + align - 1) / align * align;
        let mut text = String::new();
        match &r.ctype {
            None => {
                let members: Vec<String> = fields.iter().map(|(f, _, c, _, _)| format!("{} f_{};", c, f)).collect();
                text.push_str(&format!("typedef struct {{ {} }} cm_repr_{};\n", members.join(" "), self.type_cn(s)));
            }
            Some(ct) => {
                text.push_str(&format!(
                    "_Static_assert(sizeof({ct}) == {size}, \"@repr(c) struct {s}: sizeof({ct}) is not {size} bytes\");\n",
                    ct = ct, size = size, s = s
                ));
                for (f, tname, _, o, w) in &fields {
                    text.push_str(&format!(
                        "_Static_assert(offsetof({ct}, {f}) == {o}, \"@repr(c) struct {s}: offsetof({ct}, {f}) is not {o}\");\n",
                        ct = ct, f = f, o = o, s = s
                    ));
                    text.push_str(&format!(
                        "_Static_assert(sizeof((({ct} *)0)->{f}) == {w}, \"@repr(c) struct {s}: the width of {ct}.{f} is not {w} bytes\");\n",
                        ct = ct, f = f, w = w, s = s
                    ));
                    let kind_chk = match tname.as_str() {
                        "Float" => format!("_Generic((((({ct} *)0)->{f})), double: 1, default: 0)"),
                        "Bool" => format!("_Generic((((({ct} *)0)->{f})), _Bool: 1, default: 0)"),
                        _ => format!("_Generic((((({ct} *)0)->{f})), char: 1, signed char: 1, unsigned char: 1, short: 1, unsigned short: 1, int: 1, unsigned int: 1, long: 1, unsigned long: 1, long long: 1, unsigned long long: 1, default: 0)"),
                    };
                    text.push_str(&format!(
                        "_Static_assert({kind_chk}, \"@repr(c) struct {s}: the kind of {ct}.{f} is not {tname}\");\n",
                    ));
                }
                if fields.len() >= 2 {
                    let zeros = vec!["0"; fields.len()].join(", ");
                    text.push_str(&format!(
                        "#pragma GCC diagnostic push\n#pragma GCC diagnostic error \"-Wmissing-field-initializers\"\nstatic inline void __attribute__((unused)) cm_ctype_chk_{s}(void) {{ {ct} {s}_ = {{ {zeros} }}; (void){s}_; }}\n#pragma GCC diagnostic pop\n",
                    ));
                }
            }
        }
        Ok(text)
    }

    /// Frees every Bytes buffer the function owns on a path that leaves the function (a `return`, a failed `?`,
    /// the implicit return). The value is read into a temporary first: it may refer to one of them.
    fn free_for_return(&mut self, value: String, ty: &Ty, alias: bool) -> String {
        // A `borrow` Vec result that aliases someone else's buffer is returned as a copy the caller owns (lane 121).
        let value = if alias && matches!(self.shallow(ty), Ty::Vec(_)) {
            let c = self.tmp(ty.clone());
            self.emit(format!("{c}.len = {v}.len; {c}.cap = {v}.len; {c}.data = {v}.len > 0 ? rt_alloc((size_t){v}.len * sizeof *{v}.data) : NULL;", c = c, v = value));
            self.emit(format!("if ({v}.len > 0) memcpy({c}.data, {v}.data, (size_t){v}.len * sizeof *{v}.data);", c = c, v = value));
            if let Some(k) = self.vec_cs_kind(ty) {
                let r = cs_code('r', &k, &format!("{}.data[i_]", c));
                self.emit(format!("for (size_t i_ = 0; i_ < {c}.len; i_++) {{ {r} }}", c = c, r = r));
            }
            c
        } else {
            value
        };
        if self.fx.owned.is_empty() {
            return value;
        }
        let v = if *ty != Ty::Unit && *ty != Ty::Never {
            let t = self.tmp(ty.clone());
            // A counted result is handed to the caller with a count of its own.
            self.assign_rc(&t, &value, ty);
            t
        } else {
            value
        };
        for place in self.fx.owned.clone().iter().rev() {
            self.emit(release(place));
        }
        v
    }

    /// Lane 471 (D3): `tk` is the `take_call_field` flag a `let` handed to this block, `if` or `match` (taken at its entry, so it never reaches
    /// a statement, a condition, a scrutinee or a call argument). Returns whether to hand it to the tail `t`: a field takes its field out of
    /// a call result (`field`), and a nested block, `if` or `match` hands it on to its own tails. Any other tail (a call, a name) is a tail that
    /// takes nothing out: it is counted, so the binding is not judged to own a call-result field alone (`call_field_leaves`).
    fn hand_call_field(&mut self, tk: bool, t: &Expr) -> bool {
        if !tk {
            return false;
        }
        match t.kind {
            // Lane 486 (D1): an `arena` or `with` tail hands the flag on to its block's tail, as a block does.
            ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. } => true,
            ExprKind::Field { .. } => {
                self.fx.call_field_leaves += 1;
                true
            }
            _ => {
                self.fx.call_field_leaves += 1;
                false
            }
        }
    }

    /// Lane 471 (fix round, validator NOTE 1): a tail that diverges (its type is `Never`: `exit(7)`, a block that ends in `return`; or
    /// `Err(..)?`, whose type is still open when it is generated) neither takes a field out nor leaves a value behind: it is neutral for the
    /// owner judgement, so `hand_call_field`'s count of it as a leaf is taken back. The binding is then judged from the other tails
    /// alone (`call_field_owner` still needs a tail that took a field out).
    fn forget_diverging_leaf(&mut self, tk: bool, t: &Expr, ty: &Ty) {
        // Lane 486 (D1): an `arena` or `with` tail is not a leaf either (`hand_call_field` hands the flag on through it and counts nothing),
        // so a diverging one (`arena a { exit(7) }`) takes back nothing; its own block's tail is judged where it is generated.
        let leaf = tk && !matches!(t.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. });
        let try_err = matches!(&t.kind, ExprKind::Try(inner, _) if matches!(&inner.kind, ExprKind::Call { name, .. } if name == "Err"));
        if leaf && (try_err || self.shallow(ty) == Ty::Never) && self.fx.call_field_leaves > 0 {
            self.fx.call_field_leaves -= 1;
        }
    }

    fn block(&mut self, b: &'a Block) -> R<(String, Ty)> {
        let rd = std::mem::take(&mut self.fx.read_tail);
        let tk = std::mem::take(&mut self.fx.take_call_field);
        let mark = self.fx.scopes.len();
        let owned_mark = self.fx.owned.len();
        // A state machine's block (or a failing plain frame when spawns exist) releases the resource slots its lets pushed (interp.rs PopEnv).
        let slot_mark = if self.fx.sm || self.plain_needs_clean(self.cur_fi) {
            let m = self.local(Ty::Int(IntTy::Int));
            self.emit(format!("{} = rt_slot_mark();", m));
            Some(m)
        } else {
            None
        };
        let mut lets = 0;
        let mut diverges = false;
        for s in &b.stmts {
            let add = match s {
                Stmt::Let { .. } => 1,
                Stmt::Var { .. } => 1, // lane 541: interp.rs `block` binds a `var` like a `let` and its PopEnv counts it
                Stmt::LetPair { .. } => 2,
                Stmt::LetFields { fields, .. } => fields.len(),
                _ => 0,
            };
            if self.stmt(s)? {
                diverges = true;
                break;
            }
            lets += add;
        }
        let mut r = if diverges {
            (String::new(), Ty::Never)
        } else {
            match &b.tail {
                Some(t) => {
                    self.fx.ld = line_directive(t.line);
                    self.fx.read_tail = rd;
                    self.fx.take_call_field = self.hand_call_field(tk, t);
                    let saved = self.fx.pure;
                    self.fx.pure = self.pure_expr(t);
                    let r = self.expr_cs(t);
                    self.fx.pure = saved;
                    let r = r?;
                    self.forget_diverging_leaf(tk, t, &r.1);
                    r
                }
                None => {
                    self.tk(1);
                    self.unit()
                }
            }
        };
        if lets > 0 {
            self.tk(1);
        }
        if let Some(m) = slot_mark {
            if r.1 != Ty::Never {
                self.emit(format!("rt_slot_pop({});", m));
            }
        }
        // The Bytes bindings this block owns are freed at its end. The value is read first: it may refer to
        // one of them.
        let frees = self.fx.owned.split_off(owned_mark);
        let (frees, kept) = self.split_kept(frees, &r.1);
        if !frees.is_empty() && r.1 != Ty::Never {
            let rc = r.1 != Ty::Unit && self.maybe_rc(&r.1);
            if r.1 != Ty::Unit {
                let t = self.tmp(r.1.clone());
                if rc {
                    // The value outlives the block's bindings and temporaries: it keeps a count of its own.
                    self.assign_rc(&t, &r.0, &r.1);
                } else {
                    self.emit(format!("{} = {};", t, r.0));
                }
                // Lane 902 (B-2002): a field the block's tail handed on (`fresh_fields`) is still that call result's field after the copy.
                if self.fx.fresh_fields.contains(&r.0) {
                    self.fx.fresh_fields.insert(t.clone());
                }
                if self.fx.owned_try_ok.contains(&r.0) {
                    self.fx.owned_try_ok.insert(t.clone());
                }
                r.0 = t;
            }
            for place in frees.iter().rev() {
                self.emit(release(place));
            }
            if rc {
                let t = r.0.clone();
                self.reg_temp(&t, &r.1);
            }
        }
        self.fx.owned.extend(kept);
        self.fx.scopes.truncate(mark);
        Ok(r)
    }

    /// A statement. The counted temporaries it made (lane 120) are released at its end. Returns true if control diverges.
    fn stmt(&mut self, s: &'a Stmt) -> R<bool> {
        let mark = self.fx.owned.len();
        let saved = self.fx.pure;
        self.fx.pure = self.stmt_pure(s);
        let r = self.stmt_raw(s);
        self.fx.pure = saved;
        let dead = r?;
        self.flush_temps(mark, dead);
        Ok(dead)
    }

    /// Lane 350 (D2): whether the expressions of a statement (not those of the statements nested in its blocks) cannot assign a
    /// `var`: no block, `if`, `match`, `with`, method, spawn, and no call of a function that takes a `var` parameter.
    fn stmt_pure(&self, s: &Stmt) -> bool {
        match s {
            Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::SetVar { value, .. } | Stmt::Return(value, _) | Stmt::Expr(value) | Stmt::Discard(value) => self.pure_expr(value),
            Stmt::While { cond, .. } => self.pure_expr(cond),
            Stmt::Assign { value, .. } => self.pure_expr(value),
            Stmt::IndexAssign { index, value, .. } => self.pure_expr(index) && self.pure_expr(value),
            Stmt::LetPair { value, .. } | Stmt::LetFields { value, .. } => self.pure_expr(value),
            Stmt::Break(_) | Stmt::Continue(_) => true,
        }
    }

    fn pure_expr(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => true,
            ExprKind::Call { name, args, .. } => {
                let var_param = self.fn_idx.get(name).is_some_and(|&fi| self.fns[fi].def.params.iter().any(|p| p.ty.name == "var"));
                !var_param && args.iter().all(|a| self.pure_expr(a))
            }
            ExprKind::Binary { lhs, rhs, .. } => self.pure_expr(lhs) && self.pure_expr(rhs),
            ExprKind::Neg(a, _) | ExprKind::Not(a) | ExprKind::BitNot(a, _) | ExprKind::Try(a, _) => self.pure_expr(a),
            ExprKind::Field { base, .. } => self.pure_expr(base),
            ExprKind::Decode { arg, .. } => self.pure_expr(arg),
            ExprKind::StructLit { fields, .. } => fields.iter().all(|(_, v)| self.pure_expr(v)),
            ExprKind::Variant { args, .. } => args.iter().all(|a| self.pure_expr(a)),
            _ => false,
        }
    }

    /// True when `e` is a side-effect-free compile-time constant whose in-memory representation for `elem` is all zero bits
    /// (`0` / `0u8..0u64` / `0i8..0i64`, `false`, `+0.0`, `{}`), never `-0.0` (`0x8000_0000_0000_0000`).
    fn is_all_zero_const_expr(&self, e: &Expr, elem: &Ty) -> bool {
        if !matches!(elem, Ty::Int(_) | Ty::Bool | Ty::Float | Ty::Unit) {
            return false;
        }
        match &e.kind {
            ExprKind::Int(0, site) => {
                if *site.borrow() == IntTy::Float {
                    *elem == Ty::Float
                } else {
                    matches!(elem, Ty::Int(_))
                }
            }
            ExprKind::Neg(inner, site) => {
                *site.borrow() != IntTy::Float
                    && matches!(elem, Ty::Int(_))
                    && matches!(inner.kind, ExprKind::Int(0, _))
            }
            ExprKind::Float(f) => *elem == Ty::Float && f.to_bits() == 0,
            ExprKind::Bool(false) => *elem == Ty::Bool,
            ExprKind::Block(b) => *elem == Ty::Unit && b.stmts.is_empty() && b.tail.is_none(),
            ExprKind::Call { name, args, .. }
                if name == "widen" && args.len() == 1 && !self.fn_idx.contains_key("widen") =>
            {
                matches!(elem, Ty::Int(IntTy::Int)) && matches!(args[0].kind, ExprKind::Int(0, _))
            }
            _ => false,
        }
    }

    fn stmt_raw(&mut self, s: &'a Stmt) -> R<bool> {
        let (Stmt::Let { line, .. }
        | Stmt::Return(_, line)
        | Stmt::Assign { line, .. }
        | Stmt::IndexAssign { line, .. }
        | Stmt::LetPair { line, .. }
        | Stmt::LetFields { line, .. }
        | Stmt::Var { line, .. }
        | Stmt::SetVar { line, .. }
        | Stmt::While { line, .. }
        | Stmt::Break(line)
        | Stmt::Continue(line)
        | Stmt::Expr(Expr { line, .. })
        | Stmt::Discard(Expr { line, .. })) = s;
        self.fx.ld = line_directive(*line);
        match s {
            Stmt::IndexAssign { base, vec_path, index, path, value, line } => return self.vec_index_assign(base, vec_path, index, path, value, *line),
            Stmt::Let { name, ty, value, line } | Stmt::Var { name, ty, value, line } => {
                // Lane 443 (B-832, D1): a `let` bound to a field read through a lane 120 node lends (R-OWN-11): the read takes
                // nothing out, the node keeps its field and frees it once, and the binding below is recorded as a borrow. A
                // `var` initializer and every consuming position keep the take-out.
                let lent_field = matches!(s, Stmt::Let { .. }) && self.node_field_place(value);
                // Lane 350 (D2) counts the binding's value in either case (`expr_cs_with`): a lent read skips only the take-out.
                // Lane 465: a block, `if` or `match` bound by a `let` is a read position for its node field tails, as the field read
                // itself is (R-OWN-11; the checker types the binding a borrow): a field of a node that outlives the `let` is read in place
                // and recorded (`expr_mv`), so the binding is lent. A `Result` or `Option` field keeps its take-out (`node_field_place`).
                // Lane 486 (D1, B-1749): an `arena` or `with` value is a read position as a block is (its block's tail is the value).
                if matches!(s, Stmt::Let { .. })
                    && matches!(value.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. })
                    && !self.res_opt_field_tail(value)
                {
                    self.fx.read_tail = Some(self.fx.scopes.len());
                }
                // Lane 471 (D3): the flag is handed to the tails of a block, `if` or `match` bound by a `let` (each tail that is a field takes
                // its field out of a call result); the counters judge, after the value is generated, whether the binding owns its value.
                let saved_cf = (self.fx.call_field_leaves, self.fx.call_field_taken);
                self.fx.call_field_leaves = usize::from(matches!(value.kind, ExprKind::Field { .. }));
                self.fx.call_field_taken = 0;
                let saved_mixed = std::mem::replace(&mut self.fx.try_tails_mixed, !matches!(value.kind, ExprKind::Field { .. }) && !all_tails_try_field(value));
                self.fx.take_call_field = match value.kind {
                    ExprKind::Field { .. } => true,
                    ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. } => {
                        matches!(s, Stmt::Let { .. })
                    }
                    _ => false,
                };
                let bt_mark = self.fx.owned.len();
                let value_r = self.expr_cs_with(value, !lent_field);
                let (p, t) = value_r?;
                if self.is_borrow_expr(value) && !matches!(self.shallow(&t), Ty::Unit | Ty::Never | Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Str) {
                    for e in &self.fx.owned[bt_mark..] {
                        self.fx.borrow_temps.remove(e);
                    }
                }
                self.fx.take_call_field = false;
                self.fx.try_tails_mixed = saved_mixed;
                let call_owner = !lent_field && self.fx.call_field_leaves > 0 && self.fx.call_field_taken == self.fx.call_field_leaves;
                (self.fx.call_field_leaves, self.fx.call_field_taken) = saved_cf;
                // Lane 464 (D3): the block, `if` or `match` just generated is judged from its recorded reads; one it cannot judge is refused.
                if let Some((n, l)) = self.unclassified_tail(value) {
                    return Err(format!("error: cannot tell whether the tail `{}` of a block is lent or owned (cgen, lane 464) at line {}", n, l));
                }
                // Fix round 443d: a value that reads a name bound lent (through blocks, `if`s and `match`es of any pattern) is lent too; its
                // binding is recorded, so a later read of it is known to be lent.
                let lent = lent_field || (matches!(s, Stmt::Let { .. }) && self.yields_lent(value));
                if let Some(d) = ty {
                    let dt = self.conv_ty(d, *line)?;
                    self.unify(&t, &dt, *line)?;
                }
                if t == Ty::Never {
                    return Ok(true);
                }
                self.tk(1);
                let place = self.local(t.clone());
                self.emit(format!("{} = {};", place, p));
                self.emit(format!("(void){};", place));
                // Lane 540 (second Sonnet validation of fc2a6c43, B-1530): a `var` whose type is only known later (`var o = None`) is a
                // counted slot once it is typed, when its type holds a counted plain record or enum (kind `T`): a read of it that a statement keeps
                // views of (a `match` arm) retains it for the statement, so a `var` argument's callee that releases the value it overwrites frees
                // nothing the caller still reads. It holds no `cs:` entry (the type is not known here), so its last value is not released at the
                // scope end (a leak of one block). A late `Str`-only slot is as before (lane 350, B-1530).
                if matches!(s, Stmt::Var { .. }) && self.unresolved(&t) {
                    self.fx.late_vars.insert(place.clone());
                }
                self.bind_resource(&place, &t);
                let r = self.retain_code(&t, &place);
                if !r.is_empty() {
                    self.emit(r);
                    self.own_rc(&place, &t, false);
                    // Lane 495 (D1): a node `let` of a field read off a call result, or of a name bound so (a copy), is recorded shared.
                    if matches!(s, Stmt::Let { .. }) {
                        if let Some(o) = self.shared_origin(value, self.fx.scopes.len()) {
                            self.fx.shared.insert(place.clone(), o);
                        }
                    }
                    // Lane 465 (D1 (b), (c)): a node `let` of a borrow (`let v = nd.view();`, `let w = x;` of a `borrow` parameter) holds a
                    // count of its own but owns no field of the node: it is recorded lent, so a field read through it is never taken out.
                    if matches!(s, Stmt::Let { .. }) && (lent || self.is_borrow_expr(value)) {
                        self.fx.lent.insert(place.clone());
                    }
                }
                let mut cs_done = false;
                if self.shallow(&t) == Ty::Bytes {
                    // A `let` bound to a borrow (R-OWN-3) shares the owner's buffer: it frees and clears nothing.
                    if lent || self.is_borrow_expr(value) {
                        self.fx.borrowed.insert(place.clone());
                        self.fx.lent.insert(place.clone());
                    } else {
                        self.own_place(&place);
                        self.share_call_field(call_owner, &place);
                    }
                    cs_done = true;
                } else if matches!(self.shallow(&t), Ty::Vec(_)) {
                    // A `slice` of a Vec, or a `borrow` call that returns one, is a fresh copy: the binding owns it.
                    if lent || (self.is_borrow_expr(value) && !self.fresh_vec(value)) {
                        self.fx.borrowed.insert(place.clone());
                        self.fx.lent.insert(place.clone());
                    } else {
                        self.own_vec(&place, &t);
                        self.share_call_field(call_owner, &place);
                    }
                    cs_done = true;
                } else if let Some(m) = self.res_mask(&t) {
                    // A `Result` bound to a borrow (`let t = idr(r)`) shares the owner's payload (117.298 A2).
                    if lent || self.is_borrow_expr(value) {
                        self.fx.borrowed.insert(place.clone());
                        self.fx.lent.insert(place.clone());
                    } else {
                        self.own_res(&place, &m);
                        self.share_call_field(call_owner, &place);
                    }
                    cs_done = true;
                } else if self.dyn_owned(&t) {
                    // lane 129 (B-653): a lowered `unique dyn` frees its implementor's Bytes by tag at the end of its block.
                    if lent || self.is_borrow_expr(value) {
                        self.fx.borrowed.insert(place.clone());
                        self.fx.lent.insert(place.clone());
                    } else {
                        self.own_dyn(&place, &t)?;
                        self.share_call_field(call_owner, &place);
                    }
                    cs_done = true;
                }
                if !cs_done && !self.is_rc(&t) {
                    if let Some(k) = self.cs_kind(&t) {
                        // Lane 350 (D2) & B-473: a counted binding holds one count (the value came with one: `expr_cs`) and releases it when its scope
                        // ends, on every exit and when a cancelled frame is dropped. A `var` is read with a retain of its own.
                        self.fx.cs_places.insert(place.clone());
                        if matches!(s, Stmt::Var { .. }) {
                            self.fx.cs_vars.insert(place.clone());
                        }
                        self.own_place(&format!("cs:{}:{}", k, place));
                        cs_done = true;
                    }
                }
                if !cs_done && !self.is_rc(&t) {
                    if self.unresolved(&t) {
                        // B-1530: a late-typed `var` (`var y = None`) or `let` copy (`let a = o`) is registered with a `/*CSD*/` marker
                        // so every exit, reassignment, and cancelled frame drop releases it once `resolve_late` reads the final kind.
                        self.fx.cs_places.insert(place.clone());
                        if matches!(s, Stmt::Var { .. }) {
                            self.fx.cs_vars.insert(place.clone());
                        }
                        self.cs_late_place(&place, &t);
                    } else if matches!(self.shallow(&t), Ty::Handle(_)) && !self.fx.handle_shared {
                        // Lane 134: a handle binding detaches its riverflow when its scope ends (or the frame is dropped by a cancel),
                        // unless the function may hold copies of a handle: the release is guarded by `RT_HS_<function>_`, decided for
                        // the whole function. Once `handle_shared` is set the macro is 1, so no entry is registered from here on.
                        self.own_handle(&place);
                    }
                }
                self.fx.scopes.push((name.clone(), place, t));
            }
            Stmt::LetPair { tx, rx, value, line } => {
                let (p, t) = self.expr_cs(value)?;
                match self.shallow(&t) {
                    Ty::Syncx(ref pn, ref pargs)
                        if matches!(pn.as_str(), "WatchPair" | "OneshotPair" | "BroadcastPair") && pargs.len() == 1 =>
                    {
                        let et = pargs[0].clone();
                        let (txn, rxn) = match pn.as_str() {
                            "WatchPair" => ("WatchTx", "WatchRx"),
                            "OneshotPair" => ("OneshotTx", "OneshotRx"),
                            _ => ("BroadcastTx", "BroadcastRx"),
                        };
                        let tx_ty = Ty::Syncx(txn.to_string(), vec![et.clone()]);
                        let rx_ty = Ty::Syncx(rxn.to_string(), vec![et]);
                        self.tk(1);
                        for (i, (n, ft)) in [(tx, tx_ty), (rx, rx_ty)].into_iter().enumerate() {
                            let place = self.local(ft.clone());
                            self.emit(format!("{} = {}.f_{};", place, p, i));
                            self.emit(format!("(void){};", place));
                            self.bind_resource(&place, &ft);
                            self.fx.scopes.push((n.clone(), place, ft));
                        }
                        return Ok(false);
                    }
                    _ => {}
                }
                let elem = self.fresh();
                self.unify(&t, &Ty::Chan(Box::new(elem)), *line)?;
                if t == Ty::Never {
                    return Ok(true);
                }
                self.tk(1);
                for (i, n) in [tx, rx].into_iter().enumerate() {
                    let place = self.local(t.clone());
                    self.emit(format!("{} = {};", place, p));
                    self.emit(format!("(void){};", place));
                    if i > 0 {
                        self.cs_emit('r', &place, &t);
                    }
                    self.fx.cs_places.insert(place.clone());
                    self.own_place(&format!("cs:H:{}", place));
                    self.fx.scopes.push((n.clone(), place, t.clone()));
                }
            }
            Stmt::LetFields { ty, fields, rest, value, line } => {
                // B-1946: a plain copyable counted record (`cs_named_kind`) is read without pinning (`expr_ro`),
                // each counted field is retained and released by its binder, and `*rest` leaves unbound fields
                // with `value` (or `expr_ro`'s temporary) rather than double-freeing them.
                let plain_cs = self.cs_named_kind(ty).is_some();
                let (p, t) = if plain_cs { self.expr_ro(value, true)? } else { self.expr_mv(value)? };
                if t == Ty::Never {
                    return Ok(true);
                }
                match self.shallow(&t) {
                    Ty::Named(n) if n == *ty => {}
                    _ => return unsup("destructuring of a value of another type", *line),
                }
                self.tk(1);
                for f in fields {
                    let ft = self.field_ty(ty, f, *line)?;
                    let place = self.local(ft.clone());
                    let pv = self.dv(&t, &p);
                    self.emit(format!("{} = {}.f_{};", place, pv, f));
                    self.emit(format!("(void){};", place));
                    self.bind_resource(&place, &ft);
                    let r = self.retain_code(&ft, &place);
                    if !r.is_empty() {
                        self.emit(r);
                        self.own_rc(&place, &ft, false);
                    }
                    // The owner was consumed, so a Bytes field is this binding's alone.
                    // A node is freed with its owner's last count: a field that owns a Bytes and gave it up is emptied (R-OWN-11
                    // take-out), so the drop glue frees what is left once.
                    if self.is_node(&t) && !self.is_rc(&ft) && (self.owns_bytes(&ft, &mut HashSet::new())? || self.dyn_owned(&ft)) {
                        self.take_out_memset(&format!("{pv}.f_{f}", pv = pv, f = f));
                        if let Some(m) = self.res_mask(&ft) {
                            self.own_res(&place, &m);
                        }
                    }
                    if self.shallow(&ft) == Ty::Bytes {
                        self.own_place(&place);
                    } else if matches!(self.shallow(&ft), Ty::Vec(_)) {
                        // A Vec field is this binding's alone, as a Bytes field is (lane 121).
                        self.own_vec(&place, &ft);
                    } else if self.is_node(&t) && self.is_rc(&ft) && self.dyn_owned(&ft) {
                        // Lane 509 (D1, fix round): a counted holder field of a node (an `Option` or `Result` of a holder, or a holder) that
                        // is freed by tag is taken out like a plain field: the node's copy of the buffers outside the nodes is emptied (the
                        // node glue frees what is left once) and the binder owns them, so a binder moved on to an owner frees them once.
                        let mut c = String::new();
                        self.owned_code(&ft, &format!("{}.f_{}", pv, f), false, &mut c)?;
                        self.emit(c);
                        self.own_binder(&place, &ft)?;
                    } else if !(self.is_node(&t) && self.is_rc(&ft)) {
                        // Lane 444 (D2, B-834): a record, unique enum, `Option` or `Result` field that owns a buffer is this binding's alone
                        // and is freed by tag at the end of the scope unless it is moved on. (A counted field of a node keeps the node's
                        // glue: it was not taken out above.)
                        if (self.is_rc(&t) || plain_cs) && self.cs_kind(&ft).is_some() {
                            self.cs_emit('r', &place, &ft);
                        }
                        self.own_binder(&place, &ft)?;
                    }
                    self.fx.scopes.push((f.clone(), place, ft));
                }
                // Lane 508 (D1, B-1683, B-1551): a rest pattern leaves the other fields in a consumed record that nothing frees.
                if *rest && !self.is_node(&t) && !plain_cs {
                    let pv = self.dv(&t, &p);
                    self.own_unbound_fields(ty, fields, &pv, *line)?;
                }
            }
            Stmt::Expr(e) | Stmt::Discard(e) => {
                // `discard h;` moves a handle name (lane 134): the place is emptied, so its scope-end detach does nothing twice. Once
                // `handle_shared` is set it only reads the name, and detaches nothing (below).
                // Lane 583 (D3, B-2021): a discarded call of the unshadowed builtin `own` (`discard own(x);`, `own(x);`) is read as a granted
                // reader reads it (`expr_ro`), so lane 545's grant reaches the `own`: a name inside it is read with no pin and a value made
                // inside it is released with the statement. Every other statement value is read as before.
                // Lane 588 (D1, B-2081): a block, `if`, `match`, `arena` or `with` value is a read position, as a `let` of it is (lane 465,
                // lane 486 D1): a tail that reads a field through a node bound outside the value is read in place and recorded lent, so
                // nothing is taken out of the node and the free below skips the view (`is_borrow_expr`). A `Result` or `Option` field
                // tail keeps its take-out (`res_opt_field_tail`).
                if matches!(e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. })
                    && !self.res_opt_field_tail(e)
                {
                    self.fx.read_tail = Some(self.fx.scopes.len());
                }
                let own = matches!(&e.kind, ExprKind::Call { name, args, .. } if name == "own" && args.len() == 1 && !self.fn_idx.contains_key(name));
                // Lane 927 (B-2208): a discarded name or field is read as a granted reader reads it (`expr_ro`), so its count is
                // released by the statement and a later reassign of the name is not a no-op. A handle name keeps `expr_mv`. The
                // statement never grants a producer's value (a call result is released by the lane 350 line), so no value is released twice.
                // A Field over another base (a call result, a block) takes the grant too: the probes h10 and h13 are clean with it.
                let ro = own || matches!(e.kind, ExprKind::Var(_) | ExprKind::Field { .. });
                let (p, t) = if !self.fx.handle_shared && self.is_handle_name(e) { self.expr_mv(e)? } else if ro { self.expr_ro(e, false)? } else { self.expr(e)? };
                if t == Ty::Never {
                    return Ok(true);
                }
                self.tk(1);
                if !p.is_empty() {
                    self.emit(format!("(void){};", p));
                // A `Result` made here and dropped owns its Bytes payload to the end: free it (a named one is freed by its owner).
                // A value that yields a borrow (`discard idr(r)`, `discard r.lend()`) is someone else's: nothing is freed (117.298 A2).
                // Lane 924 (B-2247, B-2282): the statement-end free of this call-result temporary is sound only while the checker refuses a keeper of
                // a field read (E0102 to E0119); tests/own_contract_a2b2.rs pins those refusals. Before relaxing one, re-run leak_901 to leak_903.
                // The same contract holds for the Var/Field arm of `fresh_value_in` (B-2266), the third site of lane 924.
                if !matches!(e.kind, ExprKind::Var(_)) && is_temp_name(&p) && !self.is_borrow_expr(e) {
                    // Lane 579 (D1, B-2003): a view of a node's field (`discard mkn(i).w;`, `mkn(i).w;`, a `borrow` parameter's `discard n.w;`)
                    // is the node's storage: the statement frees nothing, and the node frees it once (the release of the call temporary at
                    // the statement end, the scope end of a named node, the caller of a `borrow` parameter, the release of a by-value parameter).
                    let view = self.fx.node_views.contains(&p);
                    if let Some(m) = self.res_mask(&t) {
                        if !view {
                            let c = release(&format!("res:{}:{}", m, p));
                            self.emit(c);
                        }
                    } else if self.dyn_owned(&t) {
                        if !view {
                            let h = self.helper('Y', &t)?;
                            self.emit(format!("{}(&{}, 1);", h, p));
                        }
                    } else if self.shallow(&t) == Ty::Bytes && ((matches!(e.kind, ExprKind::Call { .. }) || self.is_join(e)) || self.fx.fresh_fields.contains(&p) || self.fx.owned_try_ok.contains(&p)) {
                        // Lane 133 (B-374): a Bytes call result that is dropped (`discard recv(c)`) is freed at once.
                        let c = release(&p);
                        self.emit(c);
                    }
                }
                }
                // Lane 350 (D2): a counted value made here and dropped (`discard maybe(i);`) is released at once.
                if !p.is_empty() && is_temp_name(&p) && self.cs_owned_kind(e) {
                    if let Some(k) = self.cs_kind(&t) {
                        self.emit(cs_code('d', &k, &p));
                    }
                }
                // A Vec made here and dropped is freed at once (a named one is freed by its owner).
                if matches!(self.shallow(&t), Ty::Vec(_)) && self.fresh_vec(e) && is_temp_name(&p) {
                    let e_vec = self.vec_entry(&p, &t);
                    let c = release(&e_vec);
                    self.emit(c);
                }
                // A spawn statement drops its handle at once: the runtime may free the riverflow's record and result when it ends.
                // Lane 134: so does any expression statement of a handle type (`discard h;`, `discard r?;`, `discard recv(c);`),
                // unless the function may hold copies of a handle (`handle_shared`, decided for the whole function: the detach is
                // guarded by `RT_HS_<function>_`): the value may be a copy, and only a fresh handle dropped on the spot (the spawn
                // statement) is always safe to detach.
                // Lane 928 (B-2269): a result that owns a buffer or is counted is freed by its drop, attached at the spawn (`rt_result_drop`).
                if matches!(e.kind, ExprKind::Spawn { .. }) {
                    self.emit(format!("rt_detach({});", p));
                } else if !self.fx.handle_shared && !p.is_empty() && matches!(self.shallow(&t), Ty::Handle(_)) {
                    self.fx.hs_used = true;
                    // Lane 928 (B-2206): a named handle detached here is zeroed too, so the stale place is not detached again.
                    if matches!(e.kind, ExprKind::Var(_)) {
                        self.emit(format!("if (!RT_HS_{}_) {{ rt_detach({}); {} = 0; }}", self.fx.hs, p, p));
                    } else {
                        self.emit(format!("if (!RT_HS_{}_) rt_detach({});", self.fx.hs, p));
                    }
                }
            }
            Stmt::Return(e, line) => {
                let alias = self.fx.borrow_vec_ret && !self.fresh_moved(e);
                let (p, t) = self.expr_cs(e)?;
                let ret = self.fx.ret.clone();
                self.unify(&t, &ret, *line)?;
                if t == Ty::Never {
                    return Ok(true);
                }
                // The `with` blocks of the function close first, innermost first; a returned `Err` is kept (R-OWN-12).
                let p = if self.fx.withs.is_empty() {
                    p
                } else {
                    let v = self.tmp(t.clone());
                    self.emit(format!("{} = {};", v, p));
                    let keep = matches!(self.shallow(&t), Ty::Res(..)).then(|| format!("{}.tag == 1", v));
                    // A close error drops the returned value; only a value this return owns is freed then.
                    let owned = self.fresh_moved(e);
                    let has_cs = self.cs_kind(&t).is_some();
                    for k in (0..self.fx.withs.len()).rev() {
                        self.with_close(k, keep.as_deref(), (owned || has_cs).then_some((v.as_str(), &t)), owned, has_cs, *line)?;
                    }
                    v
                };
                self.tk(1);
                let p = self.free_for_return(p, &t, alias);
                let code = self.ret_sm(&p);
                self.emit(code);
                return Ok(true);
            }
            Stmt::SetVar { name, value, line } => {
                // `x = v;` for a var (R-VAR-2): the var is a plain local, in a state machine a frame field.
                let (place, vty) = match self.lookup(name) {
                    Some(x) => x,
                    None => return unsup(&format!("assignment to `{}`", name), *line),
                };
                // A `var` parameter is the caller's counted slot: the new value is held and the old one released there too.
                let is_cs_slot = self.fx.cs_places.contains(&place) || self.fx.cs_vars.contains(&place) || self.fx.late_vars.contains(&place);
                let counted = is_cs_slot && (self.cs_kind(&vty).is_some() || self.unresolved(&vty));
                let (p, t) = if counted { self.expr_cs(value)? } else { self.expr_mv(value)? };
                self.unify(&t, &vty, *line)?;
                if t == Ty::Never {
                    return Ok(true);
                }
                self.tk(1);
                // A reassigned Bytes var frees its old buffer (rt_bytes_free returns on a moved, NULL, place). The new
                // value is read into a temporary first: it may use the old one.
                if self.shallow(&vty) == Ty::Bytes {
                    let tv = self.tmp(vty.clone());
                    self.emit(format!("{} = {};", tv, p));
                    self.emit(format!("rt_bytes_free({});", place));
                    self.emit(format!("{} = {};", place, tv));
                } else if matches!(self.shallow(&vty), Ty::Vec(_)) {
                    // A reassigned Vec frees its old buffer after the new value is read (the new one may use the old one).
                    let tv = self.tmp(vty.clone());
                    self.emit(format!("{} = {};", tv, p));
                    let e_vec = self.vec_entry(&place, &vty);
                    let c = release(&e_vec);
                    self.emit(c);
                    self.emit(format!("{} = {};", place, tv));
                } else if self.maybe_rc(&vty) {
                    // The new value is counted for the variable; the old one is released (the new one may use it).
                    let tv = self.tmp(vty.clone());
                    self.emit(format!("{} = {};", tv, p));
                    let r = self.retain_code(&vty, &tv);
                    self.emit(r);
                    let h = self.ph('L', vty.clone());
                    self.emit(format!("{}(&{});", h, place));
                    if counted && self.unresolved(&vty) {
                        self.cs_emit_late_d(&place, &vty);
                    }
                    self.emit(format!("{} = {};", place, tv));
                } else if self.dyn_owned(&vty) {
                    // Lane 299 (A2): a reassigned unique record frees what it held, by tag (a moved record was cleared by the move).
                    let tv = self.tmp(vty.clone());
                    self.emit(format!("{} = {};", tv, p));
                    let h = self.helper('Y', &vty)?;
                    self.emit(format!("{}(&{}, 1);", h, place));
                    self.emit(format!("{} = {};", place, tv));
                } else if let Some(k) = self.cs_kind(&vty).filter(|_| counted) {
                    // Lane 350 (D2): a counted `var` holds the new value (`expr_cs` gave it a count) before the old one is released.
                    let tv = self.tmp(vty.clone());
                    self.emit(format!("{} = {};", tv, p));
                    self.emit(cs_code('d', &k, &place));
                    self.emit(format!("{} = {};", place, tv));
                } else if counted && self.unresolved(&vty) {
                    let tv = self.tmp(vty.clone());
                    self.emit(format!("{} = {};", tv, p));
                    self.cs_emit_late_d(&place, &vty);
                    self.emit(format!("{} = {};", place, tv));
                } else {
                    self.emit(format!("{} = {};", place, p));
                }
            }
            Stmt::While { cond, body, line } => {
                // A loop is labels and gotos (R-LOP-1). Its slot mark is kept so `break` can release the slots
                // its body pushed (state machines only).
                self.fx.has_while = true;
                self.fx.counter += 1;
                let id = self.fx.counter;
                let (start, end) = (format!("W{}", id), format!("E{}", id));
                let mark = if self.fx.sm || self.plain_needs_clean(self.cur_fi) {
                    let m = self.local(Ty::Int(IntTy::Int));
                    self.emit(format!("{} = rt_slot_mark();", m));
                    Some(m)
                } else {
                    None
                };
                self.tk(1); // lane 541: LoopEnter (interp.rs), once at the entry
                self.emit(format!("{}: ;", start));
                let cmark = self.fx.owned.len();
                let (c, ct) = self.expr(cond)?;
                self.unify(&ct, &Ty::Bool, *line)?;
                if ct == Ty::Never {
                    self.flush_temps(cmark, true);
                    return Ok(true);
                }
                self.tk(1);
                // The test's counted temporaries end with the test: the loop would otherwise keep one per turn.
                let cv = if self.fx.owned.len() > cmark {
                    let cb = self.tmp(Ty::Bool);
                    self.emit(format!("{} = {};", cb, c));
                    self.flush_temps(cmark, false);
                    // Lane 923: a kept call-result field owner of the test ends with the test (a Bool borrows nothing).
                    if self.fx.owned.len() > cmark {
                        let rest = self.fx.owned.split_off(cmark);
                        let (keep, kept): (Vec<String>, Vec<String>) = rest.into_iter().partition(|e| !self.fx.call_owners.contains(entry_place(e)));
                        for e in kept.iter().rev() {
                            self.emit(release(e));
                        }
                        self.fx.owned.extend(keep);
                    }
                    cb
                } else {
                    c
                };
                self.emit(format!("if (!({})) goto {};", cv, end));
                self.fx.loops.push((end.clone(), mark, start.clone()));
                self.fx.loop_owned.push(self.fx.owned.len());
                let (_, bt) = self.block(body)?;
                self.fx.loop_owned.pop();
                self.fx.loops.pop();
                if bt != Ty::Never {
                    self.unify(&bt, &Ty::Unit, *line)?;
                }
                self.tk(2); // lane 541: the loop turn's `Pop` and `Jump` (interp.rs); `continue` stays one `Op::Continue`
                self.emit(format!("goto {};", start));
                self.emit(format!("{}: ;", end));
                self.tk(1); // lane 541: LoopExit, reached by the test and by every `break`
            }
            Stmt::Break(line) => {
                let (end, mark, _) = match self.fx.loops.last().cloned() {
                    Some(l) => l,
                    None => return unsup("break outside a loop", *line),
                };
                self.loop_with_closes(*line)?;
                if let Some(m) = mark {
                    self.emit(format!("rt_slot_pop({});", m));
                }
                self.tk(1);
                // The bindings the loop body owns are freed on this path too (the block end is skipped).
                let from = self.fx.loop_owned.last().copied().unwrap_or(self.fx.owned.len());
                for place in self.fx.owned[from..].to_vec().iter().rev() {
                    self.emit(release(place));
                }
                self.emit(format!("goto {};", end));
                return Ok(true);
            }
            Stmt::Continue(line) => {
                // Like `break`, but the next iteration starts at the loop's test (R-LOP-4).
                let (start, mark) = match self.fx.loops.last().cloned() {
                    Some((_, m, st)) => (st, m),
                    None => return unsup("continue outside a loop", *line),
                };
                self.loop_with_closes(*line)?;
                if let Some(m) = mark {
                    self.emit(format!("rt_slot_pop({});", m));
                }
                self.tk(1);
                let from = self.fx.loop_owned.last().copied().unwrap_or(self.fx.owned.len());
                for place in self.fx.owned[from..].to_vec().iter().rev() {
                    self.emit(release(place));
                }
                self.emit(format!("goto {};", start));
                return Ok(true);
            }
            Stmt::Assign { base, path, value, line } => {
                let (place, bty) = match self.lookup(base) {
                    Some(x) => x,
                    None => return unsup(&format!("assignment to `{}`", base), *line),
                };
                // Lane 540 (D3 (b)): a field store into a counted record (a `var` record, a `var` parameter) keeps a count of the new value
                // and releases the old one; a record that is not counted reads the value as before (pinned).
                let counted = (self.fx.cs_places.contains(&place) || self.fx.cs_vars.contains(&place)) && self.cs_kind(&bty).is_some()
                    || (!self.fx.borrowed.contains(&place) && (self.dyn_owned(&bty) || self.is_rc(&bty)));
                let (p, vt) = if counted { self.expr_cs(value)? } else { self.expr_mv(value)? };
                if vt == Ty::Never {
                    return Ok(true);
                }
                let mut lhs = place;
                let mut cur = bty;
                for f in path {
                    let sn = match self.shallow(&cur) {
                        Ty::Named(n) => n,
                        _ => return unsup("field assignment on a value that is not a struct", *line),
                    };
                    lhs = format!("{}.f_{}", self.dv(&cur, &lhs), f);
                    cur = self.field_ty(&sn, f, *line)?;
                }
                self.unify(&vt, &cur, *line)?;
                self.tk(1);
                if self.maybe_rc(&cur) {
                    let tv = self.tmp(cur.clone());
                    self.emit(format!("{} = {};", tv, p));
                    let r = self.retain_code(&cur, &tv);
                    self.emit(r);
                    let h = self.ph('L', cur.clone());
                    self.emit(format!("{}(&{});", h, lhs));
                    self.emit(format!("{} = {};", lhs, tv));
                } else if matches!(self.shallow(&cur), Ty::Vec(_)) {
                    let tv = self.tmp(cur.clone());
                    self.emit(format!("{} = {};", tv, p));
                    let e_vec = self.vec_entry(&lhs, &cur);
                    let c = release(&e_vec);
                    self.emit(c);
                    self.emit(format!("{} = {};", lhs, tv));
                } else if self.shallow(&cur) == Ty::Bytes {
                    // A Bytes field frees the buffer it held (a field is only moved out by destructuring, which consumes
                    // the owner, so the old value is live here); the new value is read first, it may use the old one.
                    let tv = self.tmp(cur.clone());
                    self.emit(format!("{} = {};", tv, p));
                    self.emit(format!("rt_bytes_free({});", lhs));
                    self.emit(format!("{} = {};", lhs, tv));
                } else if self.dyn_owned(&cur) {
                    // Lane 299 (A2): a unique record that owns a buffer frees what it held, by tag, before the new value lands.
                    let tv = self.tmp(cur.clone());
                    self.emit(format!("{} = {};", tv, p));
                    let h = self.helper('Y', &cur)?;
                    self.emit(format!("{}(&{}, 1);", h, lhs));
                    self.emit(format!("{} = {};", lhs, tv));
                } else if let Some(k) = self.cs_kind(&cur).filter(|_| counted) {
                    // Lane 540 (D3 (b)): the new value holds its count (`expr_cs`) before the old one is released.
                    let tv = self.tmp(cur.clone());
                    self.emit(format!("{} = {};", tv, p));
                    self.emit(cs_code('d', &k, &lhs));
                    self.emit(format!("{} = {};", lhs, tv));
                } else {
                    self.emit(format!("{} = {};", lhs, p));
                }
            }
        }
        Ok(false)
    }

    /// A Vec operand that is read or mutated in place (lane 121): a bare name is its own place; any other value is read
    /// into a temporary, which is freed after the use (the returned release). Returns the place, the element type and the
    /// release of a temporary.
    fn vec_operand(&mut self, e: &'a Expr, line: usize) -> R<(String, Ty, Option<String>)> {
        let (p, t) = match &e.kind {
            ExprKind::Var(n) => {
                self.tk(1); // lane 541: the `Load` of the name (interp.rs), which a name read by `var_rc` pays too
                self.lookup(n).ok_or_else(|| format!("cgen: internal: unbound `{}`", n))?
            }
            _ => self.expr(e)?,
        };
        let elem = self.fresh();
        self.unify(&t, &Ty::Vec(Box::new(elem.clone())), line)?;
        if t == Ty::Never {
            return Ok((String::new(), Ty::Never, None));
        }
        let free = if self.fresh_vec(e) && is_temp_name(&p) {
            let vt = Ty::Vec(Box::new(elem.clone()));
            Some(self.vec_entry(&p, &vt))
        } else {
            None
        };
        Ok((p, elem, free))
    }

    /// The place a Vec mutator changes (lane 121, B-992): a bare name or a field path `s.slots` / `s.a.slots`.
    fn vec_mut_place(&mut self, e: &'a Expr, line: usize) -> R<(String, Ty)> {
        let Some((base, path)) = crate::parser::field_path(e) else {
            return unsup("a Vec mutator on something other than a name", line);
        };
        let (mut p, mut cur) = self.lookup(&base).ok_or_else(|| format!("cgen: internal: unbound `{}`", base))?;
        for f in &path {
            let sn = match self.shallow(&cur) {
                Ty::Named(n) => n,
                _ => return unsup(&format!("field `.{}` of `{}` in Vec mutator", f, base), line),
            };
            p = format!("{}.f_{}", self.dv(&cur, &p), f);
            cur = self.field_ty(&sn, f, line)?;
        }
        let elem = self.fresh();
        self.unify(&cur, &Ty::Vec(Box::new(elem.clone())), line)?;
        Ok((p, elem))
    }

    /// The Vec builtins (lane 121, Vec stage A). Lengths and indexes are checked here with the interpreter's E1410 text.
    fn vec_call(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        let arity = |n: usize| -> R<()> {
            if args.len() == n {
                Ok(())
            } else {
                unsup(&format!("`{}` with {} arguments", name, args.len()), line)
            }
        };
        match name {
            "__arvec_new_in" => {
                arity(1)?;
                let (av, at) = self.expr(&args[0])?;
                self.unify(&at, &Ty::Int(IntTy::Int), line)?;
                if at == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let elem = self.fresh();
                let vt = Ty::Vec(Box::new(elem));
                let t = self.tmp(vt.clone());
                self.tk(1);
                self.emit(format!("rt_arena_charge({av}, 0); {t}.data = NULL; {t}.len = 0; {t}.cap = -1;", av = av, t = t));
                Ok((t, vt))
            }
            "__arvec_charge" => {
                arity(2)?;
                let (av, at) = self.expr(&args[0])?;
                self.unify(&at, &Ty::Int(IntTy::Int), line)?;
                let (nv, nt) = self.expr(&args[1])?;
                self.unify(&nt, &Ty::Int(IntTy::Int), line)?;
                self.tk(1);
                self.emit(format!("rt_arena_charge({av}, (uint64_t)(({nv}) > 0 ? ({nv}) : 0));", av = av, nv = nv));
                Ok(self.unit())
            }
            "__arvec_fill_in" => {
                arity(3)?;
                let (av, at) = self.expr(&args[0])?;
                self.unify(&at, &Ty::Int(IntTy::Int), line)?;
                if at == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let (n, nt) = self.expr(&args[1])?;
                self.unify(&nt, &Ty::Int(IntTy::Int), line)?;
                if nt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let (x, xt) = self.expr_cs(&args[2])?;
                if xt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let nv = self.tmp(Ty::Int(IntTy::Int));
                let k = self.tmp(Ty::Int(IntTy::Int));
                let vt = Ty::Vec(Box::new(xt.clone()));
                let t = self.tmp(vt.clone());
                self.emit(format!("{} = {};", nv, n));
                self.emit(format!("if ({nv} < 0 || {nv} > (1 << 26)) rt_fail_s(\"vec size out of range\");", nv = nv));
                self.emit(format!(
                    "if ({nv} > 0) {{ {t}.data = rt_arena_alloc_raw({av}, (size_t){nv} * sizeof *{t}.data, 16); {t}.len = {nv}; {t}.cap = ~{nv}; }} else {{ rt_arena_charge({av}, 0); {t}.data = NULL; {t}.len = 0; {t}.cap = -1; }}",
                    nv = nv, t = t, av = av
                ));
                self.emit(format!("for ({k} = 0; {k} < {nv}; {k}++) {{", k = k, nv = nv));
                self.cs_emit('r', &x, &xt);
                self.emit(format!("{t}.data[{k}] = {x}; }}", t = t, k = k, x = x));
                if let Some(kd) = self.cs_kind(&xt) {
                    self.emit(cs_code('d', &kd, &x));
                } else if self.unresolved(&xt) {
                    self.cs_emit_late_d(&x, &xt);
                }
                Ok((t, vt))
            }
            "__arvec_push_in" => {
                arity(3)?;
                let (av, at) = self.expr(&args[0])?;
                self.unify(&at, &Ty::Int(IntTy::Int), line)?;
                if at == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let (p, elem) = self.vec_mut_place(&args[1], line)?;
                let (x, xt) = self.expr_cs(&args[2])?;
                self.unify(&xt, &elem, line)?;
                if xt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                self.emit(format!(
                    "{{ int64_t rc_ = ~{p}.cap; if ({p}.len == rc_) {{ {p}.data = rt_arena_vec_grow({av}, {p}.data, {p}.len, &rc_, sizeof *{p}.data); {p}.cap = ~rc_; }} {p}.data[{p}.len++] = {x}; }}",
                    p = p, av = av, x = x
                ));
                Ok(self.unit())
            }
            "vec_new" => {
                arity(0)?;
                let elem = self.fresh();
                let vt = Ty::Vec(Box::new(elem));
                let t = self.tmp(vt.clone());
                self.tk(1);
                self.emit(format!("{t}.data = NULL; {t}.len = 0; {t}.cap = 0;", t = t));
                Ok((t, vt))
            }
            "vec_fill" => {
                arity(2)?;
                let (n, nt) = self.expr(&args[0])?;
                self.unify(&nt, &Ty::Int(IntTy::Int), line)?;
                if nt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let (x, xt) = self.expr_cs(&args[1])?;
                if xt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let elem = self.shallow(&xt);
                let is_zero = self.is_all_zero_const_expr(&args[1], &elem);
                self.tk(1);
                let nv = self.tmp(Ty::Int(IntTy::Int));
                let vt = Ty::Vec(Box::new(xt.clone()));
                let t = self.tmp(vt.clone());
                self.emit(format!("{} = {};", nv, n));
                self.emit(format!("if ({nv} < 0 || {nv} > (1 << 26)) rt_fail_s(\"vec size out of range\");", nv = nv));
                if is_zero {
                    self.emit(format!(
                        "{t}.data = {nv} > 0 ? rt_calloc_zeroed((size_t){nv}, sizeof *{t}.data) : NULL; {t}.len = {nv}; {t}.cap = {nv};",
                        t = t,
                        nv = nv
                    ));
                } else {
                    let k = self.tmp(Ty::Int(IntTy::Int));
                    self.emit(format!("{t}.data = {nv} > 0 ? rt_alloc((size_t){nv} * sizeof *{t}.data) : NULL; {t}.len = {nv}; {t}.cap = {nv};", t = t, nv = nv));
                    self.emit(format!("for ({k} = 0; {k} < {nv}; {k}++) {{", k = k, nv = nv));
                    self.cs_emit('r', &x, &xt);
                    self.emit(format!("{t}.data[{k}] = {x}; }}", t = t, k = k, x = x));
                    if let Some(kd) = self.cs_kind(&xt) {
                        self.emit(cs_code('d', &kd, &x));
                    } else if self.unresolved(&xt) {
                        self.cs_emit_late_d(&x, &xt);
                    }
                }
                Ok((t, vt))
            }
            "vec_len" => {
                arity(1)?;
                let (p, elem, free) = self.vec_operand(&args[0], line)?;
                if elem == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1); // lane 541: the builtin's `Call` (interp.rs), as `vec_new` and the mutators pay theirs
                let t = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{} = (int64_t)({}.len);", t, p));
                if let Some(f) = free {
                    self.emit(release(&f));
                }
                Ok((t, Ty::Int(IntTy::Int)))
            }
            "vec_push" => {
                arity(2)?;
                let (p, elem) = self.vec_mut_place(&args[0], line)?;
                let (x, xt) = self.expr_cs(&args[1])?;
                self.unify(&xt, &elem, line)?;
                if xt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                self.emit(format!(
                    "if ({p}.len == {p}.cap) {p}.data = rt_vec_grow({p}.data, {p}.len, &{p}.cap, sizeof *{p}.data); {p}.data[{p}.len++] = {x};",
                    p = p,
                    x = x
                ));
                Ok(self.unit())
            }
            "vec_pop" => {
                arity(1)?;
                let (p, elem) = self.vec_mut_place(&args[0], line)?;
                let ot = Ty::Opt(Box::new(elem));
                let t = self.tmp(ot.clone());
                self.tk(1);
                self.emit(format!("if ({p}.len == 0) {{ {t}.tag = 0; }} else {{ {t}.tag = 1; {t}.some = {p}.data[--{p}.len]; }}", p = p, t = t));
                Ok((t, ot))
            }
            "vec_swap" => {
                arity(3)?;
                let (p, elem) = self.vec_mut_place(&args[0], line)?;
                let (i, it) = self.expr(&args[1])?;
                self.unify(&it, &Ty::Int(IntTy::Int), line)?;
                if it == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let (j, jt) = self.expr(&args[2])?;
                self.unify(&jt, &Ty::Int(IntTy::Int), line)?;
                if jt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let (a, b) = (self.tmp(Ty::Int(IntTy::Int)), self.tmp(Ty::Int(IntTy::Int)));
                let te = self.tmp(elem);
                self.emit(format!("{} = {}; {} = {};", a, i, b, j));
                self.emit(format!(
                    "if ((uint64_t){a} >= (uint64_t){p}.len || (uint64_t){b} >= (uint64_t){p}.len) rt_vec_swap_oob({p}.len, {a}, {b});",
                    a = a,
                    b = b,
                    p = p
                ));
                self.emit(format!("{te} = {p}.data[{a}]; {p}.data[{a}] = {p}.data[{b}]; {p}.data[{b}] = {te};", te = te, p = p, a = a, b = b));
                Ok(self.unit())
            }
            "vec_clear" => {
                arity(1)?;
                let (p, elem) = self.vec_mut_place(&args[0], line)?;
                self.tk(1);
                if let Some(k) = self.cs_kind(&elem) {
                    let d = cs_code('d', &k, &format!("{}.data[i_]", p));
                    self.emit(format!("for (size_t i_ = 0; i_ < {p}.len; i_++) {{ {d} }}", p = p, d = d));
                } else if self.unresolved(&elem) {
                    let cm = format!("/*VCC{}*/", self.fx.late.len());
                    self.emit(cm.clone());
                    self.fx.late.push((cm, 'C', p.clone(), elem));
                }
                self.emit(format!("{}.len = 0;", p));
                Ok(self.unit())
            }
            other => unsup(&format!("the Vec builtin `{}`", other), line),
        }
    }

    /// `v[i]` (lane 121): a checked read of the element. A temporary base is freed after the read. A hidden name (`tmp#N`, `for#idx`)
    /// is not named in the index error: `Vec`, as for any other base (T65 fix round 2, review F2).
    fn vec_index_read(&mut self, base: &'a Expr, index: &'a Expr, line: usize) -> R<(String, Ty)> {
        let name = match &base.kind {
            ExprKind::Var(n) if !n.contains('#') => n.clone(),
            _ => "Vec".to_string(),
        };
        let (p, elem, free) = self.vec_operand(base, line)?;
        if elem == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        let (ix, it) = self.expr(index)?;
        self.unify(&it, &Ty::Int(IntTy::Int), line)?;
        if it == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        self.tk(1);
        let iv = self.tmp(Ty::Int(IntTy::Int));
        let t = self.tmp(elem.clone());
        self.emit(format!("{} = {};", iv, ix));
        self.emit(format!(
            "if ((uint64_t){iv} >= (uint64_t){p}.len) rt_vec_oob(\"{n}\", {p}.len, {iv});",
            iv = iv,
            p = p,
            n = c_escape(&name)
        ));
        self.emit(format!("{} = {}.data[{}];", t, p, iv));
        if self.cs_kind(&elem).is_some() {
            self.cs_emit('r', &t, &elem);
            self.cs_reg_temp(&t, &elem);
        } else if self.unresolved(&elem) {
            self.cs_late_temp(&t, &elem);
        }
        if let Some(f) = free {
            self.emit(release(&f));
        }
        Ok((t, elem))
    }

    /// `[a, b, c]` (lane 121): the buffer is allocated once the elements are evaluated, so an early exit in an element
    /// leaks nothing.
    fn vec_lit(&mut self, elems: &'a [Expr], line: usize) -> R<(String, Ty)> {
        let elem = self.fresh();
        let mut vals = Vec::new();
        for e in elems {
            let (p, t) = self.expr_cs(e)?;
            self.unify(&t, &elem, line)?;
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            vals.push(p);
        }
        let vt = Ty::Vec(Box::new(elem));
        let t = self.tmp(vt.clone());
        self.tk(1);
        let n = vals.len();
        self.emit(format!("{t}.len = {n}; {t}.cap = {n};", t = t, n = n));
        if n == 0 {
            self.emit(format!("{}.data = NULL;", t));
        } else {
            self.emit(format!("{t}.data = rt_alloc((size_t){n} * sizeof *{t}.data);", t = t, n = n));
            for (k, p) in vals.iter().enumerate() {
                self.emit(format!("{}.data[{}] = {};", t, k, p));
            }
        }
        Ok((t, vt))
    }

    /// `v[i] = e`, `v[i].f = e`, `s.slots[i] = e`, and `s.a.slots[i].f = e` (lane 121, B-992):
    /// the index and the value are evaluated first, then the checked write.
    fn vec_index_assign(&mut self, base: &'a str, vec_path: &'a [String], index: &'a Expr, path: &'a [String], value: &'a Expr, line: usize) -> R<bool> {
        let (mut p, mut cur) = self.lookup(base).ok_or_else(|| format!("cgen: internal: unbound `{}`", base))?;
        for f in vec_path {
            let sn = match self.shallow(&cur) {
                Ty::Named(n) => n,
                _ => return unsup(&format!("field `.{}` of `{}` in Vec index assign", f, base), line),
            };
            p = format!("{}.f_{}", self.dv(&cur, &p), f);
            cur = self.field_ty(&sn, f, line)?;
        }
        let elem = self.fresh();
        self.unify(&cur, &Ty::Vec(Box::new(elem.clone())), line)?;
        let (ix, it) = self.expr(index)?;
        self.unify(&it, &Ty::Int(IntTy::Int), line)?;
        if it == Ty::Never {
            return Ok(true);
        }
        let counted_write = path.is_empty() || matches!(self.shallow(&elem), Ty::Named(_));
        let (v, vt) = if counted_write { self.expr_cs(value)? } else { self.expr_mv(value)? };
        if vt == Ty::Never {
            return Ok(true);
        }
        self.tk(1);
        let iv = self.tmp(Ty::Int(IntTy::Int));
        self.emit(format!("{} = {};", iv, ix));
        let mut lhs = format!("{}.data[{}]", p, iv);
        let mut at = self.zonk(&elem)?;
        if path.is_empty() {
            self.unify(&vt, &elem, line)?;
        }
        for f in path {
            let sn = match self.shallow(&at) {
                Ty::Named(n) => n,
                _ => return unsup(&format!("a field of an element of `{}`", base), line),
            };
            let ft = self.field_ty(&sn, f, line)?;
            lhs.push_str(&format!(".f_{}", f));
            at = ft;
        }
        if !path.is_empty() {
            self.unify(&vt, &at, line)?;
        }
        self.emit(format!(
            "if ((uint64_t){iv} >= (uint64_t){p}.len) rt_vec_oob(\"{n}\", {p}.len, {iv});",
            iv = iv,
            p = p,
            n = c_escape(base)
        ));
        if path.is_empty() {
            if let Some(k) = self.cs_kind(&at) {
                self.emit(cs_code('d', &k, &lhs));
            } else if self.unresolved(&at) {
                self.cs_emit_late_d(&lhs, &at);
            }
        } else if !self.is_rc(&elem) {
            if let Some(k) = self.cs_kind(&at) {
                self.emit(cs_code('d', &k, &lhs));
            } else if self.unresolved(&at) {
                self.cs_emit_late_d(&lhs, &at);
            }
        }
        self.emit(format!("{} = {};", lhs, v));
        Ok(false)
    }

    /// An expression. A value of counted type (lane 120) is a temporary that holds one count; its statement releases it.
    fn expr(&mut self, e: &'a Expr) -> R<(String, Ty)> {
        // Lane 318: only a block, `if` or `match` passes a read position on to its tails; any other expression drops it. Lane 486 (D1): an
        // `arena` or `with` block passes it on too, to its block's tail (`arena_block`, `with_block`).
        let rd = std::mem::take(&mut self.fx.read_tail);
        self.fx.read_tail = rd.filter(|_| {
            matches!(e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. })
        });
        self.note_lent_read(e);
        let (p, t) = self.expr_raw(e)?;
        if !self.group.is_empty() {
            self.reg_temp(&p, &t);
        }
        // Lane 350 (D3): a counted value that is a borrow of someone else's count (a field, an element, the Ok payload of `?`, a method's
        // result) and that no reader or keeping consumer asked for is pinned, like a name read that nobody granted: whatever takes it
        // may keep it past the release of the holder it was borrowed from. A name is pinned by `var_rc`; an owned value is not a borrow.
        if !p.is_empty() && !matches!(e.kind, ExprKind::Var(_)) && !self.cs_owned_kind(e) && !self.fx.cs_grant.contains(&(e as *const Expr as usize)) {
            self.cs_emit('p', &p, &t);
        }
        Ok((p, t))
    }

    fn expr_raw(&mut self, e: &'a Expr) -> R<(String, Ty)> {
        let line = e.line;
        match &e.kind {
            ExprKind::Index { base, index } => self.vec_index_read(base, index, line),
            ExprKind::VecLit(elems) => self.vec_lit(elems, line),
            ExprKind::Is { .. } => unreachable!("`is` is lowered to `match` before this pass (lower.rs)"),
            ExprKind::Match { scrut, arms } => self.match_expr(scrut, arms, line),
            ExprKind::Int(n, site) => {
                let w = *site.borrow();
                self.tk(1);
                let t = self.tmp(num_ty(w));
                if w == IntTy::Float {
                    self.emit(format!("{} = (double){};", t, int_lit(*n)));
                } else {
                    self.emit(format!("{} = {};", t, int_lit(*n)));
                }
                Ok((t, num_ty(w)))
            }
            ExprKind::Float(x) => {
                self.tk(1);
                let t = self.tmp(Ty::Float);
                // Rust prints the shortest text that reads back as the same double, and it is a valid C literal.
                self.emit(format!("{} = {:?};", t, x));
                Ok((t, Ty::Float))
            }
            ExprKind::Str(s) => {
                self.tk(1);
                let t = self.tmp(Ty::Str);
                if self.lib_mode {
                    self.emit(format!("{} = (rt_str){{ (const char*)\"{}\", {}, NULL }};", t, c_escape(s), s.len()));
                } else {
                    self.emit(format!("{} = (rt_str){{ (const char*)\"{}\", {} }};", t, c_escape(s), s.len()));
                }
                Ok((t, Ty::Str))
            }
            ExprKind::Bool(b) => {
                self.tk(1);
                let t = self.tmp(Ty::Bool);
                self.emit(format!("{} = {};", t, if *b { 1 } else { 0 }));
                Ok((t, Ty::Bool))
            }
            ExprKind::Var(name) => {
                self.fx.cs_ok = self.fx.cs_grant.contains(&(e as *const Expr as usize));
                self.var(name, line)
            }
            ExprKind::Neg(inner, site) => {
                let w = *site.borrow();
                // `-128` is one literal (types.rs): the negative value is stored, so `-128` fits `Int8`.
                if let ExprKind::Int(n, _) = &inner.kind {
                    self.tk(2);
                    let t = self.tmp(num_ty(w));
                    if w == IntTy::Float {
                        self.emit(format!("{} = -(double){};", t, int_lit(*n)));
                    } else {
                        self.emit(format!("{} = {};", t, int_lit(-*n)));
                    }
                    return Ok((t, num_ty(w)));
                }
                let (p, t) = self.expr(inner)?;
                self.unify(&t, &num_ty(w), line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                if w == IntTy::Float {
                    let r = self.tmp(Ty::Float);
                    self.emit(format!("{} = -{};", r, p));
                    return Ok((r, Ty::Float));
                }
                let r = self.tmp(Ty::Int(w));
                let ct = c_int_type(w);
                // Exact negation at the type's own width: `0 - p` overflows exactly when `-p` is outside the range.
                self.emit(format!(
                    "{{ {ct} r_; {chk} {r} = r_; }}",
                    chk = ovf_stmt(&format!("__builtin_sub_overflow(({ct})0, ({p}), &r_)")),
                    r = r,
                    ct = ct
                ));
                Ok((r, Ty::Int(w)))
            }
            ExprKind::Binary { op: op @ (BinOp::And | BinOp::Or), lhs, rhs, .. } => {
                self.logical(*op == BinOp::Or, lhs, rhs, line)
            }
            ExprKind::Binary { op, lhs, rhs, ty } => {
                let w = *ty.borrow();
                self.binary(*op, w, lhs, rhs, line)
            }
            ExprKind::Not(inner) => {
                let (p, t) = self.expr(inner)?;
                self.unify(&t, &Ty::Bool, line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let r = self.tmp(Ty::Bool);
                self.emit(format!("{} = !{};", r, p));
                Ok((r, Ty::Bool))
            }
            ExprKind::BitNot(inner, site) => {
                let w = *site.borrow();
                let (p, t) = self.expr(inner)?;
                self.unify(&t, &Ty::Int(w), line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let r = self.tmp(Ty::Int(w));
                // The complement is computed in int (or wider) and converted back: no overflow, and the
                // conversion of an out-of-range value to an unsigned type is defined (R-OPS-3).
                self.emit(format!("{} = ({})(~({}));", r, c_int_type(w), p));
                Ok((r, Ty::Int(w)))
            }
            ExprKind::Try(inner, site) => self.try_expr(inner, site, line),
            ExprKind::If { cond, then, els } => self.if_expr(cond, then, els.as_ref(), line),
            ExprKind::Block(b) => self.block(b),
            ExprKind::TryBlock(b) => self.try_block(b),
            ExprKind::With { name, value, body, conv } => self.with_block(name, value, body, conv, line),
            ExprKind::StructLit { name, fields } => self.struct_lit(name, fields, line),
            ExprKind::Variant { ty, name, args } => self.variant(ty, name, args, line),
            ExprKind::StaticCall { .. } => unreachable!("mono.rs makes a static trait call a plain call (lane 283)"),
            ExprKind::Field { base, name } => {
                let r = self.field(e, base, name, line)?;
                // Lane 511 (D1): a Vec that `field` took out of an owned call result (or of a field of one) is a buffer nothing else owns.
                if matches!(self.shallow(&r.1), Ty::Vec(_)) && self.fx.fresh_fields.contains(&r.0) {
                    self.fx.fresh_field_vecs.insert(crate::tailcall::key(e));
                }
                Ok(r)
            }
            ExprKind::Method { recv, name, args, .. } => self.method(recv, name, args, line),
            ExprKind::Call { name, args, .. } if self.fx.tail.contains(&crate::tailcall::key(e)) => {
                self.fx.tail_done.insert(crate::tailcall::key(e));
                let extra = self.textra.get(&crate::tailcall::key(e)).copied().unwrap_or(0);
                if *name == self.fns[self.cur_fi].def.name && !self.fx.self_musttail {
                    self.tail_self_call(name, args, line, extra)
                } else {
                    self.mutual_tail_call(name, args, line, extra)
                }
            }
            ExprKind::Call { name, args, .. } => {
                // Lane 545 (D1): a granted `own(x)` passes its grant to `x` for the read of `x`, as `expr_ro` does for its own argument, so a
                // name inside it is a borrow (no pin) and a value that `x` makes is the one `cs_owned_kind` says. An `own` that nobody granted
                // (a `Vec` store, a channel send, a spawn argument) keeps its argument ungranted, so the name stays pinned (lane 350 D3).
                // T63 interaction fix (117.545): a granted `own` of a late slot that `var_rc` would read as a bare copy the statement may free
                // (`late_unretained`) grants nothing either, so that name is pinned as on main.
                let ak = match args.as_slice() {
                    [a] if name == "own" && !self.fn_idx.contains_key(name) && self.fx.cs_grant.contains(&(e as *const Expr as usize)) => Some(a as *const Expr as usize),
                    _ => None,
                };
                let fresh = ak.is_some_and(|k| self.fx.cs_grant.insert(k));
                let r = self.call(name, args, line);
                if let (Some(k), true) = (ak, fresh) {
                    self.fx.cs_grant.remove(&k);
                }
                r
            }
            ExprKind::Spawn { name, args } => self.spawn(name, args, line),
            ExprKind::Arena { name, budget, block } => self.arena_block(name, budget.as_deref(), block, line),
            ExprKind::NewIn { ty, region, fields } => self.new_in(ty, region, fields, line),
            ExprKind::Decode { target, arg } => self.decode(target, arg, line),
            ExprKind::Select { line: sline, arms } => self.select_expr(arms, *sline),
        }
    }

    /// `match e { pat => expr, ... }` (R-MAT-1, R-MAT-2): the scrutinee is copied to a temporary, each arm tests its
    /// tag and binds its payload, and a failed test jumps to the next arm.
    fn match_expr(&mut self, scrut: &'a Expr, arms: &'a [Arm], line: usize) -> R<(String, Ty)> {
        let rd = std::mem::take(&mut self.fx.read_tail);
        let tk = std::mem::take(&mut self.fx.take_call_field);
        // A name that owns a `Result` with Bytes payloads is matched in place: the arms move the payloads they bind out of
        // its place (clearing them there) and the rest stays with the name, which frees it at its scope end. This is also
        // what keeps a tag-only `x is Ok(_)` from consuming `x`. Any other scrutinee is copied into a temporary.
        // A lowered `unique dyn` that owns Bytes is matched in place the same way (lane 129, B-653).
        let in_place = match &scrut.kind {
            ExprKind::Var(n) => match self.lookup(n) {
                Some((place, t)) if (self.res_owns(&t) || self.dyn_owned(&t)) && !self.fx.borrowed.contains(&place) => Some((place, t)),
                _ => None,
            },
            _ => None,
        };
        let owned_mark = self.fx.owned.len();
        let tmp_scrut = in_place.is_none();
        // Lane 298 (117.298 A3, B-892, B-896): a tag test (no arm binds) moves nothing (R-MAT-6). A scrutinee that is a field read
        // of a name or wholly a borrow is read, not taken out, and its copy owns nothing; one whose tails mix a borrow and an
        // owned value keeps its owned copy, and each borrowed tail empties the copy it gives (`scrub_copy`).
        let tag_only = arms.iter().all(|a| match &a.pat {
            Pat::Wild => true,
            Pat::Variant { binds, .. } => binds.iter().all(|b| b == "_" || crate::patlower::inspection(b)),
            _ => false,
        });
        let lent = tmp_scrut
            && tag_only
            && (self.all_borrow(scrut) || self.all_read(scrut, &mut Vec::new()) || (matches!(scrut.kind, ExprKind::Field { .. }) && matches!(self.field_chain(scrut), Ok(Some(_)))));
        let mut scrub = Vec::new();
        if tmp_scrut && tag_only && !lent {
            if self.is_borrow_expr(scrut) {
                self.borrow_tails(scrut, &mut scrub);
            }
            // Lane 318: a tail that reads a node field leaves it in place, so its copy owns nothing either.
            self.read_tails(scrut, &mut Vec::new(), &mut scrub);
        }
        self.fx.scrub.extend(scrub.iter().copied());
        let mut fresh_scrut = false;
        let mut view_scrut = false;
        let (sp, st) = match in_place {
            Some((place, t)) => {
                self.tk(1);
                (place, t)
            }
            None => {
                // A Bytes name matched is moved into the match (its payload binds a copy, which is not owned).
                // Lane 318: the scrutinee of a tag test is a read position.
                self.fx.read_tail = tag_only.then(|| self.fx.scopes.len());
                let (sp0, st) = if !lent && self.is_bytes_name(scrut) {
                    self.expr_mv(scrut)?
                } else if !lent && matches!(scrut.kind, ExprKind::Field { .. }) {
                    // Lane 540 (D3 (c)): a field matched in place is a granted read: the arms bind borrowed views of its counted payload.
                    self.expr_ro(scrut, true)?
                } else {
                    // Lane 350 (D2): the arms bind borrowed views of a counted payload; an owned scrutinee is released with the match.
                    self.expr_ro(scrut, false)?
                };
                if st == Ty::Never {
                    self.fx.read_tail = rd;
                    self.fx.take_call_field = tk;
                    for k in &scrub {
                        self.fx.scrub.remove(k);
                    }
                    self.fx.owned.truncate(owned_mark);
                    return Ok((String::new(), Ty::Never));
                }
                let sp = self.tmp(st.clone());
                self.emit(format!("{} = {};", sp, sp0));
                // Lane 903 (B-2078): a field handed on from a call result nothing counts (`fresh_fields`) is an owned scrutinee.
                fresh_scrut = matches!(scrut.kind, ExprKind::Field { .. }) && (self.fx.fresh_fields.contains(&sp0) || self.fx.taken_reads.contains(&crate::tailcall::key(scrut)));
                // Lane 923 (B-2283, B-1973): a tag test of a field copied out of a node's storage that the read neither took out nor handed on
                // (`node_views`) owns nothing: the node frees its field.
                view_scrut = tag_only && !fresh_scrut && matches!(scrut.kind, ExprKind::Field { .. }) && self.fx.node_views.contains(&sp0);
                (sp, st)
            }
        };
        for k in &scrub {
            self.fx.scrub.remove(k);
        }
        let first = arms.iter().find_map(|a| match &a.pat {
            Pat::Variant { ty, .. } if !ty.is_empty() => Some(ty.clone()),
            _ => None,
        });
        // Unqualified variant patterns (R-MAT-5) take the enum from the scrutinee, whose type the checker resolved.
        let first = match first {
            None if arms.iter().any(|a| matches!(a.pat, Pat::Variant { .. })) => match self.zonk(&st)? {
                Ty::Res(..) => Some("Result".to_string()),
                Ty::Opt(..) => Some("Option".to_string()),
                Ty::Named(n) => Some(n),
                Ty::Syncx(n, _) => Some(n),
                _ => None,
            },
            f => f,
        };
        // The enum of the variant patterns (or Result); a match with only catch-alls needs no type.
        let kind = match first {
            Some(t) if t == "Result" => {
                let (e, x) = (self.fresh(), self.fresh());
                self.unify(&st, &Ty::Res(Box::new(e), Box::new(x)), line)?;
                Some(t)
            }
            Some(t) if t == "Option" => {
                let x = self.fresh();
                self.unify(&st, &Ty::Opt(Box::new(x)), line)?;
                Some(t)
            }
            Some(t) if matches!(t.as_str(), "OnceAcquire" | "PoolAcquire" | "SfOutcome") && !self.types.contains_key(&t) => {
                let args = if t == "SfOutcome" {
                    vec![self.fresh(), self.fresh()]
                } else {
                    vec![self.fresh()]
                };
                self.unify(&st, &Ty::Syncx(t.clone(), args), line)?;
                Some(t)
            }
            Some(t) => {
                self.unify(&st, &Ty::Named(t.clone()), line)?;
                Some(t)
            }
            None => None,
        };
        // An `Option` whose element type is not known yet is decided when the program is finished (placeholders N and M).
        if let Some(n) = kind.as_deref().filter(|n|self.borrowed_ports.contains_key(*n)) {
            self.fx.read_tail = rd;
            self.fx.take_call_field = tk;
            return self.borrowed_call(n, &sp, arms, line);
        }
        let st0 = st.clone();
        let late = self.opt_unresolved(&st0);
        let st = self.zonk(&st)?;
        // A node scrutinee is read through its pointer; an option of a node is the pointer itself (NULL is `None`).
        let sv = self.dv(&st, &sp);
        let niche = self.is_niche(&st);
        // A temporary scrutinee that owns Bytes payloads is owned by the match until its end: what no arm binds is freed
        // there, on an early exit, and when the riverflow is cancelled in an arm (lane 038).
        let mask = self.res_mask(&st);
        let dyn_scrut = self.dyn_owned(&st) && (!tmp_scrut || fresh_scrut || !matches!(scrut.kind, ExprKind::Var(_) | ExprKind::Field { .. }));
        if tmp_scrut && !lent && !view_scrut {
            if let Some(m) = &mask {
                self.own_res(&sp, m);
            } else if dyn_scrut && (fresh_scrut || !matches!(scrut.kind, ExprKind::Var(_) | ExprKind::Field { .. })) {
                // A fresh `dyn` (a call result) is the match's; a borrowed name or a field read only lends its copy.
                self.own_dyn(&sp, &st)?;
            }
        }
        self.tk(1); // lane 541: `Bind` of the scrutinee (interp.rs `ExprKind::Match`)
        let res = self.fresh();
        let rp = self.tmp(res.clone());
        self.emit(format!("memset(&{rp}, 0, sizeof {rp});", rp = rp));
        self.fx.counter += 1;
        let id = self.fx.counter;
        let end = format!("M{}", id);
        let mut arm_kept: Vec<String> = Vec::new();
        let mut any_value = false;
        for (k, arm) in arms.iter().enumerate() {
            let mark = self.fx.scopes.len();
            let skip = format!("A{}_{}", id, k);
            let mut tested = false;
            self.tk(1); // lane 541: `Arm`, paid by every arm that is tested, taken or not
            match &arm.pat {
                Pat::Lit(..) => unreachable!("a literal pattern is lowered to `if` before this pass (lower.rs)"),
                Pat::Or(_) | Pat::Nest { .. } => unreachable!("patlower.rs leaves flat patterns (lane 153)"),
                Pat::Wild => {}
                Pat::Bind(n) => {
                    let bty = if self.unresolved(&st0) { st0.clone() } else { st.clone() };
                    let place = self.local(bty.clone());
                    self.emit(format!("{} = {};", place, sp));
                    self.emit(format!("(void){};", place));
                    let r = self.retain_code(&bty, &place);
                    if !r.is_empty() {
                        self.emit(r);
                        self.own_rc(&place, &bty, false);
                    }
                    // The whole `Result` moves to the new name, which owns its Bytes payloads from now on.
                    if let Some(m) = &mask {
                        let c = self.clear_res(&sp, m);
                        self.emit(c);
                        self.own_res(&place, m);
                    }
                    if dyn_scrut {
                        let h = self.helper('Y', &bty)?;
                        self.emit(format!("{}(&{}, 0);", h, sp));
                        self.own_dyn(&place, &bty)?;
                    }
                    self.bind_resource(&place, &bty);
                    let c = self.unregister_res(&sp, &bty);
                    if !c.is_empty() {
                        self.emit(c);
                    }
                    if !tmp_scrut {
                        self.clear_node_serial(&sp);
                    }
                    self.fx.scopes.push((n.clone(), place, bty));
                }
                Pat::Variant { ty: _, name, binds } => {
                    // Each payload: its test-free source place and type.
                    let (tag, payload): (String, Vec<(String, Ty)>) = match kind.as_deref() {
                        Some("Result") => {
                            let (e, x) = match self.shallow(&st) {
                                Ty::Res(e, x) => (*e, *x),
                                other => return unsup(&format!("match on {:?}", other), arm.line),
                            };
                            let (e, x) = match self.shallow(&st0) {
                                Ty::Res(e0, x0) => (
                                    if self.unresolved(&e0) { *e0 } else { e },
                                    if self.unresolved(&x0) { *x0 } else { x },
                                ),
                                _ => (e, x),
                            };
                            if name == "Ok" {
                                ("0".to_string(), vec![(format!("{}.u.ok", sp), x)])
                            } else {
                                ("1".to_string(), vec![(format!("{}.u.err", sp), e)])
                            }
                        }
                        Some("Option") => {
                            // Lane 451 D1 (narrowed by its reversal trigger: the read is unzonked only when the payload is still a
                            // variable, so a resolved payload keeps its zonked type and the emitted C of every other program is unchanged).
                            let x = match self.shallow(&st) {
                                Ty::Opt(x) => *x,
                                other => return unsup(&format!("match on {:?}", other), arm.line),
                            };
                            let x = match self.shallow(&st0) {
                                Ty::Opt(x0) if self.unresolved(&x0) => *x0,
                                _ => x,
                            };
                            if name == "Some" {
                                let src = if late {
                                    self.ph_arg('N', st0.clone(), sp.clone())
                                } else if niche {
                                    sp.clone()
                                } else {
                                    format!("{}.some", sp)
                                };
                                ("1".to_string(), vec![(src, x)])
                            } else {
                                ("0".to_string(), Vec::new())
                            }
                        }
                        Some(en) if matches!(en, "OnceAcquire" | "PoolAcquire" | "SfOutcome") && !self.types.contains_key(en) => {
                            let args = match self.shallow(&st0) {
                                Ty::Syncx(_, a0) => a0
                                    .into_iter()
                                    .map(|a| if self.unresolved(&a) { a } else { self.zonk(&a).unwrap_or(a) })
                                    .collect(),
                                _ => match self.shallow(&st) {
                                    Ty::Syncx(_, a) => a,
                                    other => return unsup(&format!("match on {:?}", other), arm.line),
                                },
                            };
                            let variants = syncx_enum_variants_c(en, &args);
                            let vi = variants
                                .iter()
                                .position(|(vn, _)| vn == name)
                                .ok_or_else(|| format!("cgen: unsupported: variant `{}::{}` at line {}", en, name, arm.line))?;
                            let ptys = variants[vi].1.clone();
                            (
                                vi.to_string(),
                                ptys.into_iter()
                                    .enumerate()
                                    .map(|(j, t)| (format!("{}.u.v{}.a{}", sv, vi, j), t))
                                    .collect(),
                            )
                        }
                        Some(en) => {
                            let vi = match self.types.get(en) {
                                Some(i) if i.is_enum => match i.variants.iter().position(|(n, _)| n == name) {
                                    Some(vi) => vi,
                                    None => return unsup(&format!("variant `{}::{}`", en, name), arm.line),
                                },
                                _ => return unsup(&format!("enum `{}`", en), arm.line),
                            };
                            let ptys = self.types[en].variants[vi].1.clone();
                            (
                                vi.to_string(),
                                ptys.into_iter()
                                    .enumerate()
                                    .map(|(j, t)| (format!("{}.u.v{}.a{}", sv, vi, j), t))
                                    .collect(),
                            )
                        }
                        None => return unsup("match without a variant pattern", arm.line),
                    };
                    if late && kind.as_deref() == Some("Option") {
                        let c = self.ph_arg('M', st0.clone(), format!("{}\u{3}{}", sp, tag));
                        self.emit(format!("if ({}) goto {};", c, skip));
                    } else if niche {
                        // Some is a non-NULL pointer, None is NULL.
                        self.emit(format!("if ({} {} NULL) goto {};", sp, if tag == "1" { "==" } else { "!=" }, skip));
                    } else {
                        self.emit(format!("if ({}.tag != {}) goto {};", sv, tag, skip));
                    }
                    tested = true;
                    for (b, (src, pty)) in binds.iter().zip(payload) {
                        if b == "_" {
                            continue;
                        }
                        let place = self.local(pty.clone());
                        self.emit(format!("{} = {};", place, src));
                        self.emit(format!("(void){};", place));
                        if crate::patlower::inspection(b) {
                            // The enclosing match keeps the payload alive until the test ends.
                            self.fx.borrowed.insert(place.clone());
                            self.fx.scopes.push((b.clone(), place, pty));
                            continue;
                        }
                        // Lane 451 D2: a late Option/Result payload that owns a value is refused when the program is finished.
                        if matches!(kind.as_deref(), Some("Option" | "Result")) && matches!(self.shallow(&pty), Ty::Var(_)) {
                            let k = self.ph_arg('K', pty.clone(), arm.line.to_string());
                            self.emit(k);
                        }
                        let move_node_res = !tmp_scrut && self.is_node(&pty) && self.resource_of(&pty).is_some();
                        if !move_node_res {
                            let r = self.retain_code(&pty, &place);
                            if !r.is_empty() {
                                self.emit(r);
                                self.own_rc(&place, &pty, false);
                            }
                        } else {
                            self.own_rc(&place, &pty, false);
                        }
                        // A resource payload is the binding's from here: it is unwound with the frame (R-OWN-9), no longer
                        // through the scrutinee.
                        self.bind_resource(&place, &pty);
                        if self.resource_of(&pty).is_some() {
                            if self.is_node(&pty) {
                                if !tmp_scrut {
                                    self.emit(format!("{} = NULL;", src));
                                    self.clear_node_serial(&sp);
                                }
                            } else {
                                self.emit(format!("{}.f_rt_serial = 0;", src));
                            }
                        }
                        // A Bytes payload is owned by its binding (lane 010 step 3): the scrutinee's copy is cleared, so
                        // the arm frees it at its end and the remnant sweep after the match skips it.
                        if self.shallow(&pty) == Ty::Bytes {
                            self.emit(format!("{}.p = NULL;", src));
                            self.own_place(&place);
                        } else if matches!(self.shallow(&pty), Ty::Vec(_)) {
                            // A Vec payload (lane 121) is owned by its binding, as a Bytes payload is.
                            self.emit(format!("{}.data = NULL;", src));
                            self.own_vec(&place, &pty);
                        }
                        // A `unique dyn` binder takes the implementor out of the `dyn` (lane 129, B-653): a user arm binds
                        // it, and a dispatch arm hands it to a `unique self` method. A `borrow self` dispatch leaves it
                        // with the `dyn`, which frees it at its scope end.
                        if dyn_scrut && (!b.starts_with("dyn#") || self.dispatch_takes_unique(&arm.body)) {
                            let mut c = String::new();
                            self.owned_code(&pty, &src, false, &mut c)?;
                            self.emit(c);
                            // Lane 320 (D2) and lane 444 (D1, B-924): a record, unique enum, `Option` or `Result` payload that the match
                            // owns is the binder's from here (a Bytes or Vec payload is registered above): the scrutinee's copy was
                            // cleared just above, and the arm frees the binder by tag at its end unless it is moved on. A dispatch
                            // arm's binder (`dyn#`) goes to the method, which owns it.
                            if !b.starts_with("dyn#") {
                                self.own_binder(&place, &pty)?;
                            }
                        } else if self.is_node(&st) && self.is_rc(&pty) && self.dyn_owned(&pty) {
                            // Lane 509 (D1, fix round): a counted holder payload of a node variant is taken out as a Bytes payload is above:
                            // the node's copy of the buffers outside the nodes is emptied, and the binder owns them (frees them at the end of
                            // the arm unless it is moved on).
                            let mut c = String::new();
                            self.owned_code(&pty, &src, false, &mut c)?;
                            self.emit(c);
                            self.own_binder(&place, &pty)?;
                        }
                        self.fx.scopes.push((b.clone(), place, pty));
                    }
                }
            }
            let arm_owned = self.fx.owned.len();
            self.fx.read_tail = rd;
            self.fx.take_call_field = self.hand_call_field(tk, &arm.body);
            let (bv, bt) = self.expr_cs(&arm.body)?;
            self.forget_diverging_leaf(tk, &arm.body, &bt);
            // Lane 541: the arm's `PopEnv(k)` when it binds a name (k counts the binders that are not `_`, 1 for a whole-value
            // binder) and its `Jump` to the end (interp.rs `ExprKind::Match`).
            self.tk(1 + usize::from(arm_binds(&arm.pat)));
            let frees = self.fx.owned.split_off(arm_owned.min(self.fx.owned.len()));
            let (frees, kept) = self.split_kept(frees, &bt);
            if bt != Ty::Never {
                any_value = true;
                self.unify(&res, &bt, line)?;
                self.assign_rc(&rp, &bv, &bt);
                self.scrub_copy(&arm.body, &rp, &bt)?;
                for place in frees.iter().rev() {
                    self.emit(release(place));
                }
            }
            arm_kept.extend(kept);
            self.emit(format!("goto {};", end));
            self.fx.scopes.truncate(mark);
            if tested {
                self.emit(format!("{}: ;", skip));
            }
        }
        self.emit(format!("{}: ;", end));
        self.tk(1); // lane 541: the closing `PopEnv(1)` of the scrutinee's name
        // What no arm bound is still the temporary scrutinee's: free it now (a named scrutinee frees it at its scope end).
        let frees = self.fx.owned.split_off(owned_mark.min(self.fx.owned.len()));
        if !any_value {
            self.unify(&res, &Ty::Unit, line)?;
            return Ok((String::new(), Ty::Never));
        }
        for place in frees.iter().rev() {
            self.emit(release(place));
        }
        self.fx.owned.extend(arm_kept);
        Ok((rp, res))
    }

    fn var(&mut self, name: &str, line: usize) -> R<(String, Ty)> {
        self.var_rc(name, line, false)
    }

    /// A name read. A counted value is copied with a count of its own; with `mv` (a `unique` value in a move position) the
    /// name hands its count over and is emptied instead.
    fn var_rc(&mut self, name: &str, line: usize, mv: bool) -> R<(String, Ty)> {
        let granted = std::mem::take(&mut self.fx.cs_ok);
        if let Some((place, ty)) = self.lookup(name) {
            self.tk(1);
            let t = self.tmp(ty.clone());
            self.emit(format!("{} = {};", t, place));
            if self.maybe_rc(&ty) {
                if mv {
                    self.emit(format!("memset(&{p}, 0, sizeof {p});", p = place));
                } else {
                    let r = self.retain_code(&ty, &t);
                    self.emit(r);
                }
            } else {
                // Lane 350 (D2): a counted name read where the reader keeps the value anywhere (a field, a Vec, a send, a capture,
                // a tail-call argument) pins it: the holder is not counted, so the value must outlive every release. A granted read
                // is a borrow; one of a `var` is retained for the statement, which may assign the name.
                // Lane 564 (117.564, B-1944): a late-typed `var` (`fx.late_vars`) is retained for the statement for every counted kind
                // `cs_kind` names (`S`, `O<k>`, `R<a>,<b>`, `T<name>;`), not only `T` (lane 540). The slot holds no `cs:` entry (B-1530), so
                // without the retain a `var` argument whose callee overwrites the slot frees what the statement still reads. The retain is a
                // `cst:` temp released with the statement (`cs_reg_temp`); this supersedes the last sentence of the `Stmt::Var` arm's comment.
                if !granted {
                    self.cs_emit('p', &t, &ty);
                } else if (self.fx.cs_vars.contains(&place) || self.fx.late_vars.contains(&place)) && self.cs_kind(&ty).is_some() && !self.fx.pure {
                    if let Some(k) = self.cs_kind(&ty) {
                        let c = cs_code('r', &k, &t);
                        self.emit(c);
                        self.cs_reg_temp(&t, &ty);
                    }
                } else if self.fx.late_vars.contains(&place) && !self.fx.pure && self.unresolved(&ty) {
                    // Lane 589 (117.589 D1, B-2080): a read of a late slot made before the statement that fixes its type has no kind yet; the
                    // retain and the temporary's release are chosen at the end of the function (`cs_late_temp`, `resolve_late`).
                    self.cs_late_temp(&t, &ty);
                }
            }
            return Ok((t, ty));
        }
        if let Some((_, ty, _)) = self.statics.iter().find(|(n, _, _)| n == name).cloned() {
            self.tk(1);
            let t = self.tmp(ty.clone());
            let sn = self.static_cn(name).to_string();
            self.emit(format!("{} = g_{};", t, sn));
            return Ok((t, ty));
        }
        unsup(&format!("name `{}` used as a value", name), line)
    }

    /// `a && b` and `a || b` (R-OPS-2): the right operand's statements run only when the left one does not decide,
    /// so a panic on the right is not reached (the same shape as `if`).
    fn logical(&mut self, or: bool, lhs: &'a Expr, rhs: &'a Expr, line: usize) -> R<(String, Ty)> {
        let (a, at) = self.expr(lhs)?;
        self.unify(&at, &Ty::Bool, line)?;
        if at == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        self.tk(1);
        let t = self.tmp(Ty::Bool);
        self.emit(format!("{} = {};", t, a));
        self.emit(format!("if ({}{}) {{", if or { "!" } else { "" }, t));
        let (b, bt) = self.expr(rhs)?;
        self.unify(&bt, &Ty::Bool, line)?;
        if bt != Ty::Never {
            self.emit(format!("{} = {};", t, b));
        }
        self.emit("}".to_string());
        Ok((t, Ty::Bool))
    }

    /// Lane 591 (D1, B-2076): the release, right after `==` or `!=` read it, of the operand `e` (lowered to the place `p`, of type `t`)
    /// when the comparison alone holds it: the operands a `borrow` argument frees after its call (`call`), that is a block, `if` or
    /// `match` whose every tail is an owned value the construct made (`is_fresh_yield`: a field `expr_mv` took out of a node is one,
    /// and so is a `None` tail, a constructor call), an owned call result (not a borrow, not a slice), a struct or variant literal (not
    /// a lowered `dyn`), and a field handed on from a plain-record call result (`fresh_field_arg`). The release is lane 510's: the
    /// `res:<mask>` entry, else the 'Y' helper by tag. `None` for a name, a field read in place (a view), a borrow, a type that owns no
    /// buffer this way (a counted value's count is released by its own entry), a Bytes value (B-768's line frees its call result) and
    /// a literal whose payload owns no buffer (`None`, `Err(ConvertError::Short)`, a unit variant), so that comparison keeps its C.
    fn cmp_release(&mut self, e: &Expr, p: &str, t: &Ty) -> R<Option<String>> {
        if !is_temp_name(p) || self.shallow(t) == Ty::Bytes {
            return Ok(None);
        }
        let wraps = (matches!(e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. }) && self.is_fresh_yield(e)) || (matches!(e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::With { .. }) && self.fx.fresh_fields.contains(p)) || self.fresh_with_yield(e);
        let call = (self.owned_call(e) && !self.is_slice_call(e)) || self.fx.owned_try_ok.contains(p);
        let literal = self.fresh_literal(e) && !self.is_dyn_wrapper(t);
        if !(wraps || call || literal || self.fresh_field_arg(e, p)) {
            return Ok(None);
        }
        let empty = match (&e.kind, self.shallow(t)) {
            (ExprKind::Call { name, .. }, ty) if !self.fn_idx.contains_key(name.as_str()) => match (name.as_str(), ty) {
                ("None", _) => true,
                ("Some", Ty::Opt(x)) | ("Ok", Ty::Res(_, x)) | ("Err", Ty::Res(x, _)) => !self.owns_bytes(&x, &mut HashSet::new())?,
                _ => false,
            },
            (ExprKind::Variant { args, .. }, _) => args.is_empty(),
            _ => false,
        };
        if empty {
            return Ok(None);
        }
        if let Some(m) = self.res_mask(t) {
            return Ok(Some(release(&format!("res:{}:{}", m, p))));
        }
        if self.dyn_owned(t) {
            let h = self.helper('Y', t)?;
            return Ok(Some(format!("{}(&{}, 1);", h, p)));
        }
        Ok(None)
    }

    fn syncx_err_tag(&self, variant: &str) -> usize {
        self.types
            .get("SyncxErr")
            .and_then(|i| i.variants.iter().position(|(n, _)| n == variant))
            .unwrap_or(0)
    }

    fn ctx_err_tag(&self, variant: &str) -> usize {
        self.types
            .get("CtxErr")
            .and_then(|i| i.variants.iter().position(|(n, _)| n == variant))
            .unwrap_or(0)
    }

    fn ctx_cancel_handle_expr(&self, ctx_expr: &str) -> String {
        if self.types.get("Context").is_some_and(|i| i.fields.iter().any(|(f, _)| f == "cancel_tok")) {
            format!("({}).f_cancel_tok.f_handle", ctx_expr)
        } else {
            format!("({}).f_cancel_handle", ctx_expr)
        }
    }

    fn ctx_cancel_handle_offset(&mut self, ctx_c: &str) -> R<String> {
        if let Some(tok_ty) = self
            .types
            .get("Context")
            .and_then(|i| i.fields.iter().find(|(f, _)| f == "cancel_tok").map(|(_, t)| t.clone()))
        {
            let tok_c = self.cty(&tok_ty)?;
            Ok(format!("(offsetof({}, f_cancel_tok) + offsetof({}, f_handle))", ctx_c, tok_c))
        } else {
            Ok(format!("offsetof({}, f_cancel_handle)", ctx_c))
        }
    }

    fn syncx_res_ty(&self, ok: Ty) -> Ty {
        let err = if self.types.contains_key("SyncxErr") {
            Ty::Named("SyncxErr".to_string())
        } else {
            Ty::Unit
        };
        Ty::Res(Box::new(err), Box::new(ok))
    }

    fn select_expr(&mut self, arms: &'a [SelectArm], line: usize) -> R<(String, Ty)> {
        if arms.is_empty() {
            return unsup("empty `select`", line);
        }
        let has_default = arms.iter().any(|a| matches!(a.kind, SelectArmKind::Default));
        if !has_default {
            self.require_sm("select", line)?;
        }
        if arms.len() > 64 {
            return unsup("`select` with more than 64 arms", line);
        }

        enum ArmHdr {
            Recv { cslot: String, elem: Ty, recv_tmp: String, bind: Option<String> },
            Send { cslot: String, vp: String, win_clear: String, lose_release: String },
            CtxDone { ctx: String, err_tmp: String, bind: Option<String> },
            After { mp: String, dl_ns: Option<String> },
            Default,
        }

        let mut hdrs = Vec::with_capacity(arms.len());
        let mut default_idx = None;
        for (i, arm) in arms.iter().enumerate() {
            match &arm.kind {
                SelectArmKind::Recv { bind, chan } => {
                    let (cp, ct) = self.expr_ro(chan, false)?;
                    if ct == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    let elem = self.fresh();
                    self.unify(&ct, &Ty::Chan(Box::new(elem.clone())), arm.line)?;
                    self.facts.recvs.push((self.cur_fi, elem.clone()));
                    let cslot = self.local(Ty::Int(IntTy::Int));
                    self.emit(format!("{} = ({} - 1);", cslot, cp));
                    let recv_tmp = self.local(elem.clone());
                    hdrs.push(ArmHdr::Recv { cslot, elem, recv_tmp, bind: Some(bind.clone()) });
                }
                SelectArmKind::Send { chan, val } => {
                    let (cp, ct) = self.expr_ro(chan, false)?;
                    if ct == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    let send_mark = self.fx.owned.len();
                    let (vp, vt) = self.expr_cs(val)?;
                    if vt == Ty::Never {
                        self.fx.owned.truncate(send_mark);
                        return Ok((String::new(), Ty::Never));
                    }
                    let drained: Vec<String> = self.fx.owned.drain(send_mark..).collect();
                    let mut send_owned = Vec::new();
                    for e in drained {
                        if entry_place(&e) == vp {
                            send_owned.push(e);
                        } else {
                            self.emit(release(&e));
                        }
                    }
                    let elem = self.fresh();
                    self.unify(&ct, &Ty::Chan(Box::new(elem.clone())), arm.line)?;
                    self.unify(&vt, &elem, arm.line)?;
                    self.facts.sends.push((self.cur_fi, elem));
                    let mut win_clear = String::new();
                    let mut lose_release = String::new();
                    for e in send_owned.iter().rev() {
                        if !lose_release.is_empty() {
                            lose_release.push(' ');
                        }
                        lose_release.push_str(&release(e));
                    }
                    if let Some((e, clr)) = self.cancel_entry(&vp, &vt)? {
                        win_clear = clr;
                        if !send_owned.iter().any(|x| entry_place(x) == vp) {
                            self.fx.all_owned.push(e.clone());
                            if !lose_release.is_empty() {
                                lose_release.push(' ');
                            }
                            lose_release.push_str(&release(&e));
                        }
                    } else if self.maybe_rc(&vt) {
                        win_clear = format!("memset(&{vp}, 0, sizeof {vp});");
                        if !send_owned.iter().any(|x| entry_place(x) == vp) {
                            if self.is_rc(&vt) {
                                let l = self.ph('L', vt.clone());
                                self.fx.all_owned.push(format!("rct:{}:{}", l, vp));
                                if !lose_release.is_empty() {
                                    lose_release.push(' ');
                                }
                                lose_release.push_str(&format!("{l}(&{vp});"));
                            } else if let Some(k) = self.cs_kind(&vt) {
                                let e = format!("cst:{}:{}", k, vp);
                                self.fx.all_owned.push(e.clone());
                                if !lose_release.is_empty() {
                                    lose_release.push(' ');
                                }
                                lose_release.push_str(&release(&e));
                            } else if self.unresolved(&vt) {
                                let dm = format!("/*CSD{}*/", self.fx.late.len());
                                self.fx.late.push((dm.clone(), 'D', vp.clone(), vt.clone()));
                                self.fx.all_owned.push(format!("cst:{}:{}", dm, vp));
                                if !lose_release.is_empty() {
                                    lose_release.push(' ');
                                }
                                lose_release.push_str(&dm);
                            }
                        }
                    } else if self.has_chan(&vt) && !self.dyn_owned(&vt) {
                        win_clear = format!("memset(&{vp}, 0, sizeof {vp});");
                        if !send_owned.iter().any(|x| entry_place(x) == vp) {
                            if let Some(k) = self.cs_kind(&vt) {
                                let e = format!("cst:{}:{}", k, vp);
                                self.fx.all_owned.push(e.clone());
                                if !lose_release.is_empty() {
                                    lose_release.push(' ');
                                }
                                lose_release.push_str(&release(&e));
                            }
                        }
                    }
                    let cslot = self.local(Ty::Int(IntTy::Int));
                    self.emit(format!("{} = ({} - 1);", cslot, cp));
                    hdrs.push(ArmHdr::Send { cslot, vp, win_clear, lose_release });
                }
                SelectArmKind::CtxDone { bind, ctx } => {
                    let (cp, ct) = self.expr_ro(ctx, false)?;
                    if ct == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    let cty_ctx = Ty::Named("Context".to_string());
                    self.unify(&ct, &cty_ctx, arm.line)?;
                    let ety = if self.types.contains_key("CtxErr") {
                        Ty::Named("CtxErr".to_string())
                    } else {
                        Ty::Unit
                    };
                    let err_tmp = self.local(ety);
                    hdrs.push(ArmHdr::CtxDone { ctx: cp, err_tmp, bind: Some(bind.clone()) });
                }
                SelectArmKind::After(ms) => {
                    let (mp, mt) = self.expr(ms)?;
                    if mt == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    self.unify(&mt, &Ty::Int(IntTy::Int), arm.line)?;
                    let dl_ns = if !has_default {
                        let d = self.local(Ty::Int(IntTy::Int));
                        self.emit(format!("{d} = ({mp} <= 0) ? 0 : (rt_dl_clock_ns() + ({mp}) * INT64_C(1000000));"));
                        Some(d)
                    } else {
                        None
                    };
                    hdrs.push(ArmHdr::After { mp, dl_ns });
                }
                SelectArmKind::Default => {
                    default_idx = Some(i);
                    hdrs.push(ArmHdr::Default);
                }
            }
        }

        let win_v = self.local(Ty::Int(IntTy::Int));
        self.tk(1);

        if has_default {
            let def_i = default_idx.unwrap_or(0);
            let mask_v = self.local(Ty::Int(IntTy::UInt64));
            self.emit(format!("{} = 0;", mask_v));
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmHdr::Recv { cslot, .. } => {
                        self.emit(format!("if (rt_front_visible(rt_chans[{cslot}])) {mask_v} |= (UINT64_C(1) << {i});"));
                    }
                    ArmHdr::Send { cslot, .. } => {
                        self.emit(format!(
                            "if (rt_chans[{cslot}] == &rt_dead_chan || rt_chans[{cslot}]->policy != POL_BLOCK || rt_has_room({cslot})) {mask_v} |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmHdr::CtxDone { ctx, .. } => {
                        let ch = self.ctx_cancel_handle_expr(ctx);
                        self.emit(format!(
                            "if (({ch} > 0 && rt_cancel_is_fired({ch})) || (({ctx}).f_deadline_ns > 0 && rt_dl_clock_ns() >= ({ctx}).f_deadline_ns)) {mask_v} |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmHdr::After { mp, .. } => {
                        self.emit(format!("if (({mp}) <= 0) {mask_v} |= (UINT64_C(1) << {i});"));
                    }
                    ArmHdr::Default => {}
                }
            }
            self.emit(format!("if ({mask_v} != 0) {{ {win_v} = rt_sel_pick_ready({mask_v}); }} else {{ {win_v} = {def_i}; }}"));
        } else {
            let nodes_v = self.local(Ty::SelNodes(arms.len()));
            self.emit(format!("memset(&{nodes_v}, 0, sizeof {nodes_v});"));
            let k = self.new_state();
            self.emit(format!("R{}: ;", k));
            self.emit("rt_tasks[rt_cur]->sel_nodes = NULL; rt_tasks[rt_cur]->sel_n = 0; rt_tasks[rt_cur]->wait_deadline_ns = 0; rt_tasks[rt_cur]->sel_after_arm = -1; rt_tasks[rt_cur]->sel_ctx_arm = -1; rt_tasks[rt_cur]->sel_ctx_dl_ns = 0;".to_string());
            self.emit(format!(
                "for (int si_ = 0; si_ < {}; si_++) {{ rt_sel_node* sn_ = &{nodes_v}.a[si_]; if (sn_->list != NULL) {{ rt_sel_list* l_ = sn_->list; if (sn_->prev != NULL) sn_->prev->next = sn_->next; else l_->head = sn_->next; if (sn_->next != NULL) sn_->next->prev = sn_->prev; else l_->tail = sn_->prev; sn_->list = NULL; sn_->prev = NULL; sn_->next = NULL; }} }}",
                arms.len()
            ));
            self.emit(format!("{} = rt_tasks[rt_cur]->sel_winner; rt_tasks[rt_cur]->sel_winner = -1;", win_v));
            self.emit(format!("if ({win_v} >= 0) {{"));
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmHdr::Recv { cslot, .. } => {
                        self.emit(format!("    if ({win_v} == {i} && !rt_front_visible(rt_chans[{cslot}])) {win_v} = -1;"));
                    }
                    ArmHdr::Send { cslot, .. } => {
                        self.emit(format!(
                            "    if ({win_v} == {i} && rt_chans[{cslot}] != &rt_dead_chan && rt_chans[{cslot}]->policy == POL_BLOCK && !rt_has_room({cslot})) {win_v} = -1;"
                        ));
                    }
                    _ => {}
                }
            }
            self.emit("}".to_string());
            self.emit(format!("if ({win_v} < 0) {{"));
            self.emit("    uint64_t smask_ = 0;".to_string());
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmHdr::Recv { cslot, .. } => {
                        self.emit(format!("    if (rt_front_visible(rt_chans[{cslot}])) smask_ |= (UINT64_C(1) << {i});"));
                    }
                    ArmHdr::Send { cslot, .. } => {
                        self.emit(format!(
                            "    if (rt_chans[{cslot}] == &rt_dead_chan || rt_chans[{cslot}]->policy != POL_BLOCK || rt_has_room({cslot})) smask_ |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmHdr::CtxDone { ctx, .. } => {
                        let ch = self.ctx_cancel_handle_expr(ctx);
                        self.emit(format!(
                            "    if (({ch} > 0 && rt_cancel_is_fired({ch})) || (({ctx}).f_deadline_ns > 0 && rt_dl_clock_ns() >= ({ctx}).f_deadline_ns)) smask_ |= (UINT64_C(1) << {i});"
                        ));
                    }
                    ArmHdr::After { mp, dl_ns } => {
                        let dl = dl_ns.as_ref().unwrap();
                        self.emit(format!("    if (({mp}) <= 0 || rt_dl_clock_ns() >= {dl}) smask_ |= (UINT64_C(1) << {i});"));
                    }
                    ArmHdr::Default => {}
                }
            }
            self.emit(format!("    if (smask_ != 0) {{ {win_v} = rt_sel_pick_ready(smask_); }} else {{"));
            self.emit("        int64_t min_dl_ = 0;".to_string());
            for (i, h) in hdrs.iter().enumerate() {
                match h {
                    ArmHdr::Recv { cslot, .. } => {
                        self.emit(format!("        rt_sel_link_chan(rt_chans[{cslot}], 0, &{nodes_v}.a[{i}], rt_cur, {i});"));
                    }
                    ArmHdr::Send { cslot, .. } => {
                        self.emit(format!(
                            "        if (rt_chans[{cslot}] != &rt_dead_chan && rt_chans[{cslot}]->policy == POL_BLOCK) rt_sel_link_chan(rt_chans[{cslot}], 1, &{nodes_v}.a[{i}], rt_cur, {i});"
                        ));
                    }
                    ArmHdr::CtxDone { ctx, .. } => {
                        let ch = self.ctx_cancel_handle_expr(ctx);
                        self.emit(format!("        rt_tasks[rt_cur]->sel_ctx_arm = {i};"));
                        self.emit(format!("        rt_tasks[rt_cur]->sel_ctx_dl_ns = ({ctx}).f_deadline_ns;"));
                        self.emit(format!("        if ({ch} > 0) rt_cwait_attach(rt_cur, {ch});"));
                        self.emit(format!(
                            "        if (({ctx}).f_deadline_ns > 0 && (min_dl_ == 0 || ({ctx}).f_deadline_ns < min_dl_)) min_dl_ = ({ctx}).f_deadline_ns;"
                        ));
                    }
                    ArmHdr::After { mp, dl_ns } => {
                        let dl = dl_ns.as_ref().unwrap();
                        self.emit(format!(
                            "        if (({mp}) > 0) {{ if (min_dl_ == 0 || {dl} < min_dl_) min_dl_ = {dl}; rt_tasks[rt_cur]->sel_after_arm = {i}; }}"
                        ));
                    }
                    ArmHdr::Default => {}
                }
            }
            self.emit(format!("        rt_tasks[rt_cur]->sel_nodes = {nodes_v}.a; rt_tasks[rt_cur]->sel_n = {}; rt_tasks[rt_cur]->sel_winner = -1; rt_tasks[rt_cur]->cancel_woke = 0;", arms.len()));
            self.emit("        if (min_dl_ > 0) { rt_tasks[rt_cur]->wait_deadline_ns = min_dl_; rt_dl_heap_push(rt_cur); }".to_string());
            self.emit(format!("        rt_tasks[rt_cur]->status = ST_WSELECT; f->h.state = {k}; rt_dispatch(rt_cur); return RT_SUSP;"));
            self.emit("    }".to_string());
            self.emit("}".to_string());
        }

        let res = self.fresh();
        let rp = self.tmp(res.clone());
        self.emit(format!("memset(&{rp}, 0, sizeof {rp});"));
        let mut any_value = false;
        let canceled_tag = self.ctx_err_tag("Canceled");
        let expired_tag = self.ctx_err_tag("DeadlineExceeded");
        self.emit(format!("switch ({win_v}) {{"));
        for (i, (arm, h)) in arms.iter().zip(hdrs.iter()).enumerate() {
            self.emit(format!("    case {i}: {{"));
            let mark = self.fx.scopes.len();
            let owned_mark = self.fx.owned.len();
            match h {
                ArmHdr::Recv { cslot, elem, recv_tmp, bind } => {
                    self.emit(format!("        if (!rt_chan_try_recv({cslot}, &{recv_tmp})) rt_fail_s(\"select recv lost readiness\");"));
                    if let Some(b) = bind {
                        if b != "_" {
                            if self.is_rc(elem) {
                                self.own_rc(recv_tmp, elem, false);
                            } else if self.shallow(elem) == Ty::Bytes {
                                self.own_place(recv_tmp);
                            } else if matches!(self.shallow(elem), Ty::Vec(_)) {
                                self.own_vec(recv_tmp, elem);
                            } else if let Some(m) = self.res_mask(elem) {
                                self.own_res(recv_tmp, &m);
                            } else if self.dyn_owned(elem) {
                                self.own_dyn(recv_tmp, elem)?;
                            } else if let Some(k) = self.cs_kind(elem) {
                                self.fx.cs_places.insert(recv_tmp.clone());
                                self.own_place(&format!("cs:{}:{}", k, recv_tmp));
                            } else if self.unresolved(elem) {
                                self.fx.cs_places.insert(recv_tmp.clone());
                                self.cs_late_place(recv_tmp, elem);
                            } else if matches!(self.shallow(elem), Ty::Handle(_)) && !self.fx.handle_shared {
                                self.own_handle(recv_tmp);
                            }
                            self.fx.scopes.push((b.clone(), recv_tmp.clone(), elem.clone()));
                        } else if self.is_rc(elem) {
                            let l = self.ph('L', elem.clone());
                            self.emit(format!("        {l}(&{recv_tmp});"));
                        } else if self.shallow(elem) == Ty::Bytes {
                            self.emit(format!("        rt_bytes_free({recv_tmp}); {recv_tmp}.p = NULL; {recv_tmp}.n = 0;"));
                        } else if matches!(self.shallow(elem), Ty::Vec(_)) {
                            let ve = self.vec_entry(recv_tmp, elem);
                            self.emit(format!("        {}", release(&ve)));
                        } else if let Some(m) = self.res_mask(elem) {
                            self.emit(format!("        {}", release(&format!("res:{}:{}", m, recv_tmp))));
                        } else if self.dyn_owned(elem) {
                            let y = self.helper('Y', elem)?;
                            self.emit(format!("        {y}(&{recv_tmp}, 1);"));
                        } else if let Some(k) = self.cs_kind(elem) {
                            self.emit(format!("        {}", cs_code('d', &k, recv_tmp)));
                        } else if self.unresolved(elem) {
                            self.cs_emit_late_d(recv_tmp, elem);
                        } else if matches!(self.shallow(elem), Ty::Handle(_)) && !self.fx.handle_shared {
                            self.emit(format!("        if ({recv_tmp} != 0) {{ rt_detach({recv_tmp}); {recv_tmp} = 0; }}"));
                        }
                    }
                }
                ArmHdr::Send { cslot, vp, win_clear, lose_release: _ } => {
                    self.emit(format!("        (void)rt_chan_send({cslot}, &{vp});"));
                    if !win_clear.is_empty() {
                        self.emit(format!("        {win_clear}"));
                    }
                }
                ArmHdr::CtxDone { ctx, err_tmp, bind } => {
                    self.emit(format!("        memset(&{err_tmp}, 0, sizeof {err_tmp});"));
                    if self.types.contains_key("CtxErr") {
                        let ch = self.ctx_cancel_handle_expr(ctx);
                        self.emit(format!(
                            "        {err_tmp}.tag = ({ch} > 0 && (rt_cancel_is_fired({ch}) || rt_ctx_was_canceled() != 0)) ? {canceled_tag} : {expired_tag};"
                        ));
                    }
                    if let Some(b) = bind {
                        if b != "_" {
                            let ety = if self.types.contains_key("CtxErr") {
                                Ty::Named("CtxErr".to_string())
                            } else {
                                Ty::Unit
                            };
                            self.fx.scopes.push((b.clone(), err_tmp.clone(), ety));
                        }
                    }
                }
                ArmHdr::After { .. } | ArmHdr::Default => {}
            }
            for (j, oh) in hdrs.iter().enumerate() {
                if j == i {
                    continue;
                }
                if let ArmHdr::Send { lose_release, .. } = oh {
                    if !lose_release.is_empty() {
                        self.emit(format!("        {lose_release}"));
                    }
                }
            }
            let (bp, bt) = self.expr_cs(&arm.body)?;
            if bt != Ty::Never {
                self.unify(&res, &bt, arm.line)?;
                self.assign_rc(&rp, &bp, &res);
                any_value = true;
            }
            let frees = self.fx.owned.split_off(owned_mark);
            for place in frees.iter().rev() {
                if bt != Ty::Never {
                    self.emit(release(place));
                }
            }
            self.fx.scopes.truncate(mark);
            self.emit("        break;".to_string());
            self.emit("    }".to_string());
        }
        self.emit("    default: break;".to_string());
        self.emit("}".to_string());
        if !any_value {
            Ok((String::new(), Ty::Never))
        } else {
            Ok((rp, res))
        }
    }

    fn call_syncx_ctx_intrinsic(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        if name.starts_with("__syncx_") {
            self.ensure_syncx_rt();
        }
        let mut ev = Vec::with_capacity(args.len());
        for (idx, a) in args.iter().enumerate() {
            let consume = match (name, idx) {
                (
                    "__syncx_guard_release"
                    | "__syncx_oneshot_send"
                    | "__syncx_oneshot_abort"
                    | "__syncx_oneshot_close_rx"
                    | "__syncx_once_commit"
                    | "__syncx_once_abort"
                    | "__syncx_pool_commit"
                    | "__syncx_pool_abort"
                    | "__syncx_lease_return"
                    | "__syncx_lease_evict"
                    | "__syncx_sf_finish"
                    | "__syncx_eg_ok"
                    | "__syncx_eg_fail"
                    | "__syncx_vault_new"
                    | "__syncx_rcu_new",
                    0,
                )
                | (
                    "__syncx_vault_put"
                    | "__syncx_guard_make"
                    | "__syncx_guard_set"
                    | "__syncx_rcu_publish"
                    | "__syncx_oneshot_send"
                    | "__syncx_once_commit"
                    | "__syncx_bcast_send"
                    | "__syncx_pool_commit"
                    | "__syncx_sf_finish"
                    | "__syncx_eg_fail",
                    1,
                )
                | ("__syncx_sf_enter_int" | "__syncx_sf_enter_bytes", 2) => true,
                _ => false,
            };
            let (p, t) = if consume { self.expr_cs(a)? } else { self.expr_ro(a, false)? };
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            ev.push((p, t));
        }
        self.tk(1);
        match name {
            "__rt_ctx_clock_ns" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_dl_clock_ns();"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_ctx_cur_rf_num" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_tasks[rt_cur]->num;"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_ctx_was_canceled" => {
                let r = self.tmp(Ty::Bool);
                self.emit(format!("{r} = (rt_ctx_was_canceled() != 0 || rt_tasks[rt_cur]->cancelled != 0);"));
                Ok((r, Ty::Bool))
            }
            "__rt_ctx_cancel_new" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_cancel_new({});", ev[0].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_ctx_cancel_fire" => {
                self.emit(format!("rt_cancel_fire({});", ev[0].0));
                Ok(self.unit())
            }
            "__rt_ctx_cancel_is_fired" => {
                let r = self.tmp(Ty::Bool);
                self.emit(format!("{r} = (rt_cancel_is_fired({}) != 0);", ev[0].0));
                Ok((r, Ty::Bool))
            }
            "__rt_ctx_scope_enter" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_ctx_scope_enter({}, {});", ev[0].0, ev[1].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_ctx_scope_exit" => {
                self.emit(format!("rt_ctx_scope_exit({}, {});", ev[0].0, ev[1].0));
                Ok(self.unit())
            }
            "__rt_ctx_siphash" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_ctx_siphash({}, {}, {}, {});", ev[0].0, ev[1].0, ev[2].0, ev[3].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_install" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_drain_install({});", ev[0].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_state" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = (int64_t)rt_drain_phase;"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_sig" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = (int64_t)rt_drain_sig;"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_dl_ns" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_drain_dl_ns;"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_accept_tok" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_drain_accept_cancel;"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_inflight_tok" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_drain_inflight_cancel;"));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__rt_drain_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!(
                    "if (rt_drain_ev_chan < 0) rt_drain_ev_chan = rt_chan_new(64, 1, sizeof(int64_t), 0, NULL); {r} = rt_drain_ev_chan + 1;"
                ));
                Ok((r, rty))
            }
            "__rt_drain_trigger" => {
                self.emit(format!("rt_drain_trigger((int){});", ev[0].0));
                Ok(self.unit())
            }
            "__rt_drain_sim_schedule" => {
                self.emit(format!("rt_sim_schedule_signal((int){}, (uint64_t){});", ev[0].0, ev[1].0));
                Ok(self.unit())
            }
            "__syncx_vault_new" => {
                let vt = ev[0].1.clone();
                let vc = self.cty(&vt)?;
                let mty = Ty::Syncx("Mutex".to_string(), vec![vt]);
                let r = self.tmp(mty.clone());
                self.emit(format!("{r} = rt_syncx_vault_new(&{}, sizeof({vc}));", ev[0].0));
                Ok((r, mty))
            }
            "__syncx_vault_take" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let _vc = self.cty(&vt)?;
                let oty = Ty::Opt(Box::new(vt.clone()));
                let r = self.tmp(oty.clone());
                let got = self.tmp(vt);
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (rt_syncx_vault_take({}, &{got})) {{ {r}.tag = 1; {r}.some = {got}; }}",
                    ev[0].0
                ));
                Ok((r, oty))
            }
            "__syncx_vault_put" => {
                self.unify(&ev[0].1, &Ty::Syncx("Mutex".to_string(), vec![ev[1].1.clone()]), line)?;
                self.emit(format!("rt_syncx_vault_put({}, &{});", ev[0].0, ev[1].0));
                Ok(self.unit())
            }
            "__syncx_vault_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_vault_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_guard_make" => {
                self.unify(&ev[0].1, &Ty::Syncx("Mutex".to_string(), vec![ev[1].1.clone()]), line)?;
                let vt = ev[1].1.clone();
                let vc = self.cty(&vt)?;
                let gty = Ty::Syncx("MutexGuard".to_string(), vec![vt]);
                let r = self.tmp(gty.clone());
                self.emit(format!("{r} = rt_syncx_guard_make({}, &{}, sizeof({vc}));", ev[0].0, ev[1].0));
                Ok((r, gty))
            }
            "__syncx_guard_get" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let r = self.tmp(vt.clone());
                self.emit(format!("rt_syncx_guard_get({}, &{r});", ev[0].0));
                Ok((r, vt))
            }
            "__syncx_guard_set" => {
                self.unify(&ev[0].1, &Ty::Syncx("MutexGuard".to_string(), vec![ev[1].1.clone()]), line)?;
                self.emit(format!("rt_syncx_guard_set({}, &{});", ev[0].0, ev[1].0));
                Ok(self.unit())
            }
            "__syncx_guard_release" => {
                let rty = self.syncx_res_ty(Ty::Unit);
                let r = self.tmp(rty.clone());
                let etag = self.syncx_err_tag("AlreadyResolved");
                let set_err = if self.types.contains_key("SyncxErr") {
                    format!("{r}.u.err.tag = {etag};")
                } else {
                    String::new()
                };
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (!rt_syncx_guard_release(&{})) {{ {r}.tag = 1; {set_err} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_rcu_new" => {
                let vt = ev[0].1.clone();
                let vc = self.cty(&vt)?;
                let pty = Ty::Syncx("WatchPair".to_string(), vec![vt]);
                let r = self.tmp(pty.clone());
                self.emit(format!("{r} = rt_syncx_rcu_new(&{}, sizeof({vc}));", ev[0].0));
                Ok((r, pty))
            }
            "__syncx_rcu_load" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let r = self.tmp(vt.clone());
                self.emit(format!("rt_syncx_rcu_load({}, &{r});", ev[0].0));
                Ok((r, vt))
            }
            "__syncx_rcu_snap" => {
                let (is_rx, vt) = match self.shallow(&ev[0].1) {
                    Ty::Syncx(n, a) if !a.is_empty() => (n == "WatchRx", a[0].clone()),
                    _ => (false, self.fresh()),
                };
                let rty = Ty::Syncx("RwSnapshot".to_string(), vec![vt]);
                let r = self.tmp(rty.clone());
                let f = if is_rx { "rt_syncx_rcu_snap_rx" } else { "rt_syncx_rcu_snap" };
                self.emit(format!("{r} = {f}({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_rcu_sub" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let rty = Ty::Syncx("WatchRx".to_string(), vec![vt]);
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_rcu_sub({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_rcu_publish" => {
                self.unify(&ev[0].1, &Ty::Syncx("WatchTx".to_string(), vec![ev[1].1.clone()]), line)?;
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_syncx_rcu_publish({}, &{});", ev[0].0, ev[1].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__syncx_rcu_seq" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_syncx_rcu_seq({});", ev[0].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__syncx_rcu_seen_seq" => {
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_syncx_rcu_seen_seq({});", ev[0].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__syncx_rcu_mark_seen" => {
                self.emit(format!("rt_syncx_rcu_mark_seen({}, {});", ev[0].0, ev[1].0));
                Ok(self.unit())
            }
            "__syncx_rcu_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_rcu_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_oneshot_new" => {
                let pty = Ty::Syncx("OneshotPair".to_string(), vec![self.fresh()]);
                let r = self.tmp(pty.clone());
                self.emit(format!("{r} = rt_syncx_oneshot_new();"));
                Ok((r, pty))
            }
            "__syncx_oneshot_send" => {
                self.unify(&ev[0].1, &Ty::Syncx("OneshotTx".to_string(), vec![ev[1].1.clone()]), line)?;
                let vc = self.cty(&ev[1].1)?;
                let r = self.tmp(Ty::Bool);
                self.emit(format!("{r} = (rt_syncx_oneshot_send(&{}, &{}, sizeof({vc})) != 0);", ev[0].0, ev[1].0));
                Ok((r, Ty::Bool))
            }
            "__syncx_oneshot_abort" => {
                let r = self.tmp(Ty::Bool);
                self.emit(format!("{r} = (rt_syncx_oneshot_abort(&{}) != 0);", ev[0].0));
                Ok((r, Ty::Bool))
            }
            "__syncx_oneshot_try_recv" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let rty = self.syncx_res_ty(vt.clone());
                let r = self.tmp(rty.clone());
                let got = self.tmp(vt);
                let empty_tag = self.syncx_err_tag("Full");
                let closed_tag = self.syncx_err_tag("RecvClosed");
                let set_err = if self.types.contains_key("SyncxErr") {
                    format!("{r}.u.err.tag = (rc_ == 2) ? {closed_tag} : {empty_tag};")
                } else {
                    String::new()
                };
                self.emit(format!(
                    "{{ memset(&{r}, 0, sizeof {r}); int rc_ = rt_syncx_oneshot_try_recv({}, &{got}); if (rc_ == 0) {{ {r}.tag = 0; {r}.u.ok = {got}; }} else {{ {r}.tag = 1; {set_err} }} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_oneshot_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_oneshot_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_oneshot_close_rx" => {
                self.emit(format!("rt_syncx_oneshot_close_rx(&{});", ev[0].0));
                Ok(self.unit())
            }
            "__syncx_once_new" => {
                let cty = Ty::Syncx("OnceCell".to_string(), vec![self.fresh()]);
                let r = self.tmp(cty.clone());
                self.emit(format!("{r} = rt_syncx_once_new();"));
                Ok((r, cty))
            }
            "__syncx_once_get" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let oty = Ty::Opt(Box::new(vt.clone()));
                let r = self.tmp(oty.clone());
                let got = self.tmp(vt);
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (rt_syncx_once_get({}, &{got})) {{ {r}.tag = 1; {r}.some = {got}; }}",
                    ev[0].0
                ));
                Ok((r, oty))
            }
            "__syncx_once_start" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let aty = Ty::Syncx("OnceAcquire".to_string(), vec![vt.clone()]);
                let oty = Ty::Opt(Box::new(aty));
                let r = self.tmp(oty.clone());
                let got = self.tmp(vt);
                let tk = self.tmp(Ty::Syncx("OnceTicket".to_string(), Vec::new()));
                self.emit(format!(
                    "{{ memset(&{r}, 0, sizeof {r}); int rc_ = rt_syncx_once_start({}, &{got}, &{tk}); if (rc_ == 0) {{ {r}.tag = 1; {r}.some.tag = 0; {r}.some.u.v0.a0 = {got}; }} else if (rc_ == 1) {{ {r}.tag = 1; {r}.some.tag = 1; {r}.some.u.v1.a0 = {tk}; }} }}",
                    ev[0].0
                ));
                Ok((r, oty))
            }
            "__syncx_once_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_once_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_once_commit" => {
                self.unify(&ev[0].1, &Ty::Syncx("OnceTicket".to_string(), vec![ev[1].1.clone()]), line)?;
                let vc = self.cty(&ev[1].1)?;
                let rty = self.syncx_res_ty(Ty::Unit);
                let r = self.tmp(rty.clone());
                let etag = self.syncx_err_tag("AlreadyResolved");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (!rt_syncx_once_commit(&{}, &{}, sizeof({vc}))) {{ {r}.tag = 1; {set_err} }}",
                    ev[0].0, ev[1].0
                ));
                Ok((r, rty))
            }
            "__syncx_once_abort" => {
                let rty = self.syncx_res_ty(Ty::Unit);
                let r = self.tmp(rty.clone());
                let etag = self.syncx_err_tag("AlreadyResolved");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (!rt_syncx_once_abort(&{})) {{ {r}.tag = 1; {set_err} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_bcast_new" => {
                let pty = Ty::Syncx("BroadcastPair".to_string(), vec![self.fresh()]);
                let r = self.tmp(pty.clone());
                self.emit(format!("{r} = rt_syncx_bcast_new({});", ev[0].0));
                Ok((r, pty))
            }
            "__syncx_bcast_sub" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let rty = Ty::Syncx("BroadcastRx".to_string(), vec![vt]);
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_bcast_sub({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_bcast_send" => {
                self.unify(&ev[0].1, &Ty::Syncx("BroadcastTx".to_string(), vec![ev[1].1.clone()]), line)?;
                let vc = self.cty(&ev[1].1)?;
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{r} = rt_syncx_bcast_send({}, &{}, sizeof({vc}));", ev[0].0, ev[1].0));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "__syncx_bcast_close" => {
                self.emit(format!("rt_syncx_bcast_close({});", ev[0].0));
                Ok(self.unit())
            }
            "__syncx_bcast_try_recv" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let rty = self.syncx_res_ty(vt.clone());
                let r = self.tmp(rty.clone());
                let got = self.tmp(vt);
                let empty_tag = self.syncx_err_tag("Full");
                let closed_tag = self.syncx_err_tag("Closed");
                let lagged_tag = self.syncx_err_tag("Lagged");
                let (lag_err, other_err) = if self.types.contains_key("SyncxErr") {
                    (
                        format!("{r}.u.err.tag = {lagged_tag}; {r}.u.err.u.v{lagged_tag}.a0 = ms_;"),
                        format!("{r}.u.err.tag = (rc_ == 2) ? {closed_tag} : {empty_tag};"),
                    )
                } else {
                    (String::new(), String::new())
                };
                self.emit(format!(
                    "{{ memset(&{r}, 0, sizeof {r}); int64_t ms_ = 0; int rc_ = rt_syncx_bcast_try_recv({}, &{got}, &ms_); if (rc_ == 0) {{ {r}.tag = 0; {r}.u.ok = {got}; }} else if (rc_ == 3) {{ {r}.tag = 1; {lag_err} }} else {{ {r}.tag = 1; {other_err} }} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_bcast_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_bcast_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_pool_new" => {
                let pty = Ty::Syncx("Pool".to_string(), vec![self.fresh()]);
                let r = self.tmp(pty.clone());
                self.emit(format!("{r} = rt_syncx_pool_new({}, {}, {});", ev[0].0, ev[1].0, ev[2].0));
                Ok((r, pty))
            }
            "__syncx_pool_acquire" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let aty = Ty::Syncx("PoolAcquire".to_string(), vec![vt]);
                let rty = self.syncx_res_ty(aty.clone());
                let r = self.tmp(rty.clone());
                let ls = self.tmp(Ty::Syncx("Lease".to_string(), Vec::new()));
                let tk = self.tmp(Ty::Syncx("PoolInitTicket".to_string(), Vec::new()));
                let etag = self.syncx_err_tag("PoolExhausted");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                self.emit(format!(
                    "{{ memset(&{r}, 0, sizeof {r}); int rc_ = rt_syncx_pool_acquire({}, &{ls}, &{tk}); if (rc_ == 0) {{ {r}.tag = 0; {r}.u.ok.tag = 0; {r}.u.ok.u.v0.a0 = {ls}; }} else if (rc_ == 1) {{ {r}.tag = 0; {r}.u.ok.tag = 1; {r}.u.ok.u.v1.a0 = {tk}; }} else {{ {r}.tag = 1; {set_err} }} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_pool_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_pool_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_pool_commit" => {
                self.unify(&ev[0].1, &Ty::Syncx("PoolInitTicket".to_string(), vec![ev[1].1.clone()]), line)?;
                let vt = ev[1].1.clone();
                let vc = self.cty(&vt)?;
                let lty = Ty::Syncx("Lease".to_string(), vec![vt]);
                let rty = self.syncx_res_ty(lty.clone());
                let r = self.tmp(rty.clone());
                let ls = self.tmp(lty);
                let etag = self.syncx_err_tag("AlreadyResolved");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (rt_syncx_pool_commit(&{}, &{}, sizeof({vc}), &{ls})) {{ {r}.tag = 0; {r}.u.ok = {ls}; }} else {{ {r}.tag = 1; {set_err} }}",
                    ev[0].0, ev[1].0
                ));
                Ok((r, rty))
            }
            "__syncx_pool_abort" => {
                self.emit(format!("rt_syncx_pool_abort(&{});", ev[0].0));
                Ok(self.unit())
            }
            "__syncx_lease_get" => {
                let vt = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let r = self.tmp(vt.clone());
                self.emit(format!("rt_syncx_lease_get({}, &{r});", ev[0].0));
                Ok((r, vt))
            }
            "__syncx_lease_return" | "__syncx_lease_evict" => {
                let rty = self.syncx_res_ty(Ty::Unit);
                let r = self.tmp(rty.clone());
                let etag = self.syncx_err_tag("AlreadyResolved");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                let func = if name == "__syncx_lease_return" { "rt_syncx_lease_return" } else { "rt_syncx_lease_evict" };
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (!{func}(&{})) {{ {r}.tag = 1; {set_err} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_sf_new" => {
                let sty = Ty::Syncx("Singleflight".to_string(), vec![self.fresh(), self.fresh()]);
                let r = self.tmp(sty.clone());
                let mf = ev.first().map_or("65536", |p| p.0.as_str());
                self.emit(format!("{r} = rt_syncx_sf_new({mf});"));
                Ok((r, sty))
            }
            "__syncx_sf_enter_int" | "__syncx_sf_enter_bytes" => {
                let sf_args = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if a.len() == 2 => a,
                    _ => vec![self.fresh(), self.fresh()],
                };
                let oty = Ty::Syncx("SfOutcome".to_string(), sf_args.clone());
                self.unify(&ev[2].1, &Ty::Syncx("OneshotTx".to_string(), vec![oty]), line)?;
                let lty = Ty::Syncx("SfLeader".to_string(), sf_args);
                let rty = self.syncx_res_ty(lty.clone());
                let r = self.tmp(rty.clone());
                let ld = self.tmp(lty);
                let atag = self.syncx_err_tag("AlreadyResolved");
                let ftag = self.syncx_err_tag("Full");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = (rc_ == 2) ? {ftag} : {atag};") } else { String::new() };
                if name == "__syncx_sf_enter_int" {
                    self.emit(format!(
                        "{{ rt_bytes kb_ = {{0}}; memset(&{r}, 0, sizeof {r}); int rc_ = rt_syncx_sf_enter({}, 0, {}, kb_, &{}, &{ld}); if (rc_ == 0) {{ {r}.tag = 0; {r}.u.ok = {ld}; }} else {{ {r}.tag = 1; {set_err} }} }}",
                        ev[0].0, ev[1].0, ev[2].0
                    ));
                } else {
                    self.emit(format!(
                        "{{ memset(&{r}, 0, sizeof {r}); int rc_ = rt_syncx_sf_enter({}, 1, 0, {}, &{}, &{ld}); if (rc_ == 0) {{ {r}.tag = 0; {r}.u.ok = {ld}; }} else {{ {r}.tag = 1; {set_err} }} }}",
                        ev[0].0, ev[1].0, ev[2].0
                    ));
                }
                Ok((r, rty))
            }
            "__syncx_sf_finish" => {
                let sf_args = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if a.len() == 2 => a,
                    _ => vec![self.fresh(), self.fresh()],
                };
                self.unify(&ev[1].1, &Ty::Res(Box::new(sf_args[1].clone()), Box::new(sf_args[0].clone())), line)?;
                let oty = Ty::Syncx("SfOutcome".to_string(), sf_args);
                let oc = self.cty(&oty)?;
                let out_tmp = self.tmp(oty);
                let rty = self.syncx_res_ty(Ty::Int(IntTy::Int));
                let r = self.tmp(rty.clone());
                let etag = self.syncx_err_tag("AlreadyResolved");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                self.emit(format!(
                    "{{ memset(&{out_tmp}, 0, sizeof {out_tmp}); {out_tmp}.tag = 1; {out_tmp}.u.v1.a0 = {}; int64_t cnt_ = rt_syncx_sf_finish(&{}, &{out_tmp}, sizeof({oc}), offsetof({oc}, u.v1.a1)); memset(&{r}, 0, sizeof {r}); if (cnt_ >= 0) {{ {r}.tag = 0; {r}.u.ok = cnt_; }} else {{ {r}.tag = 1; {set_err} }} }}",
                    ev[1].0, ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_sf_forget_int" | "__syncx_sf_forget_bytes" => {
                let r = self.tmp(Ty::Bool);
                if name == "__syncx_sf_forget_int" {
                    self.emit(format!("{{ rt_bytes kb_ = {{0}}; {r} = (rt_syncx_sf_forget({}, 0, {}, kb_) != 0); }}", ev[0].0, ev[1].0));
                } else {
                    self.emit(format!("{r} = (rt_syncx_sf_forget({}, 1, 0, {}) != 0);", ev[0].0, ev[1].0));
                }
                Ok((r, Ty::Bool))
            }
            "__syncx_eg_new" => {
                let ctx_c = self.cty(&ev[0].1)?;
                let ch = self.ctx_cancel_handle_expr(&ev[0].0);
                let ch_off = self.ctx_cancel_handle_offset(&ctx_c)?;
                let ety = Ty::Syncx("ErrGroup".to_string(), vec![self.fresh()]);
                let r = self.tmp(ety.clone());
                self.emit(format!(
                    "{r} = rt_syncx_eg_new(&{}, sizeof({ctx_c}), {ch}, {ch_off}, {});",
                    ev[0].0, ev[1].0
                ));
                Ok((r, ety))
            }
            "__syncx_eg_ctx" => {
                let cty_ctx = Ty::Named("Context".to_string());
                let r = self.tmp(cty_ctx.clone());
                self.emit(format!("rt_syncx_eg_ctx({}, &{r});", ev[0].0));
                Ok((r, cty_ctx))
            }
            "__syncx_eg_checkout" => {
                let eargs = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a,
                    _ => vec![self.fresh()],
                };
                let wty = Ty::Syncx("EgWorker".to_string(), eargs);
                let rty = self.syncx_res_ty(wty.clone());
                let r = self.tmp(rty.clone());
                let wk = self.tmp(wty);
                let etag = self.syncx_err_tag("Full");
                let set_err = if self.types.contains_key("SyncxErr") { format!("{r}.u.err.tag = {etag};") } else { String::new() };
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (rt_syncx_eg_checkout({}, &{wk})) {{ {r}.tag = 0; {r}.u.ok = {wk}; }} else {{ {r}.tag = 1; {set_err} }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            "__syncx_eg_sem_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_eg_sem_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_eg_wait_chan" => {
                let rty = Ty::Chan(Box::new(Ty::Int(IntTy::Int)));
                let r = self.tmp(rty.clone());
                self.emit(format!("{r} = rt_syncx_eg_wait_chan({});", ev[0].0));
                Ok((r, rty))
            }
            "__syncx_eg_ok" => {
                self.emit(format!("rt_syncx_eg_ok(&{});", ev[0].0));
                Ok(self.unit())
            }
            "__syncx_eg_fail" => {
                self.unify(&ev[0].1, &Ty::Syncx("EgWorker".to_string(), vec![ev[1].1.clone()]), line)?;
                let ec = self.cty(&ev[1].1)?;
                self.emit(format!("rt_syncx_eg_fail(&{}, &{}, sizeof({ec}));", ev[0].0, ev[1].0));
                Ok(self.unit())
            }
            "__syncx_eg_wait" => {
                let et = match self.shallow(&ev[0].1) {
                    Ty::Syncx(_, a) if !a.is_empty() => a[0].clone(),
                    _ => self.fresh(),
                };
                let rty = Ty::Res(Box::new(et.clone()), Box::new(Ty::Unit));
                let r = self.tmp(rty.clone());
                let err_tmp = self.tmp(et);
                self.emit(format!(
                    "memset(&{r}, 0, sizeof {r}); if (rt_syncx_eg_wait({}, &{err_tmp})) {{ {r}.tag = 1; {r}.u.err = {err_tmp}; }}",
                    ev[0].0
                ));
                Ok((r, rty))
            }
            _ => unsup(&format!("unknown intrinsic `{}`", name), line),
        }
    }

    fn binary(&mut self, op: BinOp, w: IntTy, lhs: &'a Expr, rhs: &'a Expr, line: usize) -> R<(String, Ty)> {
        // B-2201: `==` and `!=` only read their operands (`expr_ro`), so a block, `if`, or `match` yielding an outer
        // node's owning field is a read position (`read_tail`) and must not take the field out of its outer owner.
        let rd = std::mem::take(&mut self.fx.read_tail);
        let ro_tail = matches!(op, BinOp::Eq | BinOp::NotEq);
        self.fx.read_tail = ro_tail.then(|| self.fx.scopes.len());
        let lhs_r = self.expr_ro(lhs, false);
        let (a, at) = match lhs_r {
            Ok(x) => x,
            Err(e) => {
                self.fx.read_tail = rd;
                return Err(e);
            }
        };
        if at == Ty::Never {
            self.fx.read_tail = rd;
            return Ok((String::new(), Ty::Never));
        }
        self.fx.read_tail = ro_tail.then(|| self.fx.scopes.len());
        let rhs_r = self.expr_ro(rhs, false);
        self.fx.read_tail = rd;
        let (b, bt) = rhs_r?;
        if bt == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        self.tk(1);
        let it = num_ty(w);
        match op {
            BinOp::Add if self.shallow(&at) == Ty::Str => {
                self.unify(&bt, &Ty::Str, line)?;
                let t = self.tmp(Ty::Str);
                self.emit(format!("{} = rt_str_cat({}, {});", t, a, b));
                Ok((t, Ty::Str))
            }
            // IEEE arithmetic: no overflow check, and a zero divisor gives `inf` or `NaN` (Float, interp.rs `binary`).
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div if w == IntTy::Float => {
                self.unify(&at, &it, line)?;
                self.unify(&bt, &it, line)?;
                let t = self.tmp(Ty::Float);
                let sym = match op {
                    BinOp::Add => "+",
                    BinOp::Sub => "-",
                    BinOp::Mul => "*",
                    _ => "/",
                };
                self.emit(format!("{} = {} {} {};", t, a, sym, b));
                Ok((t, Ty::Float))
            }
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                self.unify(&at, &it, line)?;
                self.unify(&bt, &it, line)?;
                let t = self.tmp(it.clone());
                let ct = c_int_type(w);
                // The exact result must lie in the type's range (DECISIONS.md 22.2). `__builtin_*_overflow` into a result
                // of the type's own width tests exactly that, for every width and sign, without 128-bit arithmetic
                // (lane 021, SQUEEZE_COMPILER C1). Division checks its two failures by hand: a zero divisor, and for
                // a signed type the one quotient out of range, `MIN / -1`.
                let signed = w.range().0 < 0;
                let div_guard = if signed {
                    format!("if ({b} == 0 || ({b} == -1 && {a} == {min})) rt_fail_s(\"division by zero or overflow\");", a = a, b = b, min = min_c(w))
                } else {
                    format!("if ({b} == 0) rt_fail_s(\"division by zero or overflow\");", b = b)
                };
                let code = match op {
                    BinOp::Add => format!(
                        "{{ {ct} r_; {chk} {t} = r_; }}",
                        chk = ovf_stmt(&format!("__builtin_add_overflow({a}, {b}, &r_)")),
                    ),
                    BinOp::Sub => format!(
                        "{{ {ct} r_; {chk} {t} = r_; }}",
                        chk = ovf_stmt(&format!("__builtin_sub_overflow({a}, {b}, &r_)")),
                    ),
                    BinOp::Mul => format!(
                        "{{ {ct} r_; {chk} {t} = r_; }}",
                        chk = ovf_stmt(&format!("__builtin_mul_overflow({a}, {b}, &r_)")),
                    ),
                    BinOp::Rem => format!("{{ {div_guard} {t} = ({ct})({a} % {b}); }}"),
                    _ => format!("{{ {div_guard} {t} = ({ct})({a} / {b}); }}"),
                };
                self.emit(code);
                Ok((t, it))
            }
            BinOp::Eq | BinOp::NotEq => {
                self.unify(&at, &bt, line)?;
                let f = self.ph('E', at.clone());
                let t = self.tmp(Ty::Bool);
                let neg = if op == BinOp::NotEq { "!" } else { "" };
                self.emit(format!("{} = {}{}({}, {});", t, neg, f, a, b));
                // B-768: an owned Bytes call result (a temporary nothing else names) is only read by the comparison, so
                // it is freed after it, as the call-argument and `str_from_bytes` paths free theirs (a slice is a copy).
                // Lane 925 (B-2285, B-2286): a field handed on (`fresh_fields`) or an owned `with` value is freed here too; `eq` has read
                // both operands by then, and `cmp_release` returns None for Bytes, so there is no second free. A lent `with` value is not
                // fresh (`fresh_with_yield`), so it stays unfreed.
                if self.shallow(&at) == Ty::Bytes {
                    for (e, p) in [(lhs, &a), (rhs, &b)] {
                        if (self.owned_call(e) && !self.is_slice_call(e) || matches!(e.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. }) && self.is_fresh_yield(e) || self.fx.fresh_fields.contains(p.as_str()) || self.fresh_with_yield(e) || self.fx.owned_try_ok.contains(p.as_str())) && is_temp_name(p) {
                            self.emit(format!("rt_bytes_free({});", p));
                        }
                    }
                }
                // Lane 591 (D1, B-2076): an `Option` or `Result` operand that the comparison alone holds is freed right after it, as a
                // `borrow` argument frees it after its call (`{ mkn(i).o } == None`: the payload the block took out of its node).
                for (e, p, pt) in [(lhs, &a, &at), (rhs, &b, &bt)] {
                    if let Some(c) = self.cmp_release(e, p, pt)? {
                        self.emit(c);
                    }
                }
                Ok((t, Ty::Bool))
            }
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                self.unify(&at, &it, line)?;
                self.unify(&bt, &it, line)?;
                let t = self.tmp(it.clone());
                let sym = match op {
                    BinOp::BitAnd => "&",
                    BinOp::BitOr => "|",
                    _ => "^",
                };
                // The operands are both in range of the type, so the result is too (both sign-extend).
                self.emit(format!("{} = ({})({} {} {});", t, c_int_type(w), a, sym, b));
                Ok((t, it))
            }
            BinOp::Shl | BinOp::Shr => {
                self.unify(&at, &it, line)?;
                if !matches!(self.shallow(&bt), Ty::Int(_)) {
                    self.unify(&bt, &Ty::Int(IntTy::Int), line)?;
                }
                let t = self.tmp(it.clone());
                let bits = w.bits();
                // The count is checked before the shift (R-OPS-4); `<<` shifts in unsigned 64-bit arithmetic, so the
                // bits that leave the width are dropped without undefined behaviour, and the count is below 64.
                let code = if op == BinOp::Shl {
                    format!(
                        "{{ int64_t c_ = (int64_t)({b}); if (c_ < 0 || c_ >= {bits}) rt_fail_s(\"shift out of range\"); {t} = ({ct})((uint64_t)({a}) << c_); }}",
                        a = a, b = b, bits = bits, t = t, ct = c_int_type(w)
                    )
                } else {
                    format!(
                        "{{ int64_t c_ = (int64_t)({b}); if (c_ < 0 || c_ >= {bits}) rt_fail_s(\"shift out of range\"); {t} = ({ct})({a} >> c_); }}",
                        a = a, b = b, bits = bits, t = t, ct = c_int_type(w)
                    )
                };
                self.emit(code);
                Ok((t, it))
            }
            BinOp::And | BinOp::Or => unsup("logical operator on the operand path", line),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                self.unify(&at, &it, line)?;
                self.unify(&bt, &it, line)?;
                let t = self.tmp(Ty::Bool);
                let cmp = match op {
                    BinOp::Lt => "<",
                    BinOp::Le => "<=",
                    BinOp::Gt => ">",
                    _ => ">=",
                };
                self.emit(format!("{} = {} {} {};", t, a, cmp, b));
                Ok((t, Ty::Bool))
            }
        }
    }

    /// Recover only the comparison chain built by lower_lit_match. Its hidden
    /// local contains the once-evaluated scrutinee. Jump to the arm bodies so
    /// a source `break` still targets its enclosing loop.
    fn integer_switch(&mut self, cond: &'a Expr, then: &'a Block, els: &'a Block, line: usize) -> R<Option<(String, Ty)>> {
        fn case(cond: &Expr) -> Option<(&str, i64)> {
            let ExprKind::Binary { op: BinOp::Eq, lhs, rhs, .. } = &cond.kind else { return None };
            let (ExprKind::Var(key), ExprKind::Int(n, _)) = (&lhs.kind, &rhs.kind) else { return None };
            key.starts_with("#lit").then_some((key, *n))
        }
        let Some((key, n)) = case(cond) else { return Ok(None) };
        let mut arms = vec![(Some(n), then)];
        let mut last = els;
        while last.stmts.is_empty() {
            let Some(ExprKind::If { cond, then, els: Some(next) }) = last.tail.as_deref().map(|e| &e.kind) else { break };
            let Some((k, v)) = case(cond) else { break };
            if k != key { break; }
            arms.push((Some(v), then));
            last = next;
        }
        if arms.len() < 3 { return Ok(None); }
        let Some((place, _)) = self.lookup(key) else { return Ok(None) };
        arms.push((None, last));
        let rd = std::mem::take(&mut self.fx.read_tail);
        let tk = std::mem::take(&mut self.fx.take_call_field);
        self.fx.counter += 1;
        let id = self.fx.counter;
        self.emit(format!("switch ({place}) {{"));
        for (i, (n, _)) in arms.iter().enumerate() {
            let label = n.map_or_else(|| "default".to_owned(), |n| format!("case {n}"));
            self.emit(format!("{label}: goto S{id}_{i};"));
        }
        self.emit("}".to_owned());
        let res = self.fresh();
        let rp = self.tmp(res.clone());
        let mark = self.fx.owned.len();
        let mut yields = false;
        let mut fresh = true;
        let mut field = false;
        for (i, (n, body)) in arms.into_iter().enumerate() {
            self.emit(format!("S{id}_{i}: ;"));
            // The interpreter pays Load, Push, Eq and JumpIfNot per test.
            self.tk(4 * (i + usize::from(n.is_some())));
            self.fx.read_tail = rd;
            self.fx.take_call_field = tk;
            let (value, ty) = self.block(body)?;
            self.unify(&res, &ty, line)?;
            if ty != Ty::Never {
                yields = true;
                let ff = self.fx.fresh_fields.contains(&value);
                fresh &= ff || self.fresh_block_yield(body, &[], true);
                field |= ff;
                self.assign_rc(&rp, &value, &ty);
                if let Some(t) = &body.tail {
                    self.scrub_copy(t, &rp, &ty)?;
                }
                if n.is_some() { self.tk(1); }
            }
            self.release_branch(mark);
            if ty != Ty::Never {
                self.emit(format!("goto S{id}_end;"));
            }
        }
        if !yields {
            self.unify(&res, &Ty::Unit, line)?;
            return Ok(Some((String::new(), Ty::Never)));
        }
        if fresh && field {
            self.fx.fresh_fields.insert(rp.clone());
        }
        self.emit(format!("S{id}_end: ;"));
        Ok(Some((rp, res)))
    }

    fn if_expr(&mut self, cond: &'a Expr, then: &'a Block, els: Option<&'a Block>, line: usize) -> R<(String, Ty)> {
        if let Some(last) = els {
            if let Some(result) = self.integer_switch(cond, then, last, line)? {
                return Ok(result);
            }
        }
        let rd = std::mem::take(&mut self.fx.read_tail);
        let tk = std::mem::take(&mut self.fx.take_call_field);
        // The temporaries of the condition live as long as its evaluation: they are released before the branches, so
        // a tail call in a branch finds nothing of the test still owned (lane 065 B1).
        let cmark = self.fx.owned.len();
        let (mut c, ct) = self.expr(cond)?;
        self.unify(&ct, &Ty::Bool, line)?;
        if ct == Ty::Never {
            self.fx.owned.truncate(cmark);
            return Ok((String::new(), Ty::Never));
        }
        if self.fx.owned.len() > cmark {
            let cb = self.tmp(Ty::Bool);
            self.emit(format!("{} = {};", cb, c));
            c = cb;
            let frees = self.fx.owned.split_off(cmark);
            for place in frees.iter().rev() {
                self.emit(release(place));
            }
        }
        self.tk(1);
        let res = self.fresh();
        let rp = self.tmp(res.clone());
        self.emit(format!("if ({}) {{", c));
        // Each branch owns only what it made: the value handed to `rp` took its own count, so the branch's temporary
        // is released inside the branch and never reaches a sibling (B1).
        let bmark = self.fx.owned.len();
        self.fx.read_tail = rd;
        self.fx.take_call_field = tk;
        let (tv, tt) = self.block(then)?;
        self.unify(&res, &tt, line)?;
        // Lane 902 (B-2002): the value is a field a branch handed on only when both branches hand one on (`fresh_fields`).
        // Lane 926 (B-2279 b): an arm also counts as fresh when it is a block that yields a fresh value (`None`, a block arm); the
        // merged value is fresh only when one arm is a fresh field, so an `if` of two calls keeps its C.
        let mut fresh = self.fx.fresh_fields.contains(&tv) || (tt != Ty::Never && self.fresh_block_yield(then, &[], true));
        let then_ff = self.fx.fresh_fields.contains(&tv);
        if tt != Ty::Never {
            self.assign_rc(&rp, &tv, &tt);
            if let Some(t) = &then.tail {
                self.scrub_copy(t, &rp, &tt)?;
            }
            self.tk(1);
        }
        self.release_branch(bmark);
        self.emit("} else {".to_string());
        let mut both_never = false;
        match els {
            Some(b) => {
                self.fx.read_tail = rd;
                self.fx.take_call_field = tk;
                let (ev, et) = self.block(b)?;
                self.unify(&res, &et, line)?;
                let else_ff = self.fx.fresh_fields.contains(&ev);
                fresh = fresh && (then_ff || else_ff) && (else_ff || (et != Ty::Never && self.fresh_block_yield(b, &[], true)));
                if et != Ty::Never {
                    self.assign_rc(&rp, &ev, &et);
                    if let Some(t) = &b.tail {
                        self.scrub_copy(t, &rp, &et)?;
                    }
                } else if tt == Ty::Never {
                    both_never = true;
                }
                self.release_branch(bmark);
            }
            None => {
                fresh = false;
                self.tk(1);
                self.unify(&res, &Ty::Unit, line)?;
                self.emit(format!("{} = 0;", rp));
            }
        }
        if fresh && tt != Ty::Never {
            self.fx.fresh_fields.insert(rp.clone());
        }
        self.emit("}".to_string());
        if both_never {
            self.unify(&res, &Ty::Unit, line)?;
            return Ok((String::new(), Ty::Never));
        }
        Ok((rp, res))
    }

    /// The counted temporaries a branch of an `if` registered are released at its end, inside the branch.
    fn release_branch(&mut self, mark: usize) {
        if self.fx.owned.len() <= mark {
            return;
        }
        let tail = self.fx.owned.split_off(mark);
        let (temps, keep): (Vec<String>, Vec<String>) = tail.into_iter().partition(|e| e.starts_with("rct:") || e.starts_with("cst:"));
        for e in temps.iter().rev() {
            let c = release(e);
            self.emit(c);
        }
        self.fx.owned.extend(keep);
    }

    /// `with x = e { b }` (R-OWN-12): `x` is a local, registered for unwinding in a state machine (R-OWN-9), that every exit of
    /// `b` closes while it still holds its resource (`f_rt_serial` not 0; a move or a `close()` sets it to 0): the end here,
    /// `break`, `continue` and `return` by `with_close`, `?` by `with_drops`. A close error leaves as a `?` written at the
    /// `with` does (`with_err`).
    fn with_block(&mut self, name: &'a str, value: &'a Expr, body: &'a Block, conv: &'a ConvSite, line: usize) -> R<(String, Ty)> {
        // Lane 486 (D1): the read position and the call-result flag a `let` or a block handed to this `with` belong to its block's tail, not
        // to the resource expression: taken here, handed to `block` below.
        let rd = std::mem::take(&mut self.fx.read_tail);
        let tk = std::mem::take(&mut self.fx.take_call_field);
        let (p, t) = self.expr_mv(value)?;
        if t == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        let res = match self.resource_of(&t) {
            Some(n) => n,
            None => return unsup("`with` of a value that is not a resource", line),
        };
        // Both state-machine and failing plain/wrapped `with` blocks release the resource slots they push (B-2298); unused marks are stripped by `drop_slot_marks`.
        let slot_mark = if self.fx.sm || self.plain_needs_clean(self.cur_fi) {
            let m = self.local(Ty::Int(IntTy::Int));
            self.emit(format!("{} = rt_slot_mark();", m));
            Some(m)
        } else {
            None
        };
        self.tk(1);
        let place = self.local(t.clone());
        self.emit(format!("{} = {};", place, p));
        self.emit(format!("(void){};", place));
        self.bind_resource(&place, &t);
        let mark = self.fx.scopes.len();
        self.fx.scopes.push((name.to_string(), place.clone(), t.clone()));
        let w = CWith { place, res, conv: conv.borrow().clone(), tries: self.fx.tries.len(), loops: self.fx.loops.len() };
        self.fx.withs.push(w);
        self.fx.read_tail = rd;
        self.fx.take_call_field = tk;
        let cf0 = (self.fx.call_field_leaves, self.fx.call_field_taken);
        let (mut bv, bt) = self.block(body)?;
        // Lane 486 (D1, Sonnet pass FINDING 1): a value whose every tail took a field out of a call result owns it (the binding or the
        // argument frees it later), so a close error, which leaves before that, frees it here.
        let leaves = self.fx.call_field_leaves - cf0.0;
        let took = tk && leaves > 0 && self.fx.call_field_taken - cf0.1 == leaves;
        if bt != Ty::Never {
            if bt != Ty::Unit {
                // The value is read before the close, which may leave instead.
                let v = self.tmp(bt.clone());
                self.emit(format!("{} = {};", v, bv));
                // Lane 585 (D1, B-1908): the copy takes over the registration of the body's counted temporary in the owned stack and in
                // the list a cancelled frame drops, so `expr` registers nothing more and the statement, the close-error exit and a
                // cancelled frame's drop release the one count once.
                if self.maybe_rc(&bt) {
                    let old = self.fx.owned.iter().rposition(|e| e.starts_with("rct:") && entry_place(e) == bv);
                    if let Some(i) = old {
                        let e = self.fx.owned[i].clone();
                        let ne = format!("{}{}", &e[..e.len() - bv.len()], v);
                        if let Some(j) = self.fx.all_owned.iter().rposition(|a| *a == e) {
                            self.fx.all_owned[j] = ne.clone();
                        }
                        self.fx.owned[i] = ne;
                    }
                }
                // Lane 902 (B-2002): a value the body handed on as a field of a call result (`fresh_fields`) is still that field after the copy.
                if self.fx.fresh_fields.contains(&bv) {
                    self.fx.fresh_fields.insert(v.clone());
                }
                bv = v;
            }
            // A close error drops the block's value; only an owned one is freed then. Lane 591 (D2, B-2076): so is a value whose every
            // tail is an owned value the block made, D1's wrapper operand of a comparison (a payload `expr_mv` took out of a node, a `None`
            // tail): nothing else frees it on that exit.
            // Lane 926 (B-2278): also a value handed on as a field (`fresh_fields`) and a value of a counted kind (its own count, which the
            // release on this exit frees: the exit never reaches the binding or the reader that would take the count).
            let owned = bt != Ty::Unit && (self.fresh_block(body) || took || self.fresh_block_yield(body, &[], true) || self.fx.fresh_fields.contains(&bv) || self.cs_kind(&bt).is_some());
            let k = self.fx.withs.len() - 1;
            // `with_close` drops a Bytes, `Result` or `unique dyn` value on a close error; a Vec taken out of a call result is held as an
            // owned place while the close runs, so the error's exit frees it, and handed on as before when the close succeeds.
            let held = (took && matches!(self.shallow(&bt), Ty::Vec(_))).then(|| self.vec_entry(&bv, &bt));
            if let Some(h) = &held {
                self.fx.owned.push(h.clone());
            }
            let r = self.with_close(k, None, owned.then_some((bv.as_str(), &bt)), owned, bt != Ty::Unit, line);
            if let Some(h) = &held {
                if let Some(i) = self.fx.owned.iter().rposition(|e| e == h) {
                    self.fx.owned.remove(i);
                }
            }
            r?;
        }
        self.fx.withs.pop();
        self.fx.scopes.truncate(mark);
        if let Some(m) = slot_mark {
            self.emit(format!("rt_slot_pop({});", m));
        }
        Ok((bv, bt))
    }

    /// The close of the resource of open `with` number `k`, if its place still holds it; `r` is the `Result[E, ()]` of the
    /// close, `Ok(())` when nothing was open.
    fn with_close_code(&mut self, k: usize, line: usize) -> R<(String, Ty)> {
        let w = self.fx.withs[k].clone();
        let ce = self.res_close_err_ty(&w.res, line)?;
        let rty = Ty::Res(Box::new(ce), Box::new(Ty::Unit));
        let r = self.tmp(rty.clone());
        self.emit(format!("memset(&{r}, 0, sizeof {r}); {r}.tag = 0;", r = r));
        let host = if HOST_RESOURCES.contains(&w.res.as_str()) {
            format!(" rt_host_close(({}).f_fd);", w.place)
        } else {
            self.handle_close_code(&w.res, &w.place)
        };
        let hooks = close_hook_code(&w.res, &r, &self.close_fail);
        if self.is_node(&Ty::Named(w.res.clone())) {
            self.emit(format!("if ({p} != NULL && (*{p}).f_rt_serial != 0) {{ (*{p}).f_rt_serial = 0;{h}{k} }}", p = w.place, h = host, k = hooks));
            self.clear_node_serial(&w.place);
        } else {
            self.emit(format!("if ({p}.f_rt_serial != 0) {{ {p}.f_rt_serial = 0;{h}{k} }}", p = w.place, h = host, k = hooks));
        }
        Ok((r, rty))
    }

    /// The close of open `with` number `k` at an exit of its block (R-OWN-12; interp.rs `WithClose`). When the close fails,
    /// unless `keep` (the test that a returned value is an `Err`) holds, the error is converted as `?` converts it and
    /// leaves as a `?` written at the `with` does; `ret` is a returned value that path drops. Emission goes on where the
    /// close gave `Ok`.
    /// `cs_ret` (lane 926, B-2278): the `with` block's own value (`with_block`) is released on the close-error exit when it is of a counted
    /// kind; the `return` inside a `with` (`cs_ret` false) keeps its C.
    fn with_close(&mut self, k: usize, keep: Option<&str>, ret: Option<(&str, &Ty)>, owned_ret: bool, cs_ret: bool, line: usize) -> R<()> {
        let (r, rty) = self.with_close_code(k, line)?;
        self.tk(1);
        match keep {
            Some(c) => self.emit(format!("if ({}.tag == 1 && !({})) {{", r, c)),
            None => self.emit(format!("if ({}.tag == 1) {{", r)),
        }
        if let Some((v, t)) = ret {
            if owned_ret {
                // The returned value is not returned on this path.
                if let Some(m) = self.res_mask(t) {
                    let c = release(&format!("res:{}:{}", m, v));
                    self.emit(c);
                } else if self.dyn_owned(t) {
                    // Lane 320 (D2): a `Result` whose payload is a unique record holding Bytes is freed by tag.
                    let h = self.helper('Y', t)?;
                    self.emit(format!("{}(&{}, 1);", h, v));
                } else if self.shallow(t) == Ty::Bytes {
                    self.emit(format!("rt_bytes_free({});", v));
                } else if matches!(self.shallow(t), Ty::Vec(_)) {
                    let e_vec = self.vec_entry(v, t);
                    self.emit(release(&e_vec));
                }
            }
            if cs_ret {
                if let Some(kd) = self.cs_kind(t) {
                    self.emit(cs_code('d', &kd, v));
                }
            }
        }
        self.with_err(k, &r, &rty, line)?;
        self.emit("}".to_string());
        Ok(())
    }

    /// The close error in `r` (of type `rty`) of open `with` number `k` leaves as a `?` written at that `with` does: converted
    /// by its `convert`, to the `try` block around it or out of the function, closing on the way the `with` blocks outside it
    /// that the same exit leaves (their results dropped).
    fn with_err(&mut self, k: usize, r: &str, rty: &Ty, line: usize) -> R<()> {
        let w = self.fx.withs[k].clone();
        let e1 = match rty {
            Ty::Res(e, _) => (**e).clone(),
            _ => return unsup("a `with` close result that is not a Result", line),
        };
        let ev = self.tmp(e1.clone());
        self.emit(format!("{} = {}.u.err;", ev, r));
        let outer = w.tries.checked_sub(1).map(|i| self.fx.tries[i].clone());
        let target = match &outer {
            Some((_, vty, _, _, _)) => vty.clone(),
            None => self.fx.ret.clone(),
        };
        let ee = self.fresh();
        let ex = self.fresh();
        self.unify(&target, &Ty::Res(Box::new(ee.clone()), Box::new(ex)), line)?;
        let errv = match w.conv {
            Some(cname) => {
                let fi = self.fn_index(&cname, line)?;
                self.tk(1);
                let (cp, cty) = self.call_user(fi, vec![(ev.clone(), e1.clone())], Vec::new(), line)?;
                self.unify(&cty, &ee, line)?;
                cp
            }
            None => {
                self.unify(&e1, &ee, line)?;
                ev
            }
        };
        let rv = self.tmp(target.clone());
        self.emit(format!("memset(&{rv}, 0, sizeof {rv});", rv = rv));
        self.emit(format!("{rv}.tag = 1; {rv}.u.err = {errv};", rv = rv, errv = errv));
        self.tk(1);
        self.with_drops(w.tries, k, line)?;
        match outer {
            Some((rp, _, label, mark, owned_mark)) => {
                self.assign_rc(&rp, &rv, &target);
                for place in self.fx.owned[owned_mark..].to_vec().iter().rev() {
                    self.emit(release(place));
                }
                if let Some(m) = mark {
                    self.emit(format!("rt_slot_pop({});", m));
                }
                self.emit(format!("goto {};", label));
                self.fx.used_labels.insert(label);
            }
            None => {
                let rty = self.fx.ret.clone();
                let rv = self.free_for_return(rv, &rty, false);
                let code = self.ret_sm(&rv);
                self.emit(code);
            }
        }
        Ok(())
    }

    /// The `with` blocks below number `to` that were opened inside the innermost `tries` `try` blocks' region (their `tries`
    /// count is `tries`) close their open resources, innermost first, and drop the results: an exit that carries an error
    /// leaves them (R-OWN-12). No operation is counted: the AST engine does this inside `EarlyErr` and `WithErr`.
    fn with_drops(&mut self, tries: usize, to: usize, line: usize) -> R<()> {
        for k in (0..to).rev() {
            if self.fx.withs[k].tries == tries {
                let (r, _) = self.with_close_code(k, line)?;
                self.emit(format!("(void){};", r));
            }
        }
        Ok(())
    }

    /// A `break` or `continue` leaves the `with` blocks opened inside its loop, innermost first (R-OWN-12).
    fn loop_with_closes(&mut self, line: usize) -> R<()> {
        let depth = self.fx.loops.len();
        for k in (0..self.fx.withs.len()).rev() {
            if self.fx.withs[k].loops != depth {
                break;
            }
            self.with_close(k, None, None, false, false, line)?;
        }
        Ok(())
    }

    fn try_block(&mut self, b: &'a Block) -> R<(String, Ty)> {
        let e = self.fresh();
        let x = self.fresh();
        let v = Ty::Res(Box::new(e), Box::new(x));
        self.tk(1);
        let rp = self.tmp(v.clone());
        self.fx.counter += 1;
        let label = format!("T{}", self.fx.counter);
        let mark = if self.fx.sm || self.plain_needs_clean(self.cur_fi) {
            let m = self.local(Ty::Int(IntTy::Int));
            self.emit(format!("{} = rt_slot_mark();", m));
            Some(m)
        } else {
            None
        };
        let owned_mark = self.fx.owned.len();
        self.fx.tries.push((rp.clone(), v.clone(), label.clone(), mark, owned_mark));
        let (bv, bt) = self.block(b)?;
        self.fx.tries.pop();
        self.unify(&v, &bt, 0)?;
        if bt != Ty::Never {
            self.tk(1);
            self.assign_rc(&rp, &bv, &bt);
        } else if !self.fx.used_labels.contains(&label) {
            self.unify(&v, &Ty::Res(Box::new(Ty::Unit), Box::new(Ty::Unit)), 0)?;
            return Ok((String::new(), Ty::Never));
        }
        if self.fx.used_labels.contains(&label) {
            self.emit(format!("{}: ;", label));
        }
        Ok((rp, v))
    }

    fn try_expr(&mut self, inner: &'a Expr, site: &'a ConvSite, line: usize) -> R<(String, Ty)> {
        let (ip, it) = self.expr_mv(inner)?;
        if it == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        // Lane 926 (B-2280): record the move of an owned name (`r?`), for `owned_tail_temp` and `moved_try_name` (the same test as
        // `moved_try_name` made on the name: owned, never shared, lent or borrowed).
        if let ExprKind::Var(n) = &inner.kind {
            if self.yields_owned(inner) && self.lookup(n).map_or(false, |(pl, _)| !self.fx.shared.contains_key(&pl) && !self.fx.lent.contains(&pl) && !self.fx.borrowed.contains(&pl)) {
                self.fx.moved_try_reads.insert(crate::tailcall::key(inner));
            }
        }
        let e1 = self.fresh();
        let t1 = self.fresh();
        self.unify(&it, &Ty::Res(Box::new(e1.clone()), Box::new(t1.clone())), line)?;
        self.tk(1);
        // B-1529: an operand that made its value (a call) is released with the statement (or on the `try {}` exit); when no
        // conversion function runs, the Err payload copied into `ev` is retained so `rv` owns a count of its own (no pin).
        if self.cs_kind(&it).is_some() && self.cs_owned_kind(inner) {
            self.cs_reg_temp(&ip, &it);
        }
        let conv = site.borrow().clone();
        let outer = self.fx.tries.last().cloned();
        let target = match &outer {
            Some((_, vty, _, _, _)) => vty.clone(),
            None => self.fx.ret.clone(),
        };
        let ee = self.fresh();
        let ex = self.fresh();
        self.unify(&target, &Ty::Res(Box::new(ee.clone()), Box::new(ex)), line)?;
        let ev = self.tmp(e1.clone());
        self.emit(format!("if ({}.tag == 1) {{", ip));
        self.emit(format!("{} = {}.u.err;", ev, ip));
        let errv = match conv {
            Some(cname) => {
                let fi = self.fn_index(&cname, line)?;
                self.tk(1);
                let (cp, cty) = self.call_user(fi, vec![(ev.clone(), e1.clone())], Vec::new(), line)?;
                self.unify(&cty, &ee, line)?;
                cp
            }
            None => {
                self.unify(&e1, &ee, line)?;
                self.cs_emit('r', &ev, &e1);
                ev
            }
        };
        let rv = self.tmp(target.clone());
        self.emit(format!("memset(&{rv}, 0, sizeof {rv});", rv = rv));
        self.emit(format!("{rv}.tag = 1; {rv}.u.err = {errv};", rv = rv, errv = errv));
        self.tk(1);
        // The `with` blocks this `?` leaves close their open resources; the results are dropped (R-OWN-12).
        let (tries, top) = (self.fx.tries.len(), self.fx.withs.len());
        self.with_drops(tries, top, line)?;
        match outer {
            Some((rp, _, label, mark, owned_mark)) => {
                self.assign_rc(&rp, &rv, &target);
                // The bindings the try block owns are freed on this path too (its block end is skipped).
                for place in self.fx.owned[owned_mark..].to_vec().iter().rev() {
                    self.emit(release(place));
                }
                if let Some(m) = mark {
                    self.emit(format!("rt_slot_pop({});", m));
                }
                self.emit(format!("goto {};", label));
                self.fx.used_labels.insert(label);
            }
            None => {
                let rty = self.fx.ret.clone();
                let rv = self.free_for_return(rv, &rty, false);
                let code = self.ret_sm(&rv);
                self.emit(code);
            }
        }
        self.emit("}".to_string());
        let t = self.tmp(t1.clone());
        self.emit(format!("{} = {}.u.ok;", t, ip));
        let r = self.retain_code(&t1, &t);
        if !r.is_empty() {
            self.emit(r);
        }
        // B-1889: if `inner` yielded an owned `Result` (not a borrow and not a counted `Str`-only `cs_kind`),
        // its extracted `Ok` payload `t` is owned by the consumer of `inner?`.
        if self.cs_kind(&it).is_none() && !self.is_rc(&t1) && !self.is_borrow_expr(inner) {
            let ok_owned = match &inner.kind {
                ExprKind::Call { .. } | ExprKind::TryBlock(_) => true,
                ExprKind::Method { .. } => self.is_join(inner),
                ExprKind::Var(n) => self.lookup(n).map_or(false, |(pl, _)| {
                    !self.fx.borrowed.contains(&pl) && !self.fx.lent.contains(&pl) && !self.fx.shared.contains_key(&pl)
                }),
                ExprKind::Field { .. } => {
                    self.fx.taken_reads.contains(&crate::tailcall::key(inner)) || self.fx.fresh_fields.contains(&ip)
                }
                ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } => {
                    self.is_fresh_yield(inner) || self.fx.fresh_fields.contains(&ip)
                }
                _ => false,
            };
            if ok_owned {
                self.fx.owned_try_ok.insert(t.clone());
            }
        }
        Ok((t, t1))
    }

    /// `T.new_in(a, f: e, ...)` (R-REG-1): a copy built like a literal. A `Cell` field that is not given starts
    /// empty (R-REG-5); every other field is given (the checker, E1401).
    /// `arena a budget N { ... }` (R-REG-1, R-REG-6): a runtime arena object, whose Bytes buffers are freed when the
    /// block exits on any path. It is on the owned stack as `arena:` entries, so `return`, `break` and the block end
    /// release it as they release Bytes (see `release`).
    fn arena_block(&mut self, name: &'a str, budget: Option<&'a Expr>, block: &'a Block, line: usize) -> R<(String, Ty)> {
        // Lane 486 (D1, B-1749): the read position and the call-result flag a `let` or a block handed to this arena belong to its block's
        // tail, not to the budget: taken here and handed to `block` below, so a tail that is a field of a node outside the arena is read in
        // place (`expr_mv`) and a call-result field is taken out of the call result (`field`), as for a block.
        let rd = std::mem::take(&mut self.fx.read_tail);
        let tk = std::mem::take(&mut self.fx.take_call_field);
        let (cap, budgeted) = match budget {
            Some(e) => {
                let (p, t) = self.expr(e)?;
                self.unify(&t, &Ty::Int(IntTy::Int), line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                (p, 1)
            }
            None => ("0".to_string(), 0),
        };
        self.tk(1);
        let at = Ty::Int(IntTy::Int);
        let place = self.local(at.clone());
        let ps = self.site("arena", line, "");
        self.at(ps);
        self.emit(format!("{} = rt_arena_new({}, {});", place, budgeted, cap));
        self.at_end(ps);
        self.emit(format!("(void){};", place));
        self.tk(1);
        let mark = self.fx.scopes.len();
        self.fx.scopes.push((name.to_string(), place.clone(), at));
        let tag = format!("arena:{}", place);
        self.fx.owned.push(tag.clone());
        self.fx.read_tail = rd;
        self.fx.take_call_field = tk;
        let r = self.block(block);
        if self.fx.sm || self.fns[self.cur_fi].unwinder || self.plain_needs_clean(self.cur_fi) {
            self.fx.all_owned.push(tag.clone());
        }
        if let Some(i) = self.fx.owned.iter().rposition(|e| *e == tag) {
            self.fx.owned.remove(i);
        }
        self.fx.scopes.truncate(mark);
        let mut r = r?;
        self.tk(1);
        if r.1 != Ty::Never {
            if r.1 != Ty::Unit {
                let t = self.tmp(r.1.clone());
                self.assign_rc(&t, &r.0, &r.1);
                // Lane 925 (B-2287): a field handed on (`fresh_fields`) stays a fresh field after the copy; the callee allocated it with
                // malloc, not in the arena, so the reader's free is the only one.
                if self.fx.fresh_fields.contains(&r.0) {
                    self.fx.fresh_fields.insert(t.clone());
                }
                r.0 = t;
            }
            self.emit(if self.fx.sm || self.plain_needs_clean(self.cur_fi) { release(&tag) } else { format!("rt_arena_free({});", place) });
        }
        Ok(r)
    }

    fn new_in(&mut self, name: &'a str, region: &'a str, fields: &'a [(String, Expr)], line: usize) -> R<(String, Ty)> {
        if self.group.contains(name) {
            return unsup(&format!("allocation of the recursive type `{}` in an arena", name), line);
        }
        let decl: Vec<(String, Ty)> = match self.types.get(name) {
            Some(i) if !i.is_enum => i.fields.clone(),
            _ => return unsup(&format!("allocation of `{}` in an arena", name), line),
        };
        // Each value is (field, C expression, the inner type when the field is a `Cell`). A `Cell` field takes a value of
        // its inner type, stored set as the `set` method does (B-805); a `Cell` that holds a counted type is refused there
        // too.
        let mut vals: Vec<(String, String, Option<Ty>)> = Vec::new();
        // Lane 583 (D2, B-2022): a counted plain record (lane 540) holds one count per `Str` part, as `struct_lit` does (`expr_cs`: a
        // name or a field is retained, a producer moves in), and `cs_owned_kind` says its value is owned; a `Cell` field keeps `expr_mv`
        // and lane 445's box. Any other record reads its values as before.
        let counted = !self.types.get(name).is_some_and(|i| i.resource);
        for (f, e) in fields {
            let cell = decl.iter().any(|(d, ft)| d == f && matches!(self.shallow(ft), Ty::Cell(_)));
            let (p, t) = if counted && !cell { self.expr_cs(e)? } else { self.expr_mv(e)? };
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            let ft = match decl.iter().find(|(d, _)| d == f) {
                Some((_, ft)) => ft.clone(),
                None => return unsup(&format!("field `{}` of `{}`", f, name), line),
            };
            let inner = match self.shallow(&ft) {
                Ty::Cell(x) => {
                    let x = *x;
                    self.unify(&t, &x, line)?;
                    if self.is_rc(&x) {
                        return unsup("a Cell that holds a recursive type", line);
                    }
                    Some(x)
                }
                _ => {
                    self.unify(&t, &ft, line)?;
                    None
                }
            };
            vals.push((f.clone(), p, inner));
        }
        // R-REG-6: charge the arena the struct's size: the fixed part, and each direct Str or Bytes field's length.
        let (arena, _) = match self.lookup(region) {
            Some(x) => x,
            None => return unsup(&format!("arena `{}`", region), line),
        };
        let plan = self.plans.get(name).cloned().unwrap_or(crate::layout::Plan { fixed: crate::layout::HEADER, texts: Vec::new() });
        let mut raw = format!("{}ULL", plan.fixed);
        for f in &plan.texts {
            let len = match vals.iter().find(|(g, _, _)| g == f) {
                Some((_, p, _)) => format!("(uint64_t)({}).n", p),
                None => "0".to_string(),
            };
            raw.push_str(&format!(" + {}ULL + {}", crate::layout::TEXT_HEADER, len));
        }
        self.tk(3); // lane 541: `MkRecord`, the `Load` of the arena and `ArenaCharge` (interp.rs `ExprKind::NewIn`)
        self.emit(format!("rt_arena_charge({}, {});", arena, raw));
        let rty = Ty::Named(name.to_string());
        let t = self.tmp(rty.clone());
        self.emit(format!("memset(&{t}, 0, sizeof {t});", t = t));
        for (f, p, inner) in &vals {
            if inner.is_none() {
                self.emit(format!("{t}.f_{f} = {p};", t = t, f = f, p = p));
                // Lane 582 (B-2020): the record holds its own count of each counted field, as a heap record from `struct_lit`
                // does; the value's temporary keeps its own, so the two releases at the statement end each pay one count.
                let ft = decl.iter().find(|(d, _)| d == f).expect("checked above").1.clone();
                let r = self.retain_code(&ft, p);
                if !r.is_empty() {
                    self.emit(r);
                }
            }
        }
        // Lane 445 (B-831): the box of every `Cell` field is made here, linked into the arena's block list so that `rt_arena_free`
        // frees it with the arena, and it carries the arena for the boxes the `set` method makes later. A cell that is given no
        // value is an empty box (`set` 0). The charge above already counts the box (layout.rs: REF + payload), so none is added.
        for (f, ft) in &decl {
            let x = match self.shallow(ft) {
                Ty::Cell(x) if !self.is_rc(&x) => *x,
                _ => continue,
            };
            let ct = self.cty(&x)?;
            self.uses_cell = true;
            // The same store as the `set` method (`set` arm of the method calls): a fresh box, then `set = 1`.
            let given = vals.iter().find(|(g, _, _)| g == f).map(|(_, p, _)| p.clone());
            let ps = self.site("box", line, "");
            self.at(ps);
            let (store, drop_fn) = match &given {
                Some(p) => (format!(" *p_ = {p}; {t}.f_{f}.set = 1;", p = p, t = t, f = f), self.cell_drop_fn(&x)?),
                None => (String::new(), "NULL".to_string()),
            };
            self.emit(format!(
                "{{ {ct}* p_ = ({ct}*)rt_cell_box_in({arena}, sizeof({ct}), {df});{store} {t}.f_{f}.v = p_; }}",
                arena = arena,
                ct = ct,
                store = store,
                df = drop_fn,
                t = t,
                f = f
            ));
            self.at_end(ps);
        }
        Ok((t, rty))
    }

    /// `decode[T](raw)` (R-DER-7): the field parser of `T` (a generated function, `dec`), applied to the text.
    fn decode(&mut self, target: &'a Type, arg: &'a Expr, line: usize) -> R<(String, Ty)> {
        let (ap, at) = self.expr(arg)?;
        self.unify(&at, &Ty::Str, line)?;
        if at == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        self.tk(1);
        let tn = target.name.clone();
        let info_fields = match self.types.get(&tn) {
            Some(i) if !i.is_enum => i.fields.clone(),
            _ => return unsup(&format!("decode of `{}`", tn), line),
        };
        for (f, ft) in &info_fields {
            match ft {
                Ty::Int(_) | Ty::Bool | Ty::Str => {}
                // A Float field reads the R-FLT-6 number text through rt_float_text, which is in the Float runtime text.
                Ty::Float => self.uses_float = true,
                _ => return unsup(&format!("decode of field `{}` of type {:?}", f, ft), line),
            }
        }
        let rty = Ty::Res(Box::new(Ty::Named("DecodeError".to_string())), Box::new(Ty::Named(tn.clone())));
        let r = self.tmp(rty.clone());
        let f = self.helper('D', &Ty::Named(tn))?;
        self.emit(format!("{} = {}({});", r, f, ap));
        Ok((r, rty))
    }

    /// The place of a field path from a variable (`o.a.b`), as `Stmt::Assign` writes it.
    fn field_place(&mut self, recv: &'a Expr, line: usize) -> R<(String, Ty)> {
        let mut path = Vec::new();
        let mut cur = recv;
        loop {
            match &cur.kind {
                ExprKind::Field { base, name } => {
                    path.push(name.clone());
                    cur = base;
                }
                ExprKind::Var(v) => {
                    path.reverse();
                    let (place, bty) = match self.lookup(v) {
                        Some(x) => x,
                        None => return unsup(&format!("assignment to `{}`", v), line),
                    };
                    let mut lhs = place;
                    let mut ty = bty;
                    for f in &path {
                        let sn = match self.shallow(&ty) {
                            Ty::Named(n) => n,
                            _ => return unsup("field of a value that is not a struct", line),
                        };
                        ty = self.field_ty(&sn, f, line)?;
                        lhs = format!("{}.f_{}", lhs, f);
                    }
                    return Ok((lhs, ty));
                }
                _ => return unsup("a cell that is not a field of a variable", line),
            }
        }
    }

    fn struct_lit(&mut self, name: &'a str, fields: &'a [(String, Expr)], line: usize) -> R<(String, Ty)> {
        let decl: Vec<(String, Ty)> = match self.types.get(name) {
            Some(i) if !i.is_enum => i.fields.clone(),
            _ => return unsup(&format!("struct literal of `{}`", name), line),
        };
        if fields.len() != decl.len() || decl.iter().any(|(d, _)| !fields.iter().any(|(f, _)| f == d)) {
            return unsup(&format!("struct literal of `{}` that does not give each field once", name), line);
        }
        let mut vals = Vec::new();
        // Lane 540 (D3 (a)): a counted plain record keeps one count per `Str` part (`expr_cs`: a name or a field is retained, a producer
        // moves in); any other record reads its values as before, so a `Str` that reaches it is pinned.
        let counted = !self.types.get(name).is_some_and(|i| i.resource);
        for (f, e) in fields {
            let (p, t) = if counted { self.expr_cs(e)? } else { self.expr_mv(e)? };
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            let ft = decl.iter().find(|(d, _)| d == f).expect("checked above").1.clone();
            self.unify(&t, &ft, line)?;
            vals.push((f.clone(), p));
        }
        self.tk(1);
        let rty = Ty::Named(name.to_string());
        let resource = self.types.get(name).map_or(false, |i| i.resource);
        let t = self.tmp(rty.clone());
        let node = self.is_node(&rty);
        if node {
            let cn = self.type_cn(name).to_string();
            self.emit(format!("{t} = (S_{cn}*)rt_node_new(sizeof(S_{cn}), &rtd_S_{cn});", t = t, cn = cn));
        } else {
            self.emit(format!("memset(&{t}, 0, sizeof {t});", t = t));
        }
        let tv = self.dv(&rty, &t);
        for (f, p) in &vals {
            self.emit(format!("{tv}.f_{f} = {p};", tv = tv, f = f, p = p));
            let ft = decl.iter().find(|(d, _)| d == f).expect("checked above").1.clone();
            let r = self.retain_code(&ft, p);
            if !r.is_empty() {
                self.emit(r);
            }
        }
        // A resource gets the next serial when it is built (interp.rs MkRecord).
        if resource {
            self.emit(format!("{tv}.f_rt_serial = ++rt_serial_ctr;", tv = tv));
        }
        Ok((t, rty))
    }

    fn variant(&mut self, ty: &'a str, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        if matches!(ty, "OnceAcquire" | "PoolAcquire" | "SfOutcome") && !self.types.contains_key(ty) {
            let targs: Vec<Ty> = if ty == "SfOutcome" { vec![self.fresh(), self.fresh()] } else { vec![self.fresh()] };
            let variants = syncx_enum_variants_c(ty, &targs);
            let vi = variants
                .iter()
                .position(|(n, _)| n == name)
                .ok_or_else(|| format!("cgen: unsupported: variant `{}::{}` at line {}", ty, name, line))?;
            let ptys = variants[vi].1.clone();
            if ptys.len() != args.len() {
                return unsup(&format!("variant `{}::{}` with {} payload values", ty, name, args.len()), line);
            }
            let mut vals = Vec::new();
            for (a, pt) in args.iter().zip(ptys.iter()) {
                let (p, t) = self.expr_cs(a)?;
                self.unify(&t, pt, line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                vals.push(p);
            }
            self.tk(1);
            let rty = Ty::Syncx(ty.to_string(), targs);
            let t = self.tmp(rty.clone());
            self.emit(format!("memset(&{t}, 0, sizeof {t});"));
            self.emit(format!("{t}.tag = {vi};"));
            for (j, p) in vals.iter().enumerate() {
                self.emit(format!("{t}.u.v{vi}.a{j} = {p};"));
                let r = self.retain_code(&ptys[j], p);
                if !r.is_empty() {
                    self.emit(r);
                }
            }
            return Ok((t, rty));
        }
        let (vi, ptys) = match self.types.get(ty) {
            Some(i) if i.is_enum => match i.variants.iter().position(|(n, _)| n == name) {
                Some(vi) => (vi, i.variants[vi].1.clone()),
                None => return unsup(&format!("variant `{}::{}`", ty, name), line),
            },
            _ => return unsup(&format!("enum `{}`", ty), line),
        };
        if ptys.len() != args.len() {
            return unsup(&format!("variant `{}::{}` with {} payload values", ty, name, args.len()), line);
        }
        let mut vals = Vec::new();
        // Lane 540 (D3 (a)): as `struct_lit`, a counted plain enum holds one count per `Str` part of the variant.
        let counted = !self.types.get(ty).is_some_and(|i| i.resource);
        for (a, pt) in args.iter().zip(ptys.iter()) {
            let (p, t) = if counted { self.expr_cs(a)? } else { self.expr_mv(a)? };
            self.unify(&t, pt, line)?;
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            vals.push(p);
        }
        self.tk(1);
        let rty = Ty::Named(ty.to_string());
        let t = self.tmp(rty.clone());
        if self.borrowed_ports.contains_key(ty) {
            let cn = self.type_cn(ty);
            self.emit(format!("{t}.data = (void*)&{}; {t}.vt = &cm_vt_{cn}_{vi};", vals[0]));
            return Ok((t, rty));
        }
        if self.is_node(&rty) {
            let cn = self.type_cn(ty).to_string();
            // A nullary variant of a node type is a static immortal node: no allocation (L2).
            if ptys.is_empty() {
                self.emit(format!("{t} = &rtn_S_{cn}_{vi};", t = t, cn = cn, vi = vi));
                return Ok((t, rty));
            }
            self.emit(format!("{t} = (S_{cn}*)rt_node_new(sizeof(S_{cn}), &rtd_S_{cn});", t = t, cn = cn));
        } else {
            self.emit(format!("memset(&{t}, 0, sizeof {t});", t = t));
        }
        let tv = self.dv(&rty, &t);
        self.emit(format!("{}.tag = {};", tv, vi));
        for (j, p) in vals.iter().enumerate() {
            self.emit(format!("{tv}.u.v{vi}.a{j} = {p};", tv = tv, vi = vi, j = j, p = p));
            let r = self.retain_code(&ptys[j], p);
            if !r.is_empty() {
                self.emit(r);
            }
        }
        Ok((t, rty))
    }

    /// Lane 923 (B-1854, B-2277, B-2284, B-2283, B-1973): splits the entries a scope would release into the ones released now and the call-result field owners a value of type
    /// `t` leaving the scope may borrow (kept for the enclosing level, which releases them at its own end and on every jump).
    fn split_kept(&self, frees: Vec<String>, t: &Ty) -> (Vec<String>, Vec<String>) {
        let st = self.shallow(t);
        if (self.fx.call_owners.is_empty() && self.fx.borrow_temps.is_empty()) || matches!(st, Ty::Unit | Ty::Never | Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Str) {
            return (frees, Vec::new());
        }
        frees.into_iter().partition(|e| !self.fx.call_owners.contains(entry_place(e)) && !self.fx.borrow_temps.contains(e))
    }

    /// Lane 471 (D1): a `let` that took its value out of a call result (`let t = mkn(i).buf;`) owns it and frees it at the end of its scope
    /// (`own_place` and its kin, already pushed for `place`), and is also recorded as a name bound to a borrow: the checker types the binding
    /// a borrow (a copy `let b = t;` is allowed, `var t` is E0111), so a later `let b = t`, a call argument or a block tail reads it as a lent
    /// name, `expr_mv` empties nothing and `b` shares the buffer and frees nothing. The scope-end free comes from `fx.owned` and does not
    /// consult `borrowed`, so the one free stays.
    fn share_call_field(&mut self, call_owner: bool, place: &str) {
        if call_owner {
            self.fx.borrowed.insert(place.to_string());
            self.fx.lent.insert(place.to_string());
            self.fx.call_owners.insert(place.to_string());
        }
    }

    fn field(&mut self, e: &'a Expr, base: &'a Expr, name: &'a str, line: usize) -> R<(String, Ty)> {
        let take = std::mem::take(&mut self.fx.take_call_field);
        // Lane 540 (D3 (c)): a field read looks at its base; the base is a granted read (a borrow), so `len(d.a)` and `g.a.s` do not pin
        // every counted part of a plain record. The field it yields is a borrow of one of them (pinned by `expr` where nobody keeps it).
        let (bp, bt) = self.expr_ro(base, false)?;
        if bt == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        self.tk(1);
        let sn = match self.shallow(&bt) {
            Ty::Named(n) => n,
            _ => return unsup("field access on a value whose type is not known yet", line),
        };
        let ft = self.field_ty(&sn, name, line)?;
        let t = self.tmp(ft.clone());
        let bv = self.dv(&bt, &bp);
        self.emit(format!("{} = {}.f_{};", t, bv, name));
        // Lane 471 (D4, FINDING 5): a `let` of a field of a counted node call result that holds a counted node AND owns a buffer of its own
        // (`NW.w: W { b: Bytes, n: Option[N] }`) moves it out of the node: the copy takes the node's count (no retain here, the binding
        // retains its own) and the field in the node temporary is emptied below, so neither the temporary's glue nor the count frees the
        // buffer a second time. A field that is a node, or an `Option` of one, keeps its count and its own release.
        let counted_tmp = self.counted_call_temp(base, &bp) || self.owned_tail_temp(base, &bp) || self.owned_try_name_temp(base, &bp);
        let move_out = take && counted_tmp && self.is_rc(&ft) && !self.is_ptr(&ft) && self.owns_bytes_outside_nodes(&ft, &mut HashSet::new())?;
        // Lane 902 (B-2002, fix round 2): a record that holds a node and owns a buffer outside it, read through a block, `if`, `match` or
        // `with` (no `let` takes it), is handed on as `move_out` hands it on to a `let`: the count moves with the copy (no retain) and the
        // temporary's field is emptied below, so the consumer (`free_other_fields`) releases the node and frees the buffer once.
        // Lane 924 (B-2247, B-2282): `hand_on` in `field` moves a field read's count with no retain: sound only while the checker refuses the
        // keepers of a field read (E0104, E0106, E0110, E0111); tests/own_contract_a2b2.rs pins those refusals. Re-run leak_901 to leak_903
        // before relaxing one (B-2247, B-2282).
        // Lane 926 (B-2279 a): a base place in `fresh_fields` (a chain base `mkhh(i).h`) hands its field on as a counted temporary does.
        let hand_on = !take && (counted_tmp || self.fx.fresh_fields.contains(&bp)) && !self.is_node(&bt) && self.dyn_owned(&bt) && self.is_rc(&ft) && !self.is_ptr(&ft) && self.owns_bytes_outside_nodes(&ft, &mut HashSet::new())?;
        if !move_out && !hand_on {
            let r = self.retain_code(&ft, &t);
            if !r.is_empty() {
                self.emit(r);
            }
        }
        // B-546: a call result that nothing else names is owned by this read. The field read hands its own field on
        // (its consumer frees it, as for any value), so the other owned fields are freed here, after the copy.
        // Lane 471 (D2): the C lvalue, inside the counted root temporary, of the value record this read copies: `rct_tmp.f_inner` for the first
        // field, `rct_tmp.f_inner.f_deeper` for a field of that copy. A field that is itself counted (a node) is shared by count and has no path.
        let path = if counted_tmp {
            Some(format!("{}.f_{}", bv, name))
        } else {
            self.fx.field_paths.get(&bp).map(|root| format!("{}.f_{}", root, name))
        };
        // Lane 579 (D2): the take-out count before this read, to tell below whether the read took the field out.
        let taken = self.fx.call_field_taken;
        // Lane 925 (B-2265): the Block/If/Match alternative skips a block whose temporary is an owned `with` value (`owned`), as
        // `fresh_call_owner` does; no change of generated C today, the pins are in leak_903.rs (h01 to h07).
        if self.fresh_call_owner(base, &bp) || self.fx.fresh_fields.contains(&bp) || (matches!(base.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. }) && is_temp_name(&bp) && !self.is_rc(&bt) && !counted_tmp && !self.fx.owned.iter().any(|e| entry_place(e) == bp) && self.is_fresh_yield(base)) {
            // Lane 902 (B-2002, fix round 2): a holder that holds a node is released by its count (`rcl` at the statement end), so the
            // consumer frees only the buffers outside the nodes (`drop_code` would walk into the node).
            if self.is_rc(&bt) {
                self.free_other_fields_outside_nodes(&sn, &bv, name, line)?;
            } else {
                self.free_other_fields(&sn, &bv, name, line)?;
            }
            if take {
                self.fx.call_field_taken += 1;
            }
            if !self.is_rc(&ft) {
                self.fx.fresh_fields.insert(t.clone());
                if self.cs_kind(&ft).is_some() {
                    self.cs_reg_temp(&t, &ft);
                }
            } else if hand_on {
                // Lane 926 (B-2279 a): a field read of a chain base (`mkhh(i).h.w`) hands the node count on with the copy: the base copy's
                // field is emptied here, so its count release frees the rest and the moved copy's reader frees the buffer once.
                self.take_out_memset(&format!("{}.f_{}", bv, name));
                self.fx.fresh_fields.insert(t.clone());
            }
        } else if let Some(path) = path {
            // Lane 902 (B-2002): the holder temporary of a counted call result owns buffers outside its nodes besides the field read; its
            // release (`rcl`) frees only the nodes, so the other fields are freed here, after the copy (as `free_other_fields` does for
            // a call result that nothing counts).
            let holder_tmp = counted_tmp && !self.is_node(&bt) && self.dyn_owned(&bt);
            if holder_tmp {
                self.free_other_fields_outside_nodes(&sn, &bv, name, line)?;
                // A read that no `let` takes out (a block, `if` or `match` value, a `discard`, an operand) hands the field on as a call result
                // that nothing counts does: it leaves the temporary and its consumer frees it (`fresh_fields`).
                if !take && ((!self.is_rc(&ft) && (self.owns_bytes(&ft, &mut HashSet::new())? || self.dyn_owned(&ft))) || hand_on) {
                    self.take_out_memset(&path);
                    self.fx.fresh_fields.insert(t.clone());
                }
            }
            if take && (move_out || (!self.is_rc(&ft) && (self.owns_bytes(&ft, &mut HashSet::new())? || self.dyn_owned(&ft)))) {
                // Lane 464 (D2): a `let` of a field of a counted node call result owns the field (R-OWN-11 take-out, as `expr_mv` does for a
                // node field): the node keeps an empty field, so the release of the temporary at the statement end frees what is left.
                // Lane 471 (D2): for a chain of fields the path names the field inside the root temporary, not inside the copy.
                self.take_out_memset(&path);
                self.fx.call_field_taken += 1;
                // Lane 903 (B-2092): the take-out is a read that made an owned value (`fresh_value_in`, Field arm).
                self.fx.taken_reads.insert(crate::tailcall::key(e));
            }
            // Lane 495 (D1, lane 471 FINDING 7): a `let` of a field of node type read off a call result (`let t = mknn(i).inn;`) holds a
            // count of the node of its own and takes nothing out of the call result, but the checker types the binding a borrow: a copy
            // `let b = t;` is allowed and `t` is read again. The read is recorded, and the `Stmt::Let` arm records the binding in
            // `fx.shared` (`shared_origin`): a copy of it retains the node instead of emptying the place, and it stays an owner otherwise.
            if take && !move_out && self.is_node(&ft) {
                self.fx.shared_fields.insert(crate::tailcall::key(e));
            }
            // Lane 471 (fix round, validator NOTE 2): a field that is a counted node is reached through its pointer, which names the same
            // object as the root's field (a node that owns a buffer is unique, so only the root temporary holds it): the path of a field of
            // it is the pointer's. A record that holds a node is a value copy, reached by the path in the root as before.
            if self.is_node(&ft) {
                if self.owns_bytes(&ft, &mut HashSet::new())? {
                    self.fx.field_paths.insert(t.clone(), format!("(*{})", t));
                }
            } else {
                self.fx.field_paths.insert(t.clone(), path);
            }
        }
        // Lane 579 (D2, B-2003): a copy of a field stored inside a lane 120 node (the base is a node, or a view: a field of a field) that this
        // read neither took out nor handed on is a view of the node's storage; the node, not the copy, owns its buffers.
        if (self.is_node(&bt) || self.fx.node_views.contains(&bp)) && self.fx.call_field_taken == taken && !self.fx.fresh_fields.contains(&t) {
            self.fx.node_views.insert(t.clone());
        }
        Ok((t, ft))
    }

    /// Whether `base`, lowered to the place `p`, is a call of a user function that returns an owned value and that
    /// nothing else names (B-546). A `borrow` result is not one (`is_borrow_expr`), and neither is a temporary that
    /// `expr` registered as a counted temporary (`reg_temp`): its statement releases it.
    fn fresh_call_owner(&self, base: &Expr, p: &str) -> bool {
        match &base.kind {
            ExprKind::Call { name, .. } => {
                self.fn_idx.contains_key(name) && is_temp_name(p) && !self.is_borrow_expr(base) && !self.fx.owned.iter().any(|e| entry_place(e) == p)
            }
            // Lane 494 (D1, 490a FINDING 1): the `Ok` payload that `?` yields from such a call (`mkq(n)?.buf`, a plain record, not a
            // counted node: `counted_call_temp` takes that one) is a value nothing else names, as the call's own value is. `p` is the
            // payload's temporary, so the same judgement applies to the call under the `?`.
            ExprKind::Try(inner, _) => (matches!(inner.kind, ExprKind::Call { .. }) && self.fresh_call_owner(inner, p)) || (self.moved_try_name(base, p) && !self.fx.owned.iter().any(|e| entry_place(e) == p)),
            // Lane 486 (D2, 471a FINDING 2): a block, `if` or `match` whose every tail is such a call hands the call's value on as its own
            // (`{ mkr(1) }.buf`); `p` is the place of the whole value, so each tail is judged against it.
            ExprKind::Block(b) => b.tail.as_ref().map_or(false, |t| self.fresh_call_owner(t, p)),
            ExprKind::If { then, els, .. } => {
                then.tail.as_ref().map_or(false, |t| self.fresh_call_owner(t, p))
                    && els.as_ref().and_then(|b| b.tail.as_ref()).map_or(false, |t| self.fresh_call_owner(t, p))
            }
            ExprKind::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| self.fresh_call_owner(&a.body, p)),
            _ => false,
        }
    }

    /// Lane 883 (B-2101): `base`, lowered to the place `p`, is a block, `if` or `match` whose tails are each a call of a user function that
    /// returns an owned value or an owned name (a name the block binds, or a name it moves: a read recorded owned, never lent), and at
    /// least one is a name. The value is held by the counted temporary `p` with a count of its own that its statement releases, and no
    /// other place the program can read holds the node's buffer, so a field of it is taken out as for a call result (`counted_call_temp`).
    fn owned_tail_temp(&self, base: &Expr, p: &str) -> bool {
        fn tails(s: &Cg<'_>, e: &Expr, named: &mut bool) -> bool {
            match &e.kind {
                ExprKind::Var(_) => {
                    *named = true;
                    s.yields_owned(e)
                }
                ExprKind::Call { name, .. } => s.fn_idx.contains_key(name) && !s.is_borrow_expr(e),
                // Lane 926 (B-2280): `r?` of a name that `try_expr` moved (recorded there, not looked up: the name may be a block local).
                ExprKind::Try(inner, _) => match &inner.kind {
                    ExprKind::Var(_) => {
                        *named = true;
                        s.fx.moved_try_reads.contains(&crate::tailcall::key(inner))
                    }
                    _ => false,
                },
                ExprKind::Block(b) => b.tail.as_ref().map_or(false, |t| tails(s, t, named)),
                ExprKind::If { then, els, .. } => {
                    then.tail.as_ref().map_or(false, |t| tails(s, t, named)) && els.as_ref().and_then(|b| b.tail.as_ref()).map_or(false, |t| tails(s, t, named))
                }
                ExprKind::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| tails(s, &a.body, named)),
                _ => false,
            }
        }
        let mut named = false;
        matches!(base.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. })
            && is_temp_name(p)
            && self.fx.owned.iter().any(|e| entry_place(e) == p && e.starts_with("rct:"))
            && !self.is_borrow_expr(base)
            && tails(self, base, &mut named)
            && named
    }

    /// Lane 884 (B-2104): `base`, lowered to the place `p`, is `r?` of a name `r` that this read moves (a read recorded owned, never
    /// shared, lent or borrowed): `try_expr` moved the `Result` out of `r` (`expr_mv`), and `p` is its `Ok` payload, a value nothing else
    /// names, as the payload of `mkq(i)?` is (`fresh_call_owner`, `counted_call_temp`).
    fn moved_try_name(&self, base: &Expr, p: &str) -> bool {
        // Lane 926 (B-2280): the move is recorded by `try_expr` (`moved_try_reads`), not looked up here: the name may be out of scope.
        let ExprKind::Try(inner, _) = &base.kind else { return false };
        is_temp_name(p) && self.fx.moved_try_reads.contains(&crate::tailcall::key(inner))
    }

    /// Lane 884 (B-2104): `moved_try_name` whose payload is a counted node, held by a counted temporary of its own (`try_expr` retains it):
    /// a field of it is taken out as for `mkq(i)?.buf` (`counted_call_temp`), the temporary's release frees what is left.
    fn owned_try_name_temp(&self, base: &Expr, p: &str) -> bool {
        !self.fx.try_tails_mixed && self.moved_try_name(base, p) && self.fx.owned.iter().any(|e| entry_place(e) == p && e.starts_with("rct:"))
    }

    /// Whether `base`, lowered to the place `p`, is a call of a user function that returns an owned lane 120 node (a counted
    /// temporary that `reg_temp` registered, so its statement releases it).
    fn counted_call_temp(&self, base: &Expr, p: &str) -> bool {
        // Lane 471 (D4, FINDING 6): the `Ok` payload that `?` yields from a call (`mkq(i)?.buf`) is the call's node, held by a counted
        // temporary of its own (`try_expr` retains it), so it is a counted call temporary as well.
        let call = match &base.kind {
            ExprKind::Try(inner, _) => inner.as_ref(),
            _ => base,
        };
        match &call.kind {
            ExprKind::Call { name, .. } => {
                self.fn_idx.contains_key(name) && is_temp_name(p) && !self.is_borrow_expr(call) && self.fx.owned.iter().any(|e| entry_place(e) == p && e.starts_with("rct:"))
            }
            // Lane 486 (D2, 471a FINDING 2): a block, `if` or `match` whose every tail is such a call (`{ mkn(1) }.buf`) hands on the call's
            // node with a count of its own, held by the counted temporary `p` that its statement releases (`block`, `if_expr`, `expr`): a field
            // of it is a field of a call result, so a `let` takes it out of `p` as for the call itself. A tail that is a name, or that
            // diverges, keeps today's answer (B-1603).
            ExprKind::Block(b) if std::ptr::eq(call, base) => b.tail.as_ref().map_or(false, |t| self.counted_call_temp(t, p)),
            ExprKind::If { then, els, .. } if std::ptr::eq(call, base) => {
                then.tail.as_ref().map_or(false, |t| self.counted_call_temp(t, p))
                    && els.as_ref().and_then(|b| b.tail.as_ref()).map_or(false, |t| self.counted_call_temp(t, p))
            }
            ExprKind::Match { arms, .. } if std::ptr::eq(call, base) => !arms.is_empty() && arms.iter().all(|a| self.counted_call_temp(&a.body, p)),
            _ => false,
        }
    }

    /// Lane 493 (D1, 471a FINDING 4, 471 FINDING 2): whether the argument `a` of a `borrow` parameter, lowered to the place `p`, is a
    /// field (at any depth of a chain) that `field` handed on from a plain-record call result that nothing else names
    /// (`ln(mkr(i).buf)`, `ln(mkrr(i).inner.buf)`). `field` freed the other fields of the record (B-546) and left this one to its
    /// consumer; a `borrow` parameter is no consumer, and the checker refuses every consuming read of a unique field (E0110), so the
    /// buffer belongs to nobody and the call frees it once, as it frees a Bytes call result. A `let` binding owns its field instead (it
    /// never reaches this function), and a block, `if` or `match` argument keeps the take-out of lane 486 (`call_owner`).
    fn fresh_field_arg(&self, a: &Expr, p: &str) -> bool {
        matches!(a.kind, ExprKind::Field { .. }) && is_temp_name(p) && self.fx.fresh_fields.contains(p)
    }

    /// Frees the owned fields of the struct temporary `bv` (of struct `sn`) other than `read`, the field a read has
    /// handed on (B-546). A field that owns no Bytes is left alone (`drop_code`).
    fn free_other_fields(&mut self, sn: &str, bv: &str, read: &str, line: usize) -> R<()> {
        let names: Vec<String> = match self.types.get(sn) {
            Some(i) if !i.is_enum => i.fields.iter().map(|(f, _)| f.clone()).collect(),
            _ => return Ok(()),
        };
        let mut out = String::new();
        for f in names.iter().filter(|f| f.as_str() != read) {
            let ft = self.field_ty(sn, f, line)?;
            self.drop_code(&ft, &format!("{}.f_{}", bv, f), &mut out)?;
        }
        for l in out.lines() {
            self.emit(l.trim().to_string());
        }
        Ok(())
    }

    /// Lane 902 (B-2002): `free_other_fields` for a counted holder temporary: only the buffers outside the nodes are freed (the nodes
    /// are released by the temporary's own count), each emptied after its free.
    fn free_other_fields_outside_nodes(&mut self, sn: &str, bv: &str, read: &str, line: usize) -> R<()> {
        let names: Vec<String> = match self.types.get(sn) {
            Some(i) if !i.is_enum => i.fields.iter().map(|(f, _)| f.clone()).collect(),
            _ => return Ok(()),
        };
        let mut out = String::new();
        for f in names.iter().filter(|f| f.as_str() != read) {
            let ft = self.field_ty(sn, f, line)?;
            self.owned_code(&ft, &format!("{}.f_{}", bv, f), true, &mut out)?;
        }
        for l in out.lines() {
            self.emit(l.trim().to_string());
        }
        Ok(())
    }

    fn method(&mut self, recv: &'a Expr, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        match name {
            "join" if args.is_empty() => {
                self.require_sm("join", line)?;
                let (hp, ht) = self.expr(recv)?;
                let inner = self.fresh();
                self.unify(&ht, &Ty::Handle(Box::new(inner.clone())), line)?;
                if ht == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let t = self.tmp(inner.clone());
                let k = self.new_state();
                self.emit(format!("R{}: ;", k));
                self.tk(1);
                // Lane 928 (B-2206): a joined named handle place is zeroed after the copy, so a later detach of it finds nothing (`z`).
                self.emit(format!(
                    "if (rt_task_done({h})) {{ rt_join_check({h}); rt_result_copy({h}, &{t}, sizeof {t}); {z} }} else {{ rt_block_join({h}); f->h.state = {k}; return RT_SUSP; }}",
                    z = if matches!(recv.kind, ExprKind::Var(_)) { format!("{} = 0;", hp) } else { String::new() },
                    h = hp,
                    t = t,
                    k = k
                ));
                Ok((t, inner))
            }
            "clone" if args.is_empty() => {
                let (p, t) = self.expr_ro(recv, false)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                match self.shallow(&t) {
                    Ty::Chan(_) => Ok((p, t)),
                    _ => unsup("clone of a value that is not a channel end", line),
                }
            }
            "close" if args.is_empty() => {
                // `c.close()` moves the resource (R-OWN-7): its binding is emptied, then the close returns Ok(()).
                let (rp, rt) = self.expr_mv(recv)?;
                if rt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let rn = match self.resource_of(&rt) {
                    Some(n) => n,
                    None => return unsup("close of a value that is not a resource", line),
                };
                if HOST_RESOURCES.contains(&rn.as_str()) {
                    self.emit(format!("rt_host_close(({}).f_fd);", rp));
                }
                // A foreign handle (lane 315 D1): the one call of its C closer. `expr_mv` emptied the binding's serial, so the
                // unwind registration is dead and a later cancel of the holder does not call it again.
                let hc = self.handle_close_code(&rn, &rp);
                if !hc.is_empty() {
                    self.emit(hc.trim_start().to_string());
                }
                let ce = self.res_close_err_ty(&rn, line)?;
                self.tk(1);
                let rty = Ty::Res(Box::new(ce), Box::new(Ty::Unit));
                let r = self.tmp(rty.clone());
                self.emit(format!("memset(&{r}, 0, sizeof {r}); {r}.tag = 0;", r = r));
                let hooks = close_hook_code(&rn, &r, &self.close_fail);
                if !hooks.is_empty() {
                    self.emit(hooks);
                }
                Ok((r, rty))
            }
            "get" if args.is_empty() => {
                let (cp, ct) = self.expr(recv)?;
                if ct == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let inner = match self.shallow(&ct) {
                    Ty::Cell(x) => *x,
                    _ => return unsup("get of a value that is not a Cell", line),
                };
                self.tk(1);
                let t = self.tmp(inner.clone());
                // Reading a cell that was never set is a run-time error in both engines (DECISIONS.md 24.1).
                self.emit(format!("if (!{c}.set) rt_fail_s(\"Cell read before it is set\");", c = cp));
                self.emit(format!("{} = *{}.v;", t, cp));
                Ok((t, inner))
            }
            "set" if args.len() == 1 => {
                let (lhs, cty_) = self.field_place(recv, line)?;
                let inner = match self.shallow(&cty_) {
                    Ty::Cell(x) => *x,
                    _ => return unsup("set of a value that is not a Cell", line),
                };
                let (vp, vt) = self.expr_mv(&args[0])?;
                self.unify(&vt, &inner, line)?;
                if vt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                if self.is_rc(&inner) {
                    return unsup("a Cell that holds a recursive type", line);
                }
                // The store and the unit result are two operations (interp.rs: SetPath, then Push).
                self.tk(2);
                let ct = self.cty(&inner)?;
                self.uses_cell = true;
                let ps = self.site("box", line, "");
                self.at(ps);
                // Lane 445 (B-831): a fresh box, as before (a copy of the holder made earlier keeps the box it has, R-REG-5), linked
                // into the arena that owns the box it replaces. Lane 887 (option D, DECISIONS 117.445): the content of the old box is
                // NOT freed here: a copy of the holder or a snapshot taken earlier still reads it. The new box registers the drop of
                // its content with that arena (`C` helper), and `rt_arena_free` runs it with the arena, once per box.
                let drop_fn = self.cell_drop_fn(&inner)?;
                self.emit(format!(
                    "{{ {ct}* p_ = ({ct}*)rt_cell_box({lhs}.v, sizeof({ct}), {df}); *p_ = {vp}; {lhs}.v = p_; {lhs}.set = 1; }}",
                    ct = ct,
                    vp = vp,
                    lhs = lhs,
                    df = drop_fn
                ));
                self.at_end(ps);
                Ok(self.unit())
            }
            _ => unsup(&format!("method `{}`", name), line),
        }
    }

    /// `parse_int(s)` and `int_str(n)` (R-CNV-1, R-CNV-2). The runtime helper returns 0 or the error's variant
    /// plus one, in the order of `ConvertError` (Range, Format, Short).
    fn conv_call(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        if args.len() != 1 {
            return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
        }
        let (p, t) = self.expr_ro(&args[0], false)?;
        if t == Ty::Never {
            return Ok((String::new(), Ty::Never));
        }
        self.tk(1);
        if matches!(name, "float" | "to_int" | "floor" | "ceil" | "round" | "sqrt" | "abs" | "float_bits" | "float_from_bits") {
            let (arg, ret, f) = match name {
                "float" => (Ty::Int(IntTy::Int), Ty::Float, "(double)"),
                "to_int" => (Ty::Float, Ty::Int(IntTy::Int), "rt_f_to_int"),
                "floor" => (Ty::Float, Ty::Float, "rt_f_floor"),
                "ceil" => (Ty::Float, Ty::Float, "rt_f_ceil"),
                // R-FLT-7: sqrt calls libm (the link adds -lm; no math.h in the runtime); abs is the compiler builtin, no libm.
                "sqrt" => (Ty::Float, Ty::Float, "__builtin_sqrt"),
                "abs" => (Ty::Float, Ty::Float, "__builtin_fabs"),
                "float_bits" => (Ty::Float, Ty::Int(IntTy::Int), "rt_f_bits"),
                "float_from_bits" => (Ty::Int(IntTy::Int), Ty::Float, "rt_f_from_bits"),
                _ => (Ty::Float, Ty::Float, "rt_f_round"),
            };
            self.unify(&t, &arg, line)?;
            let r = self.tmp(ret.clone());
            self.emit(format!("{} = {}({});", r, f, p));
            return Ok((r, ret));
        }
        if name == "len" {
            self.unify(&t, &Ty::Str, line)?;
            let r = self.tmp(Ty::Int(IntTy::Int));
            self.emit(format!("{} = (int64_t)({}).n;", r, p));
            return Ok((r, Ty::Int(IntTy::Int)));
        }
        if name == "int_str" {
            self.unify(&t, &Ty::Int(IntTy::Int), line)?;
            let r = self.tmp(Ty::Str);
            let ps = self.site("int_str", line, "");
            self.at(ps);
            self.emit(format!("{} = rt_int_str({});", r, p));
            self.at_end(ps);
            return Ok((r, Ty::Str));
        }
        self.unify(&t, &Ty::Str, line)?;
        if name == "parse_float" {
            self.uses_float = true;
            // R-FLT-6: the runtime gives 1 and the value, or 0; the only error is Format, the second variant of ConvertError.
            let rty = Ty::Res(Box::new(Ty::Named("ConvertError".to_string())), Box::new(Ty::Float));
            let out = self.tmp(Ty::Float);
            let st = self.tmp(Ty::Int(IntTy::Int));
            let r = self.tmp(rty.clone());
            self.emit(format!("{} = rt_parse_float({}, &{});", st, p, out));
            self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
            self.emit(format!("if ({st}) {{ {r}.u.ok = {out}; }} else {{ {r}.tag = 1; {r}.u.err.tag = 1; }}", st = st, r = r, out = out));
            return Ok((r, rty));
        }
        let rty = Ty::Res(Box::new(Ty::Named("ConvertError".to_string())), Box::new(Ty::Int(IntTy::Int)));
        let out = self.tmp(Ty::Int(IntTy::Int));
        let st = self.tmp(Ty::Int(IntTy::Int));
        let r = self.tmp(rty.clone());
        self.emit(format!("{} = rt_parse_int({}, &{});", st, p, out));
        self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
        self.emit(format!(
            "if ({st} == 0) {{ {r}.u.ok = {out}; }} else {{ {r}.tag = 1; {r}.u.err.tag = {st} - 1; }}",
            st = st,
            r = r,
            out = out
        ));
        Ok((r, rty))
    }

    /// The Bytes builtins (R-BYT-1 to R-BYT-3), lowered to the runtime helper of the same name.
    /// The host I/O builtins (R-IO-1 to R-IO-3, DECISIONS.md 25.4). Each calls a runtime function that returns 0
    /// (done), 1 (the program gets `Err(IoError)`) or 2 (the riverflow suspended on a descriptor, and the call is
    /// retried when it is ready). A call that can wait is a state machine's suspend point, like `recv`.
    fn host_call(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        let io = Ty::Named("IoError".to_string());
        let file = || Ty::Named("File".to_string());
        let conn = || Ty::Named("Conn".to_string());
        let listener = || Ty::Named("Listener".to_string());
        let int = || Ty::Int(IntTy::Int);
        // The parameter types, the result type (`None` for a Unit result), and whether the call can wait.
        let (params, ok, waits): (Vec<Ty>, Option<Ty>, bool) = match name {
            "file_open" | "file_open_append" | "file_create" | "file_open_read" | "dir_lock" => (vec![Ty::Str], Some(file()), false),
            "file_append" => (vec![file(), Ty::Bytes, int(), int()], Some(int()), false),
            "file_sync" => (vec![file()], None, false),
            "file_read_at" => (vec![file(), int(), Ty::Bytes, int(), int()], Some(int()), false),
            "file_size" => (vec![file()], Some(int()), false),
            "file_truncate" => (vec![file(), int()], None, false),
            // Lane 074: the path operations take a Str; `dir_list` gives a fresh owned Bytes.
            "dir_create" | "dir_sync" | "file_unlink" => (vec![Ty::Str], None, false),
            "dir_list" => (vec![Ty::Str], Some(Ty::Bytes), false),
            "file_mtime" => (vec![Ty::Str], Some(int()), false),
            // Lane 075: rename gives Unit; replace takes the bytes like file_append.
            "file_rename" => (vec![Ty::Str, Ty::Str], None, false),
            "file_replace" => (vec![Ty::Str, Ty::Bytes, int(), int()], None, false),
            "tcp_listen" => (vec![int()], Some(listener()), false),
            "tcp_listen_at" => (vec![Ty::Str, int()], Some(listener()), false),
            "tcp_accept" => (vec![listener()], Some(conn()), true),
            "tcp_connect" => (vec![int()], Some(conn()), true),
            "tcp_connect_to" => (vec![Ty::Str, int()], Some(conn()), true),
            "tcp_peer_ip4" => (vec![conn()], Some(int()), false),
            "tcp_listener_port" => (vec![listener()], Some(int()), false),
            "tcp_read" => (vec![conn(), Ty::Bytes, int(), int()], Some(int()), true),
            "stdin_read" => (vec![Ty::Bytes, int(), int()], Some(int()), true),
            "tcp_write" => (vec![conn(), Ty::Bytes, int(), int()], Some(int()), true),
            "tcp_sendfile" => (vec![conn(), file(), int(), int()], Some(int()), true),
            "arg" => (vec![int()], Some(Ty::Str), false),
            "exit" => (vec![int()], None, false),
            "net_deadline" => (vec![int()], None, false),
            "test_clock_advance" => {
                if !test_clock_on() {
                    return unsup("test_clock_advance needs a build made with --test-clock or CAIMAN_TEST_CLOCK=1", line);
                }
                (vec![int()], None, false)
            }
            _ => return unsup(&format!("host builtin `{}`", name), line),
        };
        if args.len() != params.len() {
            return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
        }
        let mut vals = Vec::new();
        // The buffer that a host read fills is changed in place: its slot is passed (R-BYT-1, R-IO-3).
        let buf_at = match name {
            "file_read_at" => Some(2),
            "tcp_read" => Some(1),
            "stdin_read" => Some(0),
            _ => None,
        };
        for (k, (a, want)) in args.iter().zip(params.iter()).enumerate() {
            if Some(k) == buf_at {
                let s = self.mut_slot(a, want, line)?;
                if s.is_empty() {
                    return Ok((String::new(), Ty::Never));
                }
                vals.push(s);
                continue;
            }
            let (p, t) = self.expr_ro(a, false)?;
            self.unify(&t, want, line)?;
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            vals.push(p);
        }
        self.tk(1);
        if name == "arg" {
            let t = self.tmp(Ty::Str);
            self.emit(format!("{} = rt_arg({});", t, vals[0]));
            return Ok((t, Ty::Str));
        }
        if name == "net_deadline" {
            self.emit(format!("rt_net_deadline({});", vals[0]));
            return Ok(self.unit());
        }
        if name == "test_clock_advance" {
            self.emit(format!("rt_tc_advance({});", vals[0]));
            return Ok(self.unit());
        }
        if name == "exit" {
            self.emit(format!("rt_host_exit({});", vals[0]));
            return Ok((String::new(), Ty::Never));
        }
        // The C call, with the descriptor of a resource argument and the output (an Int or a new descriptor).
        let out = self.tmp(if name == "dir_list" { Ty::Bytes } else { int() });
        let fd = |v: &String| format!("({}).f_fd", v);
        let call = match name {
            "file_open" | "file_open_append" => format!("rt_file_open({}, &{})", vals[0], out),
            "file_create" => format!("rt_file_create({}, &{})", vals[0], out),
            "file_open_read" => format!("rt_file_open_read({}, &{})", vals[0], out),
            "file_append" => format!("rt_file_append({}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], out),
            "file_sync" => format!("rt_file_sync({})", fd(&vals[0])),
            "file_read_at" => format!("rt_file_read_at({}, {}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], vals[4], out),
            "file_size" => format!("rt_file_size({}, &{})", fd(&vals[0]), out),
            "file_truncate" => format!("rt_file_truncate({}, {})", fd(&vals[0]), vals[1]),
            "dir_create" => format!("rt_dir_create({})", vals[0]),
            "dir_sync" => format!("rt_dir_sync({})", vals[0]),
            "file_unlink" => format!("rt_file_unlink({})", vals[0]),
            "file_mtime" => format!("rt_file_mtime({}, &{})", vals[0], out),
            "dir_lock" => format!("rt_dir_lock({}, &{})", vals[0], out),
            "file_rename" => format!("rt_file_rename({}, {})", vals[0], vals[1]),
            "file_replace" => format!("rt_file_replace({}, {}, {}, {})", vals[0], vals[1], vals[2], vals[3]),
            "dir_list" => format!("rt_dir_list({}, &{})", vals[0], out),
            "tcp_listen" => format!("rt_tcp_listen({}, &{})", vals[0], out),
            "tcp_listen_at" => format!("rt_tcp_listen_at({}, {}, &{})", vals[0], vals[1], out),
            "tcp_accept" => format!("rt_tcp_accept({}, &{})", fd(&vals[0]), out),
            "tcp_connect" => format!("rt_tcp_connect({}, &{})", vals[0], out),
            "tcp_connect_to" => format!("rt_tcp_connect_to({}, {}, &{})", vals[0], vals[1], out),
            "tcp_peer_ip4" => format!("rt_tcp_peer_ip4({}, &{})", fd(&vals[0]), out),
            "tcp_listener_port" => format!("rt_tcp_listener_port({}, &{})", fd(&vals[0]), out),
            "tcp_read" => format!("rt_tcp_read({}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], out),
            "stdin_read" => format!("rt_stdin_read({}, {}, {}, &{})", vals[0], vals[1], vals[2], out),
            "tcp_write" => format!("rt_tcp_write({}, {}, {}, {}, &{})", fd(&vals[0]), vals[1], vals[2], vals[3], out),
            "tcp_sendfile" => format!("rt_tcp_sendfile({}, {}, {}, {}, &{})", fd(&vals[0]), fd(&vals[1]), vals[2], vals[3], out),
            _ => unreachable!("listed above"),
        };
        let rty = Ty::Res(Box::new(io), Box::new(ok.clone().unwrap_or(Ty::Unit)));
        let r = self.tmp(rty.clone());
        let st = self.tmp(Ty::Int(IntTy::Int));
        let ec = self.tmp(Ty::Int(IntTy::Int));
        // The cause when the runtime fails without an OS error (a read-only guard, a negative size or position).
        let none = match name {
            "file_append" => "2".to_string(),
            "file_truncate" => format!("({} < 0 ? 0 : 2)", vals[1]),
            _ => "0".to_string(),
        };
        let ps = match name {
            "tcp_read" | "stdin_read" | "file_read_at" => self.site("host_read", line, ""),
            "tcp_write" | "file_append" => self.site("host_write", line, ""),
            _ => None,
        };
        if waits {
            self.require_sm(name, line)?;
            let k = self.new_state();
            self.emit(format!("R{}: ;", k));
            self.tk(1);
            self.at(ps);
            self.emit(format!("errno = 0; {} = {}; {} = errno;", st, call, ec));
            self.at_end(ps);
            self.emit(format!("if ({} == 2) {{ f->h.state = {}; return RT_SUSP; }}", st, k));
        } else {
            self.at(ps);
            self.emit(format!("errno = 0; {} = {}; {} = errno;", st, call, ec));
            self.at_end(ps);
        }
        let cause = format!("({} == 0 ? {} : rt_os_cause_of((int){}))", ec, none, ec);
        self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
        match &ok {
            // An error is tag 1; the IoError value is field-less: its tag is the cause the runtime set (rt_io_cause, B-091).
            None => self.emit(format!("if ({} != 0) {{ {}.tag = 1; {}.u.err.tag = {}; }}", st, r, r, cause)),
            Some(Ty::Named(kind)) if HOST_RESOURCES.contains(&kind.as_str()) => {
                let h = self.tmp(Ty::Named(kind.clone()));
                self.emit(format!(
                    "if ({st} == 0) {{ {h}.f_fd = {out}; {h}.f_rt_serial = ++rt_serial_ctr; {r}.u.ok = {h}; }} else {{ {r}.tag = 1; {r}.u.err.tag = {cause}; }}",
                    st = st, h = h, out = out, r = r, cause = cause
                ));
            }
            Some(_) => self.emit(format!("if ({st} == 0) {{ {r}.u.ok = {out}; }} else {{ {r}.tag = 1; {r}.u.err.tag = {cause}; }}", st = st, r = r, out = out, cause = cause)),
        }
        Ok((r, rty))
    }

    /// The address of the slot a mutating Bytes builtin changes (R-BYT-1): a bare name's own place, never a copy of
    /// its value, so the filled length the builtin sets is the binding's. The checker allows only bare names here.
    fn mut_slot(&mut self, a: &'a Expr, want: &Ty, line: usize) -> R<String> {
        if let ExprKind::Var(name) = &a.kind {
            if let Some((place, ty)) = self.lookup(name) {
                self.unify(&ty, want, line)?;
                return Ok(format!("&{}", place));
            }
        }
        let (p, t) = self.expr(a)?;
        self.unify(&t, want, line)?;
        if t == Ty::Never {
            return Ok(String::new());
        }
        Ok(format!("&{}", p))
    }

    fn bytes_call(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        let i = || Ty::Int(IntTy::Int);
        if matches!(name, "wrapping_add" | "wrapping_sub" | "wrapping_mul") {
            if args.len() != 2 {
                return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
            }
            let (a, at) = self.expr(&args[0])?;
            self.unify(&at, &i(), line)?;
            if at == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            let (b, bt) = self.expr(&args[1])?;
            self.unify(&bt, &i(), line)?;
            if bt == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            self.tk(1);
            let op = match name {
                "wrapping_add" => "+",
                "wrapping_sub" => "-",
                _ => "*",
            };
            let t = self.tmp(i());
            self.emit(format!("{} = (int64_t)((uint64_t)({}) {} (uint64_t)({}));", t, a, op, b));
            return Ok((t, i()));
        }
        if name == "widen" {
            // Any fixed-width integer to Int (R-BYT-8): a value-preserving C conversion.
            if args.len() != 1 {
                return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
            }
            let (p, pty) = self.expr(&args[0])?;
            if pty == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            self.tk(1);
            let t = self.tmp(i());
            if matches!(self.shallow(&pty), Ty::Int(IntTy::UInt64)) {
                // A UInt64 above Int's maximum has no Int: stop, as the interpreter does (lane 026, fuzz finding F1).
                self.emit(format!("if ((uint64_t)({}) > (uint64_t)INT64_MAX) rt_fail_s(\"integer overflow\");", p));
            }
            self.emit(format!("{} = (int64_t)({});", t, p));
            return Ok((t, i()));
        }
        if name == "slice" {
            // R-SLC-1: the pair {p + off, n} after one range check; the root's owner frees the block, never the slice.
            if args.len() != 3 {
                return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
            }
            let (b, bt) = self.expr(&args[0])?;
            if bt == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            if matches!(self.shallow(&bt), Ty::Vec(_)) {
                // A slice of a Vec is a copy (interp.rs vec_slice), with the same range check as a Bytes slice.
                let (o, ot) = self.expr(&args[1])?;
                self.unify(&ot, &i(), line)?;
                if ot == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let (n, nt) = self.expr(&args[2])?;
                self.unify(&nt, &i(), line)?;
                if nt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let (ov, nv) = (self.tmp(i()), self.tmp(i()));
                let t = self.tmp(bt.clone());
                self.emit(format!("{} = {}; {} = {};", ov, o, nv, n));
                self.emit(format!("if ({ov} < 0 || {nv} < 0 || {ov} > {b}.len || {nv} > {b}.len - {ov}) rt_fail_s(\"bytes index out of range\");", ov = ov, nv = nv, b = b));
                self.emit(format!("{t}.data = {nv} > 0 ? rt_alloc((size_t){nv} * sizeof *{t}.data) : NULL; {t}.len = {nv}; {t}.cap = {nv};", t = t, nv = nv));
                self.emit(format!("if ({nv} > 0) memcpy({t}.data, {b}.data + {ov}, (size_t){nv} * sizeof *{t}.data);", t = t, b = b, ov = ov, nv = nv));
                if let Some(k) = self.vec_cs_kind(&bt) {
                    let r = cs_code('r', &k, &format!("{}.data[i_]", t));
                    self.emit(format!("for (size_t i_ = 0; i_ < {t}.len; i_++) {{ {r} }}", t = t, r = r));
                }
                if self.fresh_vec(&args[0]) && is_temp_name(&b) {
                    let e_vec = self.vec_entry(&b, &bt);
                    self.emit(release(&e_vec));
                }
                return Ok((t, bt));
            }
            self.unify(&bt, &Ty::Bytes, line)?;
            let (o, ot) = self.expr(&args[1])?;
            self.unify(&ot, &i(), line)?;
            if ot == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            let (n, nt) = self.expr(&args[2])?;
            self.unify(&nt, &i(), line)?;
            if nt == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            self.tk(1);
            let t = self.tmp(Ty::Bytes);
            self.emit(format!("{} = rt_slice_chk({}, {}, {});", t, b, o, n));
            return Ok((t, Ty::Bytes));
        }
        if name == "path_from_bytes" {
            // Lane 074 (the mirror of parse_int): Ok(a new Str) when the bytes are a path name, else Err(ConvertError). The runtime
            // helper returns 0, or the error's variant plus one (Format = 2, Short = 3), in the order of ConvertError (Range, Format, Short).
            if args.len() != 1 {
                return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
            }
            let (b, bt) = self.expr(&args[0])?;
            self.unify(&bt, &Ty::Bytes, line)?;
            if bt == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            let free = (matches!(args[0].kind, ExprKind::Call { .. }) || self.is_join(&args[0])) && !self.is_borrow_expr(&args[0]) && is_temp_name(&b);
            self.tk(1);
            let rty = Ty::Res(Box::new(Ty::Named("ConvertError".to_string())), Box::new(Ty::Str));
            let out = self.tmp(Ty::Str);
            let st = self.tmp(i());
            let r = self.tmp(rty.clone());
            self.emit(format!("{} = rt_path_from_bytes({}, &{});", st, b, out));
            self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
            self.emit(format!("if ({st} == 0) {{ {r}.u.ok = {out}; }} else {{ {r}.tag = 1; {r}.u.err.tag = {st} - 1; }}", st = st, r = r, out = out));
            if free {
                self.emit(format!("rt_bytes_free({});", b));
            }
            return Ok((r, rty));
        }
        if name == "str_from_bytes" {
            // Ok(copy of the bytes) when they are text, else Err(IoError); the source Bytes is only read.
            if args.len() != 1 {
                return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
            }
            let (b, bt) = self.expr(&args[0])?;
            self.unify(&bt, &Ty::Bytes, line)?;
            if bt == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            let free = (matches!(args[0].kind, ExprKind::Call { .. }) || self.is_join(&args[0])) && !self.is_borrow_expr(&args[0]) && is_temp_name(&b);
            self.tk(1);
            let rty = Ty::Res(Box::new(Ty::Named("IoError".to_string())), Box::new(Ty::Str));
            let out = self.tmp(Ty::Str);
            let st = self.tmp(i());
            let r = self.tmp(rty.clone());
            self.emit(format!("{} = rt_str_from_bytes({}, &{});", st, b, out));
            self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
            self.emit(format!("if ({st} == 0) {{ {r}.u.ok = {out}; }} else {{ {r}.tag = 1; }}", st = st, r = r, out = out));
            if free {
                self.emit(format!("rt_bytes_free({});", b));
            }
            return Ok((r, rty));
        }
        let (cfn, params, ret): (&str, Vec<Ty>, Ty) = match name {
            "bytes_new" => ("rt_bytes_new", vec![i()], Ty::Bytes),
            "bytes_with_cap" => ("rt_bytes_with_cap", vec![i()], Ty::Bytes),
            "bytes_cap" => ("rt_bytes_cap", vec![Ty::Bytes], i()),
            "bytes_clear" => ("rt_bytes_clear", vec![Ty::Bytes], Ty::Unit),
            "bytes_truncate" => ("rt_bytes_truncate", vec![Ty::Bytes, i()], Ty::Unit),
            "bytes_push_be" => ("rt_bytes_push_be", vec![Ty::Bytes, i(), i()], Ty::Unit),
            "bytes_push_copy" => ("rt_bytes_push_copy", vec![Ty::Bytes, Ty::Bytes, i(), i()], Ty::Unit),
            "bytes_new_in" => ("rt_bytes_new_in", vec![i(), i()], Ty::Bytes),
            "bytes_from_str" => ("rt_bytes_from_str", vec![Ty::Str], Ty::Bytes),
            "bytes_eq_str" => ("rt_bytes_eq_str", vec![Ty::Bytes, Ty::Str], Ty::Bool),
            "bytes_len" => ("rt_bytes_len", vec![Ty::Bytes], i()),
            "bytes_get" => ("rt_bytes_get", vec![Ty::Bytes, i()], Ty::Int(IntTy::UInt8)),
            "bytes_set" => ("rt_bytes_set", vec![Ty::Bytes, i(), Ty::Int(IntTy::UInt8)], Ty::Unit),
            "bytes_copy" => ("rt_bytes_copy", vec![Ty::Bytes, i(), Ty::Bytes, i(), i()], Ty::Unit),
            "bytes_get_i16" => ("rt_bytes_get_i16", vec![Ty::Bytes, i()], Ty::Int(IntTy::Int16)),
            "bytes_get_i32" => ("rt_bytes_get_i32", vec![Ty::Bytes, i()], Ty::Int(IntTy::Int32)),
            "bytes_get_i64" => ("rt_bytes_get_i64", vec![Ty::Bytes, i()], Ty::Int(IntTy::Int64)),
            // Lane 435 (B-1086, D2): the wide readers are the existing big-endian reader with a width constant and a C cast, so
            // runtime/ has no new function; the program takes the lane 115 fast path (`uses_be_access`) and its width and bounds checks.
            "bytes_get_i8" | "bytes_get_u16" | "bytes_get_u32" | "bytes_get_u64" => (
                "rt_bytes_get_be",
                vec![Ty::Bytes, i()],
                Ty::Int(match name {
                    "bytes_get_i8" => IntTy::Int8,
                    "bytes_get_u16" => IntTy::UInt16,
                    "bytes_get_u32" => IntTy::UInt32,
                    _ => IntTy::UInt64,
                }),
            ),
            "bytes_put_i16" => ("rt_bytes_put_i16", vec![Ty::Bytes, i(), Ty::Int(IntTy::Int16)], Ty::Unit),
            "bytes_put_i32" => ("rt_bytes_put_i32", vec![Ty::Bytes, i(), Ty::Int(IntTy::Int32)], Ty::Unit),
            "bytes_put_i64" => ("rt_bytes_put_i64", vec![Ty::Bytes, i(), Ty::Int(IntTy::Int64)], Ty::Unit),
            "bytes_eq" => ("rt_bytes_eq", vec![Ty::Bytes, i(), Ty::Bytes, i(), i()], Ty::Bool),
            "crc32c" => ("rt_crc32c", vec![Ty::Bytes, i(), i()], Ty::Int(IntTy::UInt32)),
            "crc32c_update" => ("rt_crc32c_update", vec![Ty::Int(IntTy::UInt32), Ty::Bytes, i(), i()], Ty::Int(IntTy::UInt32)),
            "bytes_get_be" => ("rt_bytes_get_be", vec![Ty::Bytes, i(), i()], i()),
            "bytes_put_be" => ("rt_bytes_put_be", vec![Ty::Bytes, i(), i(), i()], Ty::Unit),
            "bytes_put_text_int" => ("rt_bytes_put_text_int", vec![Ty::Bytes, i(), i()], i()),
            // R-FLT-8: the runtime returns 1 and writes the value; the Option is built below (not a C return value).
            "bytes_parse_float" => ("rt_bytes_parse_float", vec![Ty::Bytes, i(), i()], Ty::Opt(Box::new(Ty::Float))),
            "bytes_hash64" => ("rt_bytes_hash64", vec![Ty::Bytes, i(), i()], i()),
            "str_hash64" => ("rt_str_hash64", vec![Ty::Str], i()),
            _ => return unsup(&format!("builtin `{}`", name), line),
        };
        if args.len() != params.len() {
            return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
        }
        // The wide readers (lane 435): the width in bytes and the C cast that gives the result its type.
        let wide_get: Option<(i32, &str)> = match name {
            "bytes_get_i8" => Some((1, "(int8_t)(uint8_t)")),
            "bytes_get_u16" => Some((2, "(uint16_t)")),
            "bytes_get_u32" => Some((4, "(uint32_t)")),
            "bytes_get_u64" => Some((8, "(uint64_t)")),
            _ => None,
        };
        let mut vals = Vec::new();
        // No Bytes builtin keeps or returns a Bytes argument, so a Bytes temporary built by a call (for example
        // `bytes_from_str("events")` passed to `bytes_eq`) belongs to nobody else: it is freed after the call.
        let mut free_after = Vec::new();
        // A mutating builtin takes the caller's slot (rt_bytes*): it changes the filled length and may move the data.
        let mutates = matches!(
            name,
            "bytes_set"
                | "bytes_copy"
                | "bytes_put_i16"
                | "bytes_put_i32"
                | "bytes_put_i64"
                | "bytes_put_be"
                | "bytes_put_text_int"
                | "bytes_clear"
                | "bytes_truncate"
                | "bytes_push_be"
                | "bytes_push_copy"
        );
        for (k, (a, pt)) in args.iter().zip(params.iter()).enumerate() {
            if mutates && k == 0 {
                let s = self.mut_slot(a, pt, line)?;
                if s.is_empty() {
                    return Ok((String::new(), Ty::Never));
                }
                vals.push(s);
                continue;
            }
            let (p, t) = self.expr_ro(a, false)?;
            self.unify(&t, pt, line)?;
            if t == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            if *pt == Ty::Bytes && (self.owned_call(a) || self.fx.owned_try_ok.contains(&p)) && is_temp_name(&p) {
                free_after.push(p.clone());
            }
            // J2 (lane 115): the big-endian get helper takes the handle by pointer, not as three words by value.
            if (name == "bytes_get_be" || wide_get.is_some()) && k == 0 {
                vals.push(format!("&{}", p));
                continue;
            }
            vals.push(p);
        }
        if let Some((w, _)) = wide_get {
            vals.push(w.to_string());
        }
        self.tk(1);
        if name == "bytes_parse_float" {
            self.uses_float = true;
            let out = self.tmp(Ty::Float);
            let st = self.tmp(i());
            let t = self.tmp(ret.clone());
            self.emit(format!("{} = {}({}, &{});", st, cfn, vals.join(", "), out));
            self.emit(format!("memset(&{t}, 0, sizeof {t}); if ({st}) {{ {t}.tag = 1; {t}.some = {out}; }}", t = t, st = st, out = out));
            for p in &free_after {
                self.emit(format!("rt_bytes_free({});", p));
            }
            return Ok((t, ret));
        }
        let call = format!("{}{}({})", wide_get.map_or("", |(_, cast)| cast), cfn, vals.join(", "));
        let site_kind = match name {
            "bytes_new" => Some("bytes_new"),
            "bytes_with_cap" => Some("bytes_with_cap"),
            "bytes_from_str" => Some("bytes_from_str"),
            "bytes_new_in" => Some("arena_bytes"),
            "bytes_push_be" | "bytes_push_copy" => Some("bytes_grow"),
            "bytes_copy" => Some("bytes_copy"),
            _ => None,
        };
        let ps = match site_kind {
            Some(k) => self.site(k, line, ""),
            None => None,
        };
        if ret == Ty::Unit {
            self.at(ps);
            self.emit(format!("{};", call));
            self.at_end(ps);
            for p in &free_after {
                self.emit(format!("rt_bytes_free({});", p));
            }
            Ok(self.unit())
        } else {
            let t = self.tmp(ret.clone());
            self.at(ps);
            self.emit(format!("{} = {};", t, call));
            self.at_end(ps);
            for p in &free_after {
                self.emit(format!("rt_bytes_free({});", p));
            }
            Ok((t, ret))
        }
    }

    fn call(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        // A program's own function of a builtin's name is called instead (DECISIONS.md 70.13): no arm matches "".
        let shadowed = self.fn_idx.contains_key(name) && crate::checker::is_builtin_name(name);
        if !shadowed {
            if crate::checker::is_bytes_builtin(name) {
                return self.bytes_call(name, args, line);
            }
            if crate::checker::is_vec_builtin(name) {
                return self.vec_call(name, args, line);
            }
            if crate::checker::is_host_builtin(name) {
                return self.host_call(name, args, line);
            }
            if crate::checker::is_conversion(name) {
                return self.conv_call(name, args, line);
            }
        }
        match if shadowed { "" } else { name } {
            "raw_line" => {
                if args.len() != 1 {
                    return unsup(&format!("`{}` with {} arguments", name, args.len()), line);
                }
                let (p, t) = self.expr(&args[0])?;
                self.unify(&t, &Ty::Bytes, line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                self.emit(format!("rt_raw_line({});", p));
                // Lane 905 (B-1901): an owned Bytes call result is only read by the line; free it as `print` does (B-769).
                // Lane 927 (B-2215): a block, `if` or `match` that yields a fresh Bytes is freed the same way (`owned_bytes_read`).
                if self.owned_bytes_read(&args[0], &p) {
                    self.emit(format!("rt_bytes_free({});", p));
                }
                Ok(self.unit())
            }
            "__bench" => {
                // Lane 049 (BENCH_DESIGN 2.2): `__bench(0)` starts the counted region, `__bench(1, n)` stops it and reports,
                // `__bench(2, x...)` is the opaque sink: each value is stored to a local whose address the barrier takes, so gcc
                // may inline the call but cannot fold or hoist it. The tag is a literal Int.
                // Lane 050 (`--rate`): tags 4 to 7 are the open-loop schedule: `__bench(4)` starts it, `__bench(5, i)` waits for the
                // intended start of call i, `__bench(6, i)` is the completion of call i, `__bench(7, n)` reports n calls.
                let tag = match args.first().map(|a| &a.kind) {
                    Some(ExprKind::Int(n, _)) => *n,
                    _ => return unsup("__bench without a literal tag", line),
                };
                let mut vals = Vec::new();
                for a in &args[1..] {
                    let (p, t) = self.expr(a)?;
                    if t == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    vals.push((p, t));
                }
                self.tk(1);
                match tag {
                    0 => self.emit("rt_bench_start();".to_string()),
                    1 => {
                        let n = vals.first().map(|v| v.0.clone()).unwrap_or_else(|| "0".to_string());
                        self.emit(format!("rt_bench_stop({});", n));
                    }
                    // tag 3: the arguments of the next call are opaque to gcc (their address escapes, so each iteration reloads them)
                    3 => {
                        for (p, t) in vals.iter() {
                            if !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !p.chars().next().unwrap().is_ascii_digit() {
                                self.emit(format!("RT_BENCH_KEEP({});", p));
                            } else {
                                let l = self.local(t.clone());
                                self.emit(format!("{} = {};", l, p));
                                self.emit(format!("RT_BENCH_KEEP({});", l));
                            }
                        }
                    }
                    // tags 4 to 7 (lane 050): only a `--rate` build has their runtime text (rt_bench_rate.h)
                    4..=7 => {
                        if !BENCH_RATE.with(|c| c.get()) {
                            return unsup("__bench rate tag outside a --rate build", line);
                        }
                        let v0 = vals.first().map(|v| v.0.clone()).unwrap_or_else(|| "0".to_string());
                        self.emit(match tag {
                            4 => "rt_bench_rate_start();".to_string(),
                            5 => format!("rt_bench_rate_wait({});", v0),
                            6 => format!("rt_bench_rate_done({});", v0),
                            _ => format!("rt_bench_rate_stop({});", v0),
                        });
                    }
                    _ => {
                        for (p, t) in vals.iter() {
                            let l = self.local(t.clone());
                            self.emit(format!("{} = {};", l, p));
                            self.emit(format!("RT_BENCH_KEEP({});", l));
                        }
                    }
                }
                Ok(self.unit())
            }
            "__unit" => {
                // lane 144 R3: `__unit(kind, name, status, line, label, value, ...)`. The arguments are evaluated here, in
                // order, whatever the build; the record is written only by the runner's build (`UNIT_BLOCK`).
                if args.len() < 4 || args.len() % 2 != 0 {
                    return unsup("`__unit` with a bad number of arguments", line);
                }
                let mut locs = Vec::new();
                for a in args {
                    let (p, t) = self.expr_ro(a, false)?;
                    if t == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    let l = self.local(t.clone());
                    self.emit(format!("{} = {};", l, p));
                    locs.push((l, t));
                }
                self.tk(1);
                if RUNNER_UNITS.with(|c| c.get()) {
                    self.emit("rt_unit_begin();".to_string());
                    for (i, (l, t)) in locs.iter().enumerate() {
                        if i < 3 || i >= 4 && (i - 4) % 2 == 0 {
                            self.emit(format!("rt_unit_put_str({});", l));
                        } else if i == 3 {
                            self.emit(format!("rt_unit_put_int({});", l));
                        } else {
                            self.emit("rt_sb_reset();".to_string());
                            if self.shallow(t) == Ty::Str {
                                self.emit(format!("rt_unit_qstr(&rt_sb, {});", l));
                            } else {
                                let f = self.ph('F', t.clone());
                                self.emit(format!("{}(&rt_sb, {});", f, l));
                            }
                            self.emit("rt_unit_put_sb();".to_string());
                        }
                    }
                    self.emit("rt_unit_end();".to_string());
                } else if matches!(&args[0].kind, ExprKind::Str(k) if k == "todo") {
                    // lane 186 (B-749): outside the runner a reached `fn f(..) = todo;` says `not implemented: f`.
                    let m = &locs[1].0;
                    self.emit(format!("fprintf(stderr, \"%.*s\\n\", (int){}.n, {}.p);", m, m));
                }
                Ok(self.unit())
            }
            "print" | "log" | "eprint" => {
                let mut vals = Vec::new();
                for a in args {
                    let (p, t) = self.expr_ro(a, false)?;
                    if t == Ty::Never {
                        return Ok((String::new(), Ty::Never));
                    }
                    vals.push((p, t));
                }
                self.tk(1);
                // The arguments are evaluated here, in order, whatever the trace mode; only the text is skipped.
                let mut locs = Vec::new();
                // B-769: an owned Bytes call result (a temporary nothing else names) is only read by the text, so it is
                // freed after the `if` below, on the traced and the untraced path alike (a slice is a copy).
                let mut frees = Vec::new();
                for (a, (p, t)) in args.iter().zip(vals.iter()) {
                    let l = self.local(t.clone());
                    self.emit(format!("{} = {};", l, p));
                    // Lane 927 (B-2215): the same test for a block, `if` or `match` value (`owned_bytes_read`).
                    if self.shallow(t) == Ty::Bytes && self.owned_bytes_read(a, p) {
                        frees.push(l.clone());
                    }
                    locs.push((l, t.clone()));
                }
                // `print` also builds its text in the quiet default; `log` only for the full trace; `eprint` (lane 076) in every mode.
                self.emit(format!("if ({}) {{", match name { "print" => "rt_printing()", "eprint" => "1", _ => "rt_tracing()" }));
                self.emit("rt_sb_reset();".to_string());
                for (i, (l, t)) in locs.iter().enumerate() {
                    if i > 0 {
                        self.emit("rt_b_str(&rt_sb, \" \");".to_string());
                    }
                    let f = self.ph('F', t.clone());
                    self.emit(format!("{}(&rt_sb, {});", f, l));
                }
                if name == "eprint" {
                    // No step number: the line is written at once on fd 2 (R-OUT-4), so it stays in program order with a stderr trace.
                    self.emit("rt_eprint_text();".to_string());
                    self.emit("}".to_string());
                } else {
                    let verb = if name == "print" { "prints" } else { "logs" };
                    self.emit(format!("rt_trace_text(\"{}\");", verb));
                    self.emit("} else rt_untraced();".to_string());
                }
                for l in &frees {
                    self.emit(format!("rt_bytes_free({});", l));
                }
                Ok(self.unit())
            }
            "channel" => {
                if args.len() != 2 {
                    return unsup("channel with other than two arguments", line);
                }
                let (cp, ct) = self.expr(&args[0])?;
                self.unify(&ct, &Ty::Int(IntTy::Int), line)?;
                if ct == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let pol = match &args[1].kind {
                    ExprKind::Var(p) => match p.as_str() {
                        "Block" => 0,
                        "DropNewest" => 1,
                        "DropOldest" => 2,
                        "Fail" => 3,
                        _ => return unsup(&format!("overflow policy `{}`", p), line),
                    },
                    _ => return unsup("overflow policy that is not a policy name", line),
                };
                // The policy name is a string operand, then the call.
                self.tk(2);
                let elem = self.fresh();
                let ty = Ty::Chan(Box::new(elem.clone()));
                let t = self.tmp(ty.clone());
                let sz = self.ph('C', elem.clone());
                let dr = self.ph('X', elem.clone());
                let ps = self.site("chan", line, "");
                self.at(ps);
                // The last operand is decided after the whole program is emitted (`chan_local`): `RT_CHLOC_<n>_` is a macro defined as 0, 1 or 2 in the header (lane 134: 2 is sealed).
                let site_n = self.facts.creates.len();
                self.facts.creates.push((self.cur_fi, elem.clone()));
                self.emit(format!("{} = rt_chan_new({}, {}, sizeof({}), RT_CHLOC_{}_, {}) + 1;", t, cp, pol, sz, site_n, dr));
                self.emit(format!("if ({t} > 0) rt_chan_hold((int)({t} - 1));", t = t));
                self.at_end(ps);
                Ok((t, ty))
            }
            "send" | "__cls_audit_send" => {
                if args.len() != 2 {
                    return unsup("send with other than two arguments", line);
                }
                let audit = name == "__cls_audit_send";
                self.require_sm(name, line)?;
                let (cp, ct) = self.expr_ro(&args[0], false)?;
                if ct == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let elem_known = match self.shallow(&ct) {
                    Ty::Chan(ref elem) => {
                        let ze = self.zonk(elem)?;
                        if matches!(self.shallow(elem), Ty::Var(_)) {
                            None
                        } else {
                            Some(self.has_chan(&ze))
                        }
                    }
                    _ => None,
                };
                let chan_send = !audit && elem_known.unwrap_or_else(|| self.expr_has_chan_hint(&args[1]));
                let (vp, vt) = if chan_send { self.expr_cs(&args[1])? } else { self.expr_mv(&args[1])? };
                if vt == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let elem = self.fresh();
                self.unify(&ct, &Ty::Chan(Box::new(elem.clone())), line)?;
                self.unify(&vt, &elem, line)?;
                self.facts.sends.push((self.cur_fi, elem.clone()));
                if audit {
                    self.facts.audit_sends.push(elem.clone());
                }
                let rty = Ty::Res(Box::new(Ty::Named("Full".to_string())), Box::new(Ty::Unit));
                let res = self.tmp(rty.clone());
                let rc = self.tmp(Ty::Int(IntTy::Int));
                let k = self.new_state();
                self.emit(format!("R{}: ;", k));
                self.tk(1);
                // A counted element is shared and counted for the channel (which owns it until it is received or dropped);
                // a send that suspends gives the count back (lane 537: the runtime frees a refused or dropped value itself).
                let counted = self.maybe_rc(&vt);
                if counted {
                    let h = self.ph('H', vt.clone());
                    self.emit(format!("{}({});", h, vp));
                    let r = self.retain_code(&vt, &vp);
                    self.emit(r);
                }
                // Lane 320 (B-863, D1): while the send waits the frame owns the value (`vp`), so a cancelled frame frees it; once
                // the send has ended (taken by the channel, dropped by its policy, or refused) the value is no longer the frame's.
                let mut owned_send = if counted { None } else { self.cancel_entry(&vp, &vt)? };
                let payload_chan = !audit && self.has_chan(&vt);
                if !counted && payload_chan && !self.dyn_owned(&vt) {
                    if let Some(kind) = self.cs_kind(&vt) {
                        let cs_e = format!("cst:{}:{}", kind, vp);
                        let cs_clr = format!("memset(&{vp}, 0, sizeof {vp});", vp = vp);
                        owned_send = Some(match owned_send {
                            Some((e, clr)) => {
                                self.fx.all_owned.push(cs_e);
                                (e, format!("{} {}", clr, cs_clr))
                            }
                            None => (cs_e, cs_clr),
                        });
                    }
                }
                if let Some((entry, _)) = &owned_send {
                    self.fx.all_owned.push(entry.clone());
                }
                let cslot = format!("({} - 1)", cp);
                if audit {
                    self.emit(audit_send_c(&rc, &cslot, &vp));
                } else {
                    self.emit(format!("{} = rt_chan_send({}, &{});", rc, cslot, vp));
                }
                if let Some((_, clear)) = &owned_send {
                    self.emit(format!("if ({} != 1) {{ {} }}", rc, clear));
                }
                if counted {
                    let ct = self.ph('C', vt.clone());
                    let h = self.ph('L', vt.clone());
                    // Lane 537 (B-1292, D2): the share goes back only when the send suspended (it shares again at its label). On 0 the channel
                    // holds it, or the runtime's drop of a policy-dropped value has released it; on 2 the runtime's drop of the refused value
                    // has (a live `Fail` channel, and a freed one through `rt_send_dead`, which released it twice with `rc == 2` here). A counted
                    // `__cls_audit_send` element would need the release on the paths where `audit_send_c` answers 2 without calling the runtime;
                    // its only element (`RevealEntry`) is never counted.
                    self.emit(format!("if ({rc} == 1) {{ {ct} c_ = {vp}; {h}(&c_); }}", rc = rc, ct = ct, vp = vp, h = h));
                }
                self.emit(format!("if ({} == 1) {{ f->h.state = {}; return RT_SUSP; }}", rc, k));
                self.emit(format!("memset(&{res}, 0, sizeof {res}); {res}.tag = ({rc} == 2);", res = res, rc = rc));
                Ok((res, rty))
            }
            "recv" => {
                if args.len() != 1 {
                    return unsup("recv with other than one argument", line);
                }
                self.require_sm("recv", line)?;
                let (cp, ct) = self.expr_ro(&args[0], false)?;
                let elem = self.fresh();
                self.unify(&ct, &Ty::Chan(Box::new(elem.clone())), line)?;
                if ct == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.facts.recvs.push((self.cur_fi, elem.clone()));
                let t = self.tmp(elem.clone());
                let k = self.new_state();
                self.emit(format!("R{}: ;", k));
                self.tk(1);
                self.emit(format!("if (rt_chan_recv(({} - 1), &{})) {{ f->h.state = {}; return RT_SUSP; }}", cp, t, k));
                Ok((t, elem))
            }
            "try_recv" => {
                if args.len() != 1 {
                    return unsup("try_recv with other than one argument", line);
                }
                let (cp, ct) = self.expr_ro(&args[0], false)?;
                let elem = self.fresh();
                self.unify(&ct, &Ty::Chan(Box::new(elem.clone())), line)?;
                if ct == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.facts.recvs.push((self.cur_fi, elem.clone()));
                self.tk(1);
                let oty = Ty::Opt(Box::new(elem.clone()));
                let r = self.tmp(oty.clone());
                let got = self.tmp(elem.clone());
                if matches!(self.shallow(&elem), Ty::Var(_)) {
                    // Lane 451 D3: the element type is decided when the program is finished. An element that owns a value is
                    // refused (placeholder K); the layout of the option is the niche or the struct form (placeholder S).
                    let k = self.ph_arg('K', elem.clone(), line.to_string());
                    self.emit(k);
                    let s = self.ph_arg('S', oty.clone(), format!("{}\u{3}{}", r, got));
                    self.emit(format!("memset(&{r}, 0, sizeof {r}); if (rt_chan_try_recv(({} - 1), &{})) {{ {s} }}", cp, got, r = r, s = s));
                } else if self.is_node(&elem) {
                    // The niche (L4): Some(node) is the pointer, None is NULL.
                    self.emit(format!("if (rt_chan_try_recv(({} - 1), &{})) {{ {r} = {g}; }} else {{ memset(&{r}, 0, sizeof {r}); }}", cp, got, r = r, g = got));
                } else {
                    self.emit(format!("memset(&{r}, 0, sizeof {r}); if (rt_chan_try_recv(({} - 1), &{})) {{ {r}.tag = 1; {r}.some = {g}; }}", cp, got, r = r, g = got));
                }
                Ok((r, oty))
            }
            "yield" => {
                if !args.is_empty() {
                    return unsup("yield with arguments", line);
                }
                self.require_sm("yield", line)?;
                self.tk(1);
                self.emit("rt_yield();".to_string());
                let k = self.new_state();
                self.emit(format!("f->h.state = {}; return RT_SUSP;", k));
                self.emit(format!("R{}: ;", k));
                Ok(self.unit())
            }
            "cancel" => {
                if args.len() != 1 {
                    return unsup("cancel with other than one argument", line);
                }
                // `cancel(h)` reads the handle (R-CAN-1): it can be joined or cancelled again, so it is not moved (lane 134).
                let (hp, ht) = self.expr(&args[0])?;
                let inner = self.fresh();
                self.unify(&ht, &Ty::Handle(Box::new(inner)), line)?;
                if ht == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                self.emit(format!("rt_cancel({});", hp));
                Ok(self.unit())
            }
            "race" => {
                if args.is_empty() {
                    return unsup("race with no branch", line);
                }
                self.require_sm("race", line)?;
                let ret = self.fresh();
                let mut branches: Vec<(usize, String)> = Vec::new();
                for a in args {
                    let n = match &a.kind {
                        ExprKind::Var(n) => n.clone(),
                        _ => return unsup("race branch that is not a function name", a.line),
                    };
                    let fi = self.fn_index(&n, a.line)?;
                    if !self.fns[fi].params.is_empty() {
                        return unsup("race branch with arguments", a.line);
                    }
                    let r = self.fns[fi].ret.clone();
                    self.unify(&ret, &r, a.line)?;
                    branches.push((fi, n));
                    self.facts.spawns.push((self.cur_fi, fi, Vec::new(), r.clone()));
                }
                let t = self.tmp(ret.clone());
                // The branch names are operands (one each) before the first attempt of the call.
                self.tk(branches.len());
                let k = self.new_state();
                self.emit(format!("R{}: ;", k));
                self.tk(1);
                self.emit("if (!rt_race_active()) {".to_string());
                self.emit(format!("rt_race_start({});", branches.len()));
                for (i, (fi, n)) in branches.iter().enumerate() {
                    let pf = self.site("frame", line, n);
                    let pt = self.site("task", line, n);
                    if pf.is_some() || pt.is_some() {
                        self.emit(format!("RT_AT({}); {{ rt_fhdr* fr_ = (rt_fhdr*){}_new(); RT_AT({}); rt_race_set({}, rt_spawn(\"{}\", fr_)); RT_AT(0); }}",
                            pf.unwrap_or(0), self.cnames[*fi], pt.unwrap_or(0), i, n));
                    } else {
                        self.emit(format!("rt_race_set({}, rt_spawn(\"{}\", (rt_fhdr*){}_new()));", i, n, self.cnames[*fi]));
                    }
                }
                // Lane 928 (B-2270): the losers of a race and the branches of a cancelled racer have no handle binding; their results are freed
                // through the race's drop (`rt_race_drop`), and the winner is moved out by its join (`rt_result_copy` disarms it).
                if let Some(d) = self.handle_drop(&Ty::Handle(Box::new(ret.clone())))? {
                    self.emit(format!("rt_race_drop({});", d));
                }
                self.emit("rt_race_block();".to_string());
                self.emit(format!("f->h.state = {}; return RT_SUSP;", k));
                self.emit("}".to_string());
                self.emit(format!(
                    "{{ int64_t w = rt_race_step(); if (w < 0) {{ f->h.state = {}; return RT_SUSP; }} rt_result_copy(w, &{}, sizeof {}); }}",
                    k, t, t
                ));
                Ok((t, ret))
            }
            "Ok" | "Err" => {
                if args.len() != 1 {
                    return unsup(&format!("`{}` with other than one argument", name), line);
                }
                let (p, t) = self.expr_cs(&args[0])?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                // A Result that holds a handle is read by `?` without being consumed: its handles may be copies (lane 134).
                if self.holds_handle(&t) {
                    self.fx.handle_shared = true;
                }
                let other = self.fresh();
                let rty = if name == "Ok" {
                    Ty::Res(Box::new(other), Box::new(t.clone()))
                } else {
                    Ty::Res(Box::new(t.clone()), Box::new(other))
                };
                let r = self.tmp(rty.clone());
                self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
                if name == "Ok" {
                    self.emit(format!("{r}.tag = 0; {r}.u.ok = {p};", r = r, p = p));
                } else {
                    self.emit(format!("{r}.tag = 1; {r}.u.err = {p};", r = r, p = p));
                }
                let c = self.retain_code(&t, &p);
                if !c.is_empty() {
                    self.emit(c);
                }
                Ok((r, rty))
            }
            "Some" => {
                if args.len() != 1 {
                    return unsup("`Some` with other than one argument", line);
                }
                let (p, t) = self.expr_cs(&args[0])?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                // An Option that holds a handle: the same (lane 134).
                if self.holds_handle(&t) {
                    self.fx.handle_shared = true;
                }
                let oty = Ty::Opt(Box::new(t.clone()));
                let r = self.tmp(oty.clone());
                if matches!(self.shallow(&t), Ty::Var(_)) && !self.group.is_empty() {
                    let c = self.ph_arg('S', oty.clone(), format!("{}\u{3}{}", r, p));
                    self.emit(c);
                } else if self.is_node(&t) {
                    // The niche (L4): Some(node) is the pointer.
                    self.emit(format!("{r} = {p};", r = r, p = p));
                } else {
                    self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
                    self.emit(format!("{r}.tag = 1; {r}.some = {p};", r = r, p = p));
                }
                let c = self.retain_code(&t, &p);
                if !c.is_empty() {
                    self.emit(c);
                }
                Ok((r, oty))
            }
            "None" => {
                if !args.is_empty() {
                    return unsup("`None` with arguments", line);
                }
                self.tk(1);
                let oty = Ty::Opt(Box::new(self.fresh()));
                let r = self.tmp(oty.clone());
                self.emit(format!("memset(&{r}, 0, sizeof {r});", r = r));
                Ok((r, oty))
            }
            // `own(x)` changes a borrow to an owned value; the run-time value is the same (R-OWN-6).
            "own" => {
                if args.len() != 1 {
                    return unsup("own with other than one argument", line);
                }
                let r = self.expr_mv(&args[0])?;
                if r.1 == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                Ok(r)
            }
            // Lane 342 (D1): the wrapper is erased; wrapping and the raw unwrap are the value itself (no call, no helper, no allocation).
            "classify" | "__cls_unwrap" => {
                if args.len() != 1 {
                    return unsup("classify with other than one argument", line);
                }
                let r = self.expr_mv(&args[0])?;
                if r.1 == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                Ok(r)
            }
            "raw_input" => {
                if args.len() != 1 {
                    return unsup("raw_input with other than one argument", line);
                }
                // Lane 350 (D2): `raw_input(s)` returns its argument. A name stays pinned (the value may go anywhere, and a decoded view
                // points into it); a producer's count passes through (`cs_owned_kind`).
                let r = self.expr_mv(&args[0]);
                let (p, t) = r?;
                self.unify(&t, &Ty::Str, line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                Ok((p, Ty::Str))
            }
            "now" => {
                if !args.is_empty() {
                    return unsup("now with arguments", line);
                }
                self.tk(1);
                let t = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{} = rt_now();", t));
                Ok((t, Ty::Int(IntTy::Int)))
            }
            "wall_clock_ms" | "monotonic_ms" => {
                if !args.is_empty() {
                    return unsup("wall_clock_ms and monotonic_ms with arguments", line);
                }
                self.tk(1);
                let t = self.tmp(Ty::Int(IntTy::Int));
                let f = if name == "wall_clock_ms" { "rt_wall_clock_ms" } else { "rt_monotonic_ms" };
                self.emit(format!("{} = {}();", t, f));
                Ok((t, Ty::Int(IntTy::Int)))
            }
            "_par_threads" => {
                if !args.is_empty() {
                    return unsup("_par_threads with arguments", line);
                }
                self.uses_par_threads = true;
                self.tk(1);
                let t = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{} = rt_par_threads();", t));
                Ok((t, Ty::Int(IntTy::Int)))
            }
            "runtime_stat" => {
                if args.len() != 1 {
                    return unsup("runtime_stat with other than one argument", line);
                }
                let (p, t) = self.expr(&args[0])?;
                self.unify(&t, &Ty::Int(IntTy::Int), line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let r = self.tmp(Ty::Int(IntTy::Int));
                self.emit(format!("{} = rt_stat_get({});", r, p));
                Ok((r, Ty::Int(IntTy::Int)))
            }
            "disk_write" => {
                if args.len() != 1 {
                    return unsup("disk_write with other than one argument", line);
                }
                let (p, t) = self.expr(&args[0])?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                let f = self.ph('F', t);
                self.tk(1);
                self.emit("rt_sb_reset();".to_string());
                self.emit(format!("{}(&rt_sb, {});", f, p));
                self.emit("rt_disk_write();".to_string());
                Ok(self.unit())
            }
            "disk_sync" => {
                if !args.is_empty() {
                    return unsup("disk_sync with arguments", line);
                }
                self.tk(1);
                self.emit("rt_disk_sync();".to_string());
                Ok(self.unit())
            }
            "net_call" => {
                if args.len() != 1 {
                    return unsup("net_call with other than one argument", line);
                }
                let (p, t) = self.expr(&args[0])?;
                self.unify(&t, &Ty::Str, line)?;
                if t == Ty::Never {
                    return Ok((String::new(), Ty::Never));
                }
                self.tk(1);
                let rty = Ty::Res(Box::new(Ty::Str), Box::new(Ty::Str));
                let r = self.tmp(rty.clone());
                self.emit(format!("memset(&{r}, 0, sizeof {r}); {r}.tag = 0; {r}.u.ok = rt_net_call({p});", r = r, p = p));
                Ok((r, rty))
            }
            "retry" => match args.first().map(|a| &a.kind) {
                Some(ExprKind::Var(f)) if args.len() == 1 => {
                    let fi = self.fn_index(f, line)?;
                    self.tk(1);
                    self.call_user(fi, Vec::new(), Vec::new(), line)
                }
                _ => unsup("retry of something other than a function name", line),
            },
            n if n.starts_with("__rt_ctx_") || n.starts_with("__rt_drain_") || n.starts_with("__syncx_") => {
                self.call_syncx_ctx_intrinsic(n, args, line)
            }
            _ => match self.fn_idx.get(name).copied() {
                Some(fi) => {
                    let mut vals = Vec::new();
                    // A Bytes temporary passed to a borrow parameter belongs to nobody else: it is freed after the call, unless the
                    // call itself returns a borrow (117.298 A2: `peek(head(x))` lends `x`'s buffer).
                    let mut free_after = Vec::new();
                    for (i, a) in args.iter().enumerate() {
                        // A `var` argument is the caller's slot, passed by address (R-VAR-3). The checker names a binding.
                        if self.fns[fi].def.params.get(i).map_or(false, |p| p.ty.name == "var") {
                            let (place, t) = match &a.kind {
                                ExprKind::Var(n) => self.lookup(n).ok_or_else(|| format!("cgen: internal: unbound `{}`", n))?,
                                _ => return unsup("a `var` argument that is not a bare name", line),
                            };
                            let pt = self.fns[fi].params[i].clone();
                            self.unify(&t, &pt, line)?;
                            // Lane 540 (Opus validation, D1): a `var` parameter is the caller's counted slot, and the callee releases the value it
                            // overwrites. A slot that no counted holder registered (a late-typed `var o = None`, B-1530) was not retained by the
                            // statement that reads it (a `match` arm that binds a view of its payload), so the callee's release would free what
                            // the caller still reads: the value is pinned before the call, and the release is then a no-op.
                            // Lane 564: the pin stays only for an unregistered slot of kind `T` that is not late, because `var_rc` retains a late
                            // slot's read for every counted kind.
                            if !self.fx.cs_places.contains(&place) && !self.fx.cs_vars.contains(&place) && !self.fx.late_vars.contains(&place) && self.cs_kind(&pt).is_some_and(|k| k.contains('T')) {
                                self.cs_emit('p', &place, &pt);
                            }
                            vals.push((format!("&{}", place), pt));
                            continue;
                        }
                        // A borrowed argument is read, not moved (R-OWN-2).
                        let borrowed = self.fns[fi].def.params.get(i).map_or(false, |p| p.ty.name == "borrow");
                        let n_free = free_after.len();
                        if borrowed {
                            self.fx.read_tail = Some(self.fx.scopes.len());
                            // Lane 486 (D3, 471a FINDING 3): a block, `if`, `match`, `arena` or `with` argument of a `borrow` parameter that
                            // holds a buffer is handed the take-out flag for its tails, as a `let` value is (`Stmt::Let`): a tail that is a field
                            // of a call result takes the field out of the call result, whose temporary its block releases, and the value is
                            // freed once after the call. A tail of any other kind is counted and keeps today's answer.
                            let pt = self.shallow(&self.fns[fi].params[i].clone());
                            let wraps = matches!(a.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Arena { .. } | ExprKind::With { .. });
                            let take = wraps && (pt == Ty::Bytes || matches!(pt, Ty::Vec(_)));
                            let saved_cf = (self.fx.call_field_leaves, self.fx.call_field_taken);
                            (self.fx.call_field_leaves, self.fx.call_field_taken) = (0, 0);
                            self.fx.take_call_field = take;
                            let ret_borrow = self.fns[fi].def.ret.as_ref().map_or(false, |r| r.name == "borrow");
                            let r = self.expr_ro(a, false);
                            self.fx.take_call_field = false;
                            let call_owner = take && self.fx.call_field_leaves > 0 && self.fx.call_field_taken == self.fx.call_field_leaves;
                            (self.fx.call_field_leaves, self.fx.call_field_taken) = saved_cf;
                            let (p, t) = r?;
                            if t == Ty::Never {
                                return Ok((String::new(), Ty::Never));
                            }
                            let fresh_borrow_arg = (wraps || matches!(a.kind, ExprKind::Field { .. }))
                                && (self.is_fresh_yield(a) || self.fresh_with_yield(a) || self.fx.fresh_fields.contains(&p));
                            if call_owner && is_temp_name(&p) && self.shallow(&t) == Ty::Bytes {
                                free_after.push(p.clone());
                            } else if call_owner && is_temp_name(&p) && matches!(self.shallow(&t), Ty::Vec(_)) {
                                free_after.push(self.vec_entry(&p, &t));
                            } else if matches!(self.shallow(&t), Ty::Vec(_)) && is_temp_name(&p) && self.fresh_vec(a) {
                                free_after.push(self.vec_entry(&p, &t));
                            } else if self.fresh_field_arg(a, &p) && self.shallow(&t) == Ty::Bytes {
                                // Lane 493 (D1): see `fresh_field_arg`; freed after the call, as a Bytes call result is.
                                free_after.push(p.clone());
                            } else if self.fresh_field_arg(a, &p) && matches!(self.shallow(&t), Ty::Vec(_)) {
                                free_after.push(self.vec_entry(&p, &t));
                            } else if (self.owned_call(a) || self.fx.owned_try_ok.contains(&p)) && self.shallow(&t) == Ty::Bytes && is_temp_name(&p) && !ret_borrow {
                                free_after.push(p.clone());
                            } else if self.shallow(&t) == Ty::Bytes && is_temp_name(&p) && self.is_fresh_yield(a) {
                                // B-683: a block, `if` or `match` that yields an owned buffer (its local moved out as the tail).
                                free_after.push(p.clone());
                            } else if (self.owned_call(a)
                                // Lane 925 (B-2158, B-2246, B-2286): a field handed on from a call result (`fresh_fields`), or an owned `with`
                                // value, lent to a callee that does not return a borrow is freed after the call (the lane 886 frame keeps it
                                // for a later `?` or `return`, and frees it in the frame drop on cancel).
                                || ((self.fx.owned_try_ok.contains(&p) || fresh_borrow_arg) && !ret_borrow))
                                && is_temp_name(&p)
                            {
                                // Lane 510 (D1, B-1350, B-1347): a block, `if` or `match` whose every tail is an owned value the construct
                                // made (a local moved out by the tail, a call result, a field taken out of a node bound inside it) is
                                // freed once after the call, as a call result is. Not when the callee returns a `borrow`: its result may
                                // point into this value (`keepR({ let r = R { .. }; r })`, which the checker accepts for a record and a
                                // `Result`), so the value is kept as the base keeps it (validator finding: a heap-use-after-free).
                                if let Some(m) = self.res_mask(&t) {
                                    free_after.push(format!("res:{}:{}", m, p));
                                } else if self.dyn_owned(&t) {
                                    let h = self.helper('Y', &t)?;
                                    free_after.push(format!("dyn:{}:{}", h, p));
                                }
                            } else if ret_borrow
                                && (fresh_borrow_arg || self.fx.owned_try_ok.contains(&p) || (self.fresh_literal(a) && !self.is_dyn_wrapper(&t) && self.dyn_owned(&t)))
                                && is_temp_name(&p)
                            {
                                // B-1886: a borrow-returning callee registers this temporary as a statement-scoped `borrow_temp`,
                                // released by `flush_temps` / `split_kept` unless a `let`/`var` keeps its borrowable result.
                                let entry = if self.shallow(&t) == Ty::Bytes {
                                    Some(p.clone())
                                } else if let Some(m) = self.res_mask(&t) {
                                    Some(format!("res:{}:{}", m, p))
                                } else if self.dyn_owned(&t) {
                                    let h = self.helper('Y', &t)?;
                                    Some(format!("dyn:{}:{}", h, p))
                                } else {
                                    None
                                };
                                if let Some(e) = entry {
                                    self.own_place(&e);
                                    self.fx.borrow_temps.insert(e);
                                }
                            } else if self.fresh_literal(a) && is_temp_name(&p) && !self.is_dyn_wrapper(&t) && self.dyn_owned(&t) {
                                // Lane 516 (505x FINDING 1): a struct literal or an enum variant given to a `borrow` parameter (the temporary
                                // receiver of a `borrow self` method too) is a fresh owner nothing else names: its fields were moved in or built
                                // in place. The callee only reads it, so it is freed once by tag after the call, as a call result is. A lane 120
                                // node is not `dyn_owned` (its count release frees it), and a name is not a literal (the scope end frees it). A
                                // lowered `Trait$dyn` variant (lane 507) may wrap a lent named value, not a fresh one: it keeps today's answer.
                                let h = self.helper('Y', &t)?;
                                free_after.push(format!("dyn:{}:{}", h, p));
                            }
                            // Lane 886 (B-1929, B-2046, B-1974): a temporary freed after the call is the frame's from the moment it exists: a later
                            // operand that leaves by `?` or `return` frees it (the owned stack), and a riverflow cancelled inside a suspending callee
                            // frees it with its frame (`all_owned`). `call_user` takes the entry off the owned stack once the call has freed it.
                            if free_after.len() > n_free {
                                let e = free_after[n_free].clone();
                                self.own_place(&e);
                            }
                            if matches!(a.kind, ExprKind::Var(_)) {
                                self.fx.borrow_var_temps.insert(p.clone());
                            }
                            vals.push((p, t));
                        } else {
                            // Lane 350 (D2): a counted argument is lent for the call (the callee borrows its parameter and
                            // retains what it keeps); an owned one is released with the statement.
                            let (p, t) = self.expr_ro(a, true)?;
                            if t == Ty::Never {
                                return Ok((String::new(), Ty::Never));
                            }
                            vals.push((p, t));
                        }
                    }
                    // Lane 541: a `var` argument is a `TakeVar` of the interpreter, run after every argument is evaluated.
                    let taken = args.iter().enumerate().filter(|(i, _)| self.fns[fi].def.params.get(*i).map_or(false, |p| p.ty.name == "var")).count();
                    if taken > 0 {
                        self.tk(taken);
                    }
                    self.tk(1);
                    self.call_user(fi, vals, free_after, line)
                }
                None => unsup(&format!("builtin `{}`", name), line),
            },
        }
    }

    /// Lane 065 K1 (defensive): counted temporaries registered while a tail call's arguments were evaluated are
    /// released before the jump, since their statement-end release would sit after it and never run. tailcall.rs
    /// (and the temporaries of an enclosing `match` scrutinee, which live until the match ends) are the only entries a
    /// lowered call may find owned; anything else is an internal error.
    fn release_temps_before_jump(&mut self, line: usize) -> R<()> {
        let temps: Vec<String> = self.fx.owned.iter().filter(|e| e.starts_with("rct:") || e.starts_with("cst:")).cloned().collect();
        for e in temps.iter().rev() {
            let c = release(e);
            self.emit(c);
        }
        // Lane 065 B1: the decision to lower is tailcall.rs's alone (a function of the syntax and the types). Anything
        // still owned here that is not a counted temporary would be skipped by the jump: that is a compiler bug, never
        // a reason to fall back to an ordinary call. Lane 927: the `tco_i` slots of the Str parameters are released by
        // `tail_self_call` after this call, so they are not an error here.
        let tco: Vec<String> = self.fx.tco.iter().flatten().map(|l| format!("cs:S:{}", l)).collect();
        if let Some(e) = self.fx.owned.iter().find(|e| !e.starts_with("rct:") && !e.starts_with("cst:") && !tco.contains(e)) {
            return unsup(&format!("internal: tail call accepted by tailcall.rs while `{}` is still owned", e), line);
        }
        Ok(())
    }

    /// R-TCE-1: a self call in tail position. The new arguments are evaluated into temporaries first (so `f(b, a)`
    /// swaps), then assigned to the parameters, then control jumps to the body start. No frame is pushed.
    /// Lane 905 (B-2011), lane 927 (B-2212): `Some((place, Str))` when `e` is a bare non-`var` `Str` parameter of the current function,
    /// by value or borrow, or `own` of one. Used only to recognise the forward of a slot's own parameter (`tail_self_call`).
    fn fwd_str_param(&mut self, e: &'a Expr) -> Option<(String, Ty)> {
        let inner = match &e.kind {
            ExprKind::Call { name, args, .. } if name == "own" && args.len() == 1 && !self.fn_idx.contains_key(name) => &args[0],
            _ => e,
        };
        let ExprKind::Var(name) = &inner.kind else { return None };
        let (place, ty) = self.lookup(name)?;
        if self.shallow(&ty) != Ty::Str {
            return None;
        }
        let is_param = self.fx.params.iter().any(|(_, b, v)| *b == place && !*v);
        is_param.then(|| (place, Ty::Str))
    }

    fn tail_self_call(&mut self, name: &'a str, args: &'a [Expr], line: usize, extra: usize) -> R<(String, Ty)> {
        let fi = self.cur_fi;
        let def: &'a FnDef = self.fns[fi].def;
        let params = self.fns[fi].params.clone();
        if name != def.name || params.len() != args.len() {
            return unsup(&format!("internal: tail call of `{}` out of place", name), line);
        }
        let mut temps = Vec::new();
        // Lane 927 (B-2209, B-2214): the new buffers of the Str parameters that are not forwarded in place, and their `tco_i` slots.
        let mut taken: Vec<(String, String)> = Vec::new();
        for (i, ((a, p), pt)) in args.iter().zip(def.params.iter()).zip(params.iter()).enumerate() {
            self.fx.read_tail = (p.ty.name == "borrow").then(|| self.fx.scopes.len());
            if let Some(slot) = self.fx.tco.get(i).cloned().flatten() {
                // The parameter's own place: an argument that is this parameter, forwarded (or `own` of it), copies in place and keeps
                // the count `tco_i` holds. Any other argument gets a count of its own (`expr_cs_with`, a retain for a borrowed value).
                let bare = format!("{}{}", self.pre(), self.fx.params[i].1);
                let same = self.fwd_str_param(a).filter(|(pl, _)| *pl == bare);
                let (v, t) = match same {
                    Some(r) => {
                        self.fx.read_tail = None;
                        r
                    }
                    None => self.expr_cs_with(a, p.ty.name != "borrow")?,
                };
                self.unify(&t, pt, line)?;
                if t == Ty::Never {
                    self.fx.read_tail = None;
                    return Ok((String::new(), Ty::Never));
                }
                let tmp = self.tmp(pt.clone());
                self.emit(format!("{} = {};", tmp, v));
                if v != bare {
                    taken.push((slot, tmp.clone()));
                }
                temps.push(tmp);
                continue;
            }
            if p.ty.name == "borrow" && self.cs_kind(pt).is_some() {
                // A borrow slot of another counted kind is read as a lent value (no grant to a name, no pin of a fresh one).
                let (v, t) = self.expr_ro(a, false)?;
                self.unify(&t, pt, line)?;
                if t == Ty::Never {
                    self.fx.read_tail = None;
                    return Ok((String::new(), Ty::Never));
                }
                let tmp = self.tmp(pt.clone());
                self.emit(format!("{} = {};", tmp, v));
                temps.push(tmp);
                continue;
            }
            // A `var` parameter or a parameter that holds no counted Str (`tco` is None): read as before lane 927.
            let (v, t) = if p.ty.name == "borrow" {
                self.expr(a)?
            } else if p.ty.name != "var" && self.has_chan(pt) && self.cs_kind(pt).is_some() {
                self.expr_ro(a, true)?
            } else {
                self.expr_mv(a)?
            };
            self.unify(&t, pt, line)?;
            if t == Ty::Never {
                self.fx.read_tail = None;
                return Ok((String::new(), Ty::Never));
            }
            let tmp = self.tmp(pt.clone());
            self.emit(format!("{} = {};", tmp, v));
            temps.push(tmp);
        }
        self.facts.calls.push((self.cur_fi, fi));
        self.release_temps_before_jump(line)?;
        // Lane 927: every retain above came before these releases, so a swap or a duplicate of a buffer is safe. The previous
        // buffer of each replaced parameter is released by its slot, which then owns the new buffer (one count, as the parameter).
        for (slot, tmp) in &taken {
            self.emit(format!("rt_str_release_slot(&{});", slot));
            self.emit(format!("{} = {};", slot, tmp));
        }
        let bares: Vec<String> = self.fx.params.iter().map(|(_, b, _)| b.clone()).collect();
        for (bare, tmp) in bares.iter().zip(temps.iter()) {
            self.emit(format!("{} = {};", bare, tmp));
        }
        self.owe(extra);
        self.tk(1);
        self.emit("goto tc_top;".to_string());
        self.fx.tail_used = true;
        let ret = self.fns[fi].ret.clone();
        let t = self.tmp(ret.clone());
        Ok((t, ret))
    }

    /// Lane 065, probe (e): a call to another function of the caller's call-cycle group in tail position. The
    /// arguments are evaluated into temporaries, then `__attribute__((musttail)) return callee(...)` reuses the caller's
    /// frame (gcc rejects the attribute when the shape does not fit; tailcall.rs admits only shapes it accepts).
    fn mutual_tail_call(&mut self, name: &'a str, args: &'a [Expr], line: usize, extra: usize) -> R<(String, Ty)> {
        let fi = self.fn_index(name, line)?;
        let params = self.fns[fi].params.clone();
        let ret = self.fns[fi].ret.clone();
        if self.fns[fi].sm || params.len() != args.len() {
            return unsup(&format!("internal: mutual tail call of `{}` out of place", name), line);
        }
        let mut temps = Vec::new();
        for ((a, pt), p) in args.iter().zip(params.iter()).zip(self.fns[fi].def.params.iter()) {
            // A self call may forward a borrowed parameter (a pointer into the caller's caller, not into this frame).
            self.fx.read_tail = (p.ty.name == "borrow").then(|| self.fx.scopes.len());
            let (v, t) = if p.ty.name == "borrow" {
                self.expr(a)?
            } else if p.ty.name != "var" && self.has_chan(pt) && self.cs_kind(pt).is_some() {
                self.expr_ro(a, true)?
            } else {
                self.expr_mv(a)?
            };
            self.unify(&t, pt, line)?;
            if t == Ty::Never {
                self.fx.read_tail = None;
                return Ok((String::new(), Ty::Never));
            }
            let tmp = self.tmp(pt.clone());
            self.emit(format!("{} = {};", tmp, v));
            temps.push(tmp);
        }
        self.facts.calls.push((self.cur_fi, fi));
        self.release_temps_before_jump(line)?;
        // The plain call this replaces counts one operation (interp.rs), so the deadline agrees in both engines.
        self.owe(extra);
        self.tk(1);
        let cname = self.cnames[fi].clone();
        self.emit(format!("__attribute__((musttail)) return {}({});", cname, temps.join(", ")));
        let t = self.tmp(ret.clone());
        Ok((t, ret))
    }

    /// A call of a user function with evaluated arguments. A state machine is entered by pushing its
    /// frame and returning to the scheduler's run loop; the callee's result is read after resumption.
    fn call_user(&mut self, fi: usize, args: Vec<(String, Ty)>, free_after: Vec<String>, line: usize) -> R<(String, Ty)> {
        let name = self.fns[fi].def.name.clone();
        let params = self.fns[fi].params.clone();
        if params.len() != args.len() {
            return unsup(&format!("call of `{}` with {} arguments", name, args.len()), line);
        }
        for ((_, at), pt) in args.iter().zip(params.iter()) {
            self.unify(at, pt, line)?;
        }
        self.facts.calls.push((self.cur_fi, fi));
        let ret = self.fns[fi].ret.clone();
        // Function entry is a cancellation point (R-CAN-2). Only a state machine can have cancelled itself.
        // Run BEFORE retaining for the callee and unwind/release any owned arguments (or fresh `borrow`
        // resource temporaries) moved or constructed for this call (B-2297 / RT2-04).
        if self.fx.sm {
            let mut cleanup = Vec::new();
            for (i, (p, t)) in args.iter().enumerate() {
                let pn = self.fns[fi].def.params.get(i).map(|q| q.ty.name.clone()).unwrap_or_default();
                if pn == "var" {
                    continue;
                }
                let is_borrow = pn == "borrow";
                let skip_borrow_res = is_borrow && self.fx.borrow_var_temps.remove(p);
                if !skip_borrow_res {
                    let nparts = self.node_res_parts(p, t);
                    if !nparts.is_empty() {
                        let in_all_owned = self.is_rc(t) && self.fx.all_owned.iter().any(|e| entry_place(e) == p);
                        for (j, (ne, tag_opt, _, k)) in nparts.iter().enumerate() {
                            let ser = format!("rt_ser_{}_{}_", i, j);
                            let init = match tag_opt {
                                Some(tag) => format!("int64_t {ser} = ({p}.tag == {tag} && {ne} != NULL) ? (*{ne}).f_rt_serial : 0;"),
                                None => format!("int64_t {ser} = ({ne} != NULL) ? (*{ne}).f_rt_serial : 0;"),
                            };
                            cleanup.push(init);
                            if in_all_owned {
                                let ret_c = self.retain_code(t, p);
                                if !ret_c.is_empty() {
                                    cleanup.push(format!("if ({ser} != 0) {{ {ret_c} }}"));
                                }
                            }
                            cleanup.push(repush_slot_stmt(None, ne, &ser, *k));
                        }
                    } else {
                        for (cond, val, ser, k) in self.resource_slot_specs(p, t) {
                            cleanup.push(repush_slot_stmt(cond.as_deref(), &val, &ser, k));
                        }
                    }
                }
                if !is_borrow && self.resource_of(t).is_none() && self.opt_res_of(t).is_none() {
                    if matches!(self.shallow(t), Ty::Bytes) {
                        cleanup.push(release(p));
                    } else if matches!(self.shallow(t), Ty::Vec(_)) {
                        let ve = self.vec_entry(p, t);
                        cleanup.push(release(&ve));
                    } else if matches!(self.shallow(t), Ty::Handle(_)) {
                        self.fx.hs_used = true;
                        cleanup.push(format!("if (!RT_HS_{}_) {{ rt_detach({p}); {p} = 0; }}", self.fx.hs));
                    } else if let Some(m) = self.res_mask(t) {
                        cleanup.push(release(&format!("res:{m}:{p}")));
                    } else if self.dyn_owned(t) {
                        let h = self.helper('Y', t)?;
                        cleanup.push(format!("{h}(&{p}, 1);"));
                    }
                }
            }
            if cleanup.is_empty() {
                self.emit("if (rt_forced(rt_cur)) { rt_begin_unwind(); return RT_UNWOUND; }".to_string());
            } else {
                self.emit(format!("if (rt_forced(rt_cur)) {{ {} rt_begin_unwind(); return RT_UNWOUND; }}", cleanup.join(" ")));
            }
        }
        // A counted argument is given to the callee with a count of its own (the callee releases its parameter), unless
        // the parameter is borrowed or a `var` slot.
        if !self.group.is_empty() {
            for (i, (p, t)) in args.iter().enumerate() {
                let pn = self.fns[fi].def.params.get(i).map(|q| q.ty.name.clone()).unwrap_or_default();
                if pn != "borrow" && pn != "var" {
                    let r = self.retain_code(t, p);
                    if !r.is_empty() {
                        self.emit(r);
                    }
                }
            }
        }
        let argstr = args.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>().join(", ");
        let cname = self.cnames[fi].clone();
        if !self.fns[fi].sm {
            self.plain_called.insert(fi);
            self.plain_edges.insert((self.cur_fi, fi));
            let t = self.tmp(ret.clone());
            if self.fx.ticks && self.towes.contains(&name) {
                // The chain of tail calls this call starts owes the operations its callers would have run after it.
                self.owed_used = true;
                self.emit(format!("{{ int64_t owed_ = tc_owed; tc_owed = 0; {} = {}({}); rt_tick(tc_owed); tc_owed = owed_; }}", t, cname, argstr));
            } else {
                self.emit(format!("{} = {}({});", t, cname, argstr));
            }
            let keep_clean = self.fx.sm || self.plain_needs_clean(self.cur_fi);
            for p in &free_after {
                // Empties bare Bytes places as well (`release`) when plain cleanup frames also drop `all_owned` on failure (B-2298).
                self.emit(if keep_clean || p.starts_with("res:") || p.starts_with("dyn:") || p.starts_with("vec:") || p.starts_with("vcs:") { release(p) } else { format!("rt_bytes_free({});", p) });
                self.disown_after(p);
            }
            self.reg_temp(&t, &ret);
            return Ok((t, ret));
        }
        self.require_sm(&format!("call of `{}`", name), line)?;
        let k = self.new_state();
        let ps = self.site("frame", line, &name);
        self.at(ps);
        self.emit(format!("f->h.child = (rt_fhdr*){}_new({});", cname, argstr));
        self.at_end(ps);
        self.emit("rt_push_child(f->h.child);".to_string());
        if direct_calls_on() && self.sm_height.get(fi).map_or(false, |&h| h <= DIRECT_CALL_DEPTH) {
            // Lane 285 D1: the callee's step runs here, on its frame, which sits on the task's frame stack (so a cancel, an
            // unwind or an abandon finds and frees it, D3). The resume state is stored negated: it says "this frame waits on
            // the frame above it in a direct call". On a suspend (or a deeper `RT_CALL`) the caller returns at once; later
            // `rt_run_task` resumes the lowest frame of such a run, which comes back to `R<k>` here and calls the callee's step
            // again (the callee resumes at its own state), so one task step is one dispatch however deep the chain is. After
            // `RT_UNWOUND` every frame of the task, this one included, is gone: nothing reads `f`. On `RT_RET` the caller pops
            // the callee (as `rt_run_task` does) and goes on in the same step.
            self.fx.direct_resumes.push(k);
            self.emit(format!("f->h.state = -{};", k));
            self.emit(format!("R{}: ;", k));
            self.emit(format!("{{ int rt_r = {}_step(f->h.child); if (rt_r != RT_RET) return rt_r; rt_tasks[rt_cur]->nframes--; }}", cname));
        } else {
            self.emit(format!("f->h.state = {}; return RT_CALL;", k));
            self.emit(format!("R{}: ;", k));
        }
        // The callee's result sits at `h.ret` (set by `f_new`), so the caller needs no frame layout.
        let t = self.tmp(ret.clone());
        let ct = self.ph('C', ret.clone());
        self.emit(format!("{} = *({}*)f->h.child->ret;", t, ct));
        // The callee's frame type is known here: its size makes the free a push onto a constant class (lane 285 D4). A split
        // build may hold the callee in another chunk, where its frame type is incomplete: the generic free reads the size.
        if self.split {
            self.emit("rt_frame_free(f->h.child);".to_string());
        } else {
            self.emit(format!("rt_frame_free_n(f->h.child, sizeof({}_frame));", cname));
        }
        for p in &free_after {
            // Lane 886: the frame's drop frees the entry too, so the place is emptied (a bare Bytes entry's release clears it).
            self.emit(release(p));
            self.disown_after(p);
        }
        self.reg_temp(&t, &ret);
        Ok((t, ret))
    }

    /// Lane 886: the call has freed the temporary `entry` it was given (`free_after`): it leaves the owned stack, where `call` put it so
    /// that a later operand's exit and a cancel inside the callee free it. The frame's drop list (`all_owned`) keeps it (a place that
    /// was emptied by the free is a no-op there).
    fn disown_after(&mut self, entry: &str) {
        if let Some(j) = self.fx.owned.iter().rposition(|e| e == entry) {
            self.fx.owned.remove(j);
        }
    }

    fn spawn(&mut self, name: &'a str, args: &'a [Expr], line: usize) -> R<(String, Ty)> {
        let fi = self.fn_index(name, line)?;
        if !self.fns[fi].sm {
            return unsup(&format!("internal: spawn target `{}` is not a state machine", name), line);
        }
        let params = self.fns[fi].params.clone();
        if params.len() != args.len() {
            return unsup(&format!("spawn of `{}` with {} arguments", name, args.len()), line);
        }
        let mut vals = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let pt = &params[i];
            let v = if self.cs_kind(pt).is_some() && self.has_chan(pt) {
                self.expr_ro(a, true)?
            } else {
                self.expr_mv(a)?
            };
            if v.1 == Ty::Never {
                return Ok((String::new(), Ty::Never));
            }
            vals.push(v);
        }
        for ((_, t), pt) in vals.iter().zip(params.iter()) {
            self.unify(t, pt, line)?;
        }
        self.tk(1);
        // A counted argument crosses to the new riverflow: it is shared (atomic counts from now on, R-SND-2, L2) and
        // counted for the frame, whose function releases it.
        if !self.group.is_empty() {
            for (i, (p, t)) in vals.clone().iter().enumerate() {
                let pn = self.fns[fi].def.params.get(i).map(|q| q.ty.name.clone()).unwrap_or_default();
                if pn != "borrow" && pn != "var" && self.maybe_rc(t) {
                    let h = self.ph('H', t.clone());
                    self.emit(format!("{}({});", h, p));
                    let r = self.retain_code(t, p);
                    self.emit(r);
                }
            }
        }
        let ret = self.fns[fi].ret.clone();
        self.facts.spawns.push((self.cur_fi, fi, vals.iter().map(|(_, t)| t.clone()).collect(), ret.clone()));
        let argstr = vals.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>().join(", ");
        let h = self.tmp(Ty::Handle(Box::new(ret.clone())));
        let pf = self.site("frame", line, name);
        let pt = self.site("task", line, name);
        if pf.is_some() || pt.is_some() {
            self.emit(format!("RT_AT({}); {{ rt_fhdr* fr_ = (rt_fhdr*){}_new({}); RT_AT({}); {} = rt_spawn(\"{}\", fr_); RT_AT(0); }}",
                pf.unwrap_or(0), self.cnames[fi], argstr, pt.unwrap_or(0), h, c_escape(name)));
        } else {
            self.emit(format!("{} = rt_spawn(\"{}\", (rt_fhdr*){}_new({}));", h, c_escape(name), self.cnames[fi], argstr));
        }
        // Lane 928 (B-2269): the result's drop is attached at the spawn, so a counted or Bytes-owning result nobody joins is freed (it was only
        // attached by a detach of a handle binding before, so a counted result or a race loser leaked).
        if let Some(d) = self.handle_drop(&Ty::Handle(Box::new(ret.clone())))? {
            self.emit(format!("rt_result_drop({}, {});", h, d));
        }
        // B-473: the new riverflow holds every channel passed directly or inside a non-owning wrapper until it finishes.
        for (p, t) in &vals {
            self.task_hold_chans(&h, p, t, &mut HashSet::new())?;
        }
        Ok((h, Ty::Handle(Box::new(ret))))
    }

    // ----- finishing -----

    /// Replace the placeholders of a body by the C names of their (now known) types.
    fn replace_refs(&mut self, text: &str) -> R<String> {
        let mut out = String::with_capacity(text.len());
        let mut parts = text.split('\u{1}');
        out.push_str(parts.next().unwrap_or(""));
        for part in parts {
            let end = part.find('\u{2}').ok_or_else(|| "cgen: internal: unterminated placeholder".to_string())?;
            let kind = part[..1].chars().next().unwrap_or('?');
            let idx: usize = part[1..end].parse().map_err(|_| "cgen: internal: bad placeholder".to_string())?;
            let ty = self.refs[idx].1.clone();
            let zt = self.zonk(&ty)?;
            let rep = match kind {
                // Late decisions about an `Option` (lane 120): the operand is `place` or `place\u{3}tag/payload`.
                'N' | 'M' | 'S' => {
                    let arg = self.ref_args.get(&idx).cloned().unwrap_or_default();
                    let (a, b) = arg.split_once('\u{3}').unwrap_or((arg.as_str(), ""));
                    let niche = self.is_niche(&zt);
                    match kind {
                        'N' => if niche { a.to_string() } else { format!("{}.some", a) },
                        'M' => match (niche, b) {
                            (true, "1") => format!("{} == NULL", a),
                            (true, _) => format!("{} != NULL", a),
                            (false, tag) => format!("{}.tag != {}", a, tag),
                        },
                        _ => if niche {
                            format!("{} = {};", a, b)
                        } else {
                            format!("memset(&{a}, 0, sizeof {a}); {a}.tag = 1; {a}.some = {b};", a = a, b = b)
                        },
                    }
                }
                // Lane 451 D2: a late Option payload (or channel element) must be inert, else the emission ends here.
                'K' => {
                    if self.inert(&zt, &mut HashSet::new()) {
                        String::new()
                    } else {
                        let l: usize = self.ref_args.get(&idx).and_then(|a| a.parse().ok()).unwrap_or(0);
                        return unsup("a late Option payload that owns a value is not supported here (annotate the type)", l);
                    }
                }
                'C' => self.cty(&zt)?,
                'F' | 'E' => self.helper(kind, &zt)?,
                // Counted values (lane 120): a node pointer is retained, released and shared by the runtime itself.
                'R' | 'L' | 'H' if !self.is_rc(&zt) => "RT_NOP".to_string(),
                'R' | 'L' | 'H' if self.is_ptr(&zt) => match kind {
                    'R' => "rt_retain".to_string(),
                    'L' => "RT_RELEASE_SLOT".to_string(),
                    _ => "rt_share".to_string(),
                },
                'R' | 'L' | 'H' => self.helper(kind, &zt)?,
                // The drop of a buffered channel element (lane 029c): NULL when the element owns no Bytes.
                'X' => {
                    if self.owns_bytes(&zt, &mut HashSet::new())? || self.is_rc(&zt) || self.has_chan(&zt) {
                        self.helper('X', &zt)?
                    } else {
                        "NULL".to_string()
                    }
                }
                'Z' => {
                    if self.is_rc(&zt)
                        || self.owns_bytes(&zt, &mut HashSet::new())?
                        || self.owns_resource(&zt, &mut HashSet::new())
                        || self.cs_kind(&zt).is_some()
                        || self.owns_cs_outside_nodes(&zt, &mut HashSet::new())?
                    {
                        self.helper('Z', &zt)?
                    } else {
                        "NULL".to_string()
                    }
                }
                _ => return Err("cgen: internal: unknown placeholder kind".to_string()),
            };
            out.push_str(&rep);
            out.push_str(&part[end + 1..]);
        }
        Ok(out)
    }

    /// Lane 451 D2: whether a zonked type owns nothing (no buffer, no counted node, no resource): numbers, flags, and records or
    /// enums made only of those. An unknown or cyclic-undecided type fails closed (false) unless it is a cycle already being checked.
    fn inert(&self, t: &Ty, seen: &mut HashSet<String>) -> bool {
        match t {
            Ty::Int(_) | Ty::Float | Ty::Bool | Ty::Unit | Ty::Never => true,
            Ty::Named(n) => {
                if self.is_node(t) || n.ends_with("$dyn") {
                    return false;
                }
                let ti = match self.types.get(n) {
                    Some(ti) => ti,
                    None => return false,
                };
                if ti.resource {
                    return false;
                }
                if !seen.insert(n.clone()) {
                    return true;
                }
                ti.fields.iter().map(|(_, ft)| ft).chain(ti.variants.iter().flat_map(|(_, v)| v.iter())).all(|x| match self.zonk(x) {
                    Ok(z) => self.inert(&z, seen),
                    Err(_) => false,
                })
            }
            _ => false,
        }
    }

    /// Whether a value of the type owns a Bytes buffer (directly or inside a result, record or variant).
    fn owns_bytes(&mut self, ty: &Ty, seen: &mut HashSet<String>) -> R<bool> {
        let ty = self.zonk(ty)?;
        Ok(match ty {
            Ty::Bytes | Ty::Vec(_) => true,
            Ty::Res(a, b) => self.owns_bytes(&a, seen)? || self.owns_bytes(&b, seen)?,
            Ty::Opt(a) => self.owns_bytes(&a, seen)?,
            // Lane 887 (B-1550, B-1915): the content of a `Cell` is owned by the holder (a holder of an owned cell is `unique`).
            Ty::Cell(a) => self.owns_bytes(&a, seen)?,
            Ty::Named(n) => {
                if !seen.insert(n.clone()) {
                    return Ok(false);
                }
                let (fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(false),
                };
                let mut found = false;
                for (_, ft) in &fields {
                    found = found || self.owns_bytes(ft, seen)?;
                }
                for (_, vt) in &variants {
                    for x in vt {
                        found = found || self.owns_bytes(x, seen)?;
                    }
                }
                found
            }
            _ => false,
        })
    }

    /// Whether a value of the type owns a Bytes buffer that no node owns: `owns_bytes` without descending into a node
    /// pointer or the niche option of one (node glue frees the buffers of a node, `rc_drop_*`).
    fn owns_bytes_outside_nodes(&mut self, ty: &Ty, seen: &mut HashSet<String>) -> R<bool> {
        let ty = self.zonk(ty)?;
        if self.is_ptr(&ty) {
            return Ok(false);
        }
        Ok(match ty {
            Ty::Bytes | Ty::Vec(_) => true,
            Ty::Res(a, b) => self.owns_bytes_outside_nodes(&a, seen)? || self.owns_bytes_outside_nodes(&b, seen)?,
            Ty::Opt(a) => self.owns_bytes_outside_nodes(&a, seen)?,
            Ty::Cell(a) => self.owns_bytes_outside_nodes(&a, seen)?,
            Ty::Named(n) => {
                if !seen.insert(n.clone()) {
                    return Ok(false);
                }
                let (fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(false),
                };
                let mut found = false;
                for (_, ft) in &fields {
                    found = found || self.owns_bytes_outside_nodes(ft, seen)?;
                }
                for (_, vt) in &variants {
                    for x in vt {
                        found = found || self.owns_bytes_outside_nodes(x, seen)?;
                    }
                }
                found
            }
            _ => false,
        })
    }

    /// B-1945: whether a value of the type owns a counted `Str` (directly or inside a result, option, record, or variant) outside any node pointer.
    fn owns_cs_outside_nodes(&mut self, ty: &Ty, seen: &mut HashSet<String>) -> R<bool> {
        let ty = self.zonk(ty)?;
        if self.is_ptr(&ty) {
            return Ok(false);
        }
        Ok(match ty {
            Ty::Str | Ty::Chan(_) => true,
            Ty::Res(a, b) => self.owns_cs_outside_nodes(&a, seen)? || self.owns_cs_outside_nodes(&b, seen)?,
            Ty::Opt(a) => self.owns_cs_outside_nodes(&a, seen)?,
            Ty::Named(n) => {
                if !seen.insert(n.clone()) {
                    return Ok(false);
                }
                let (fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(false),
                };
                let mut found = false;
                for (_, ft) in &fields {
                    found = found || self.owns_cs_outside_nodes(ft, seen)?;
                }
                for (_, vt) in &variants {
                    for x in vt {
                        found = found || self.owns_cs_outside_nodes(x, seen)?;
                    }
                }
                found
            }
            _ => false,
        })
    }

    /// C statements that free every Bytes buffer inside the value `e` of type `ty`.
    fn drop_code(&mut self, ty: &Ty, e: &str, out: &mut String) -> R<()> {
        self.drop_code_in(ty, e, out, &mut Vec::new())
    }

    /// `drop_code` with the type names of the current path (lane 455, D2, B-898): a type entered a second time is a recursive type
    /// that the by-tag walk would follow without end (a lane 120 node is released by its count, never by this walk), so the walk
    /// refuses it instead of appending C text at every level.
    fn drop_code_in(&mut self, ty: &Ty, e: &str, out: &mut String, path: &mut Vec<String>) -> R<()> {
        let ty = self.zonk(ty)?;
        if !self.owns_bytes(&ty, &mut HashSet::new())? && !self.owns_cs_outside_nodes(&ty, &mut HashSet::new())? {
            return Ok(());
        }
        match ty {
            Ty::Bytes => out.push_str(&format!("    rt_bytes_free({});\n", e)),
            Ty::Str => out.push_str(&format!("    rt_str_release_slot(&{});\n", e)),
            Ty::Chan(_) => out.push_str(&format!("    {}\n", cs_code('d', "H", e))),
            Ty::Vec(elem) => {
                if let Some(k) = self.cs_kind(&elem) {
                    let d = cs_code('d', &k, &format!("{}.data[i_]", e));
                    out.push_str(&format!("    if ({e}.data != NULL) {{ for (size_t i_ = 0; i_ < {e}.len; i_++) {{ {d} }} if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL; }}\n", e = e, d = d));
                } else {
                    out.push_str(&format!("    if ({e}.data != NULL) {{ if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL; }}\n", e = e));
                }
            }
            Ty::Opt(a) => {
                out.push_str(&format!("    if ({}.tag == 1) {{\n", e));
                self.drop_code_in(&a, &format!("{}.some", e), out, path)?;
                out.push_str("    }\n");
            }
            // Lane 887 (option D, DECISIONS 117.445): the content of a Cell box is freed by the arena that owns the box, with the
            // arena (`cell_drop_fn`), never by the holder's drop: a copy of the holder may still read it. Nothing to free here.
            Ty::Cell(_) => {}
            Ty::Res(a, b) => {
                out.push_str(&format!("    if ({}.tag == 0) {{\n", e));
                self.drop_code_in(&b, &format!("{}.u.ok", e), out, path)?;
                out.push_str("    } else {\n");
                self.drop_code_in(&a, &format!("{}.u.err", e), out, path)?;
                out.push_str("    }\n");
            }
            Ty::Named(n) => {
                let (is_enum, fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.is_enum, ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(()),
                };
                if path.contains(&n) {
                    return Err(format!("cgen: unsupported: a recursive type reached by the by-tag drop ({})", n));
                }
                path.push(n);
                if is_enum {
                    for (vi, (_, ptys)) in variants.iter().enumerate() {
                        let mut inner = String::new();
                        for (j, pt) in ptys.iter().enumerate() {
                            self.drop_code_in(pt, &format!("{}.u.v{}.a{}", e, vi, j), &mut inner, path)?;
                        }
                        if !inner.is_empty() {
                            out.push_str(&format!("    if ({}.tag == {}) {{\n{}    }}\n", e, vi, inner));
                        }
                    }
                } else {
                    for (f, ft) in &fields {
                        self.drop_code_in(ft, &format!("{}.f_{}", e, f), out, path)?;
                    }
                }
                path.pop();
            }
            _ => {}
        }
        Ok(())
    }

    /// C statements that visit every counted node pointer (and, mode `B`, every Bytes) inside the value `e` of type `ty`.
    /// Modes: `D` drop the counts (a node whose count reaches zero joins the worklist `a`), `B` the same and free Bytes,
    /// `R` retain, `S` share (`a` is `stk, sn, scap`).
    fn walk(&mut self, mode: char, ty: &Ty, e: &str, a: &str, out: &mut String) -> R<()> {
        let ty = self.zonk(ty)?;
        if self.is_ptr(&ty) {
            out.push_str(&match mode {
                'D' | 'B' => format!("    rt_dec_push((void*)({}), {});\n", e, a),
                'R' => format!("    rt_retain((void*)({}));\n", e),
                _ => format!("    rt_share_push((void*)({}), {});\n", e, a),
            });
            return Ok(());
        }
        if let Some(k) = self.cs_kind(&ty) {
            let op = match mode {
                'R' => 'r',
                'D' | 'B' => 'd',
                'S' => 's',
                _ => 'p',
            };
            out.push_str(&format!("    {}\n", cs_code(op, &k, e)));
            return Ok(());
        }
        let bytes = mode == 'B' && self.owns_bytes(&ty, &mut HashSet::new())?;
        let cs = matches!(mode, 'R' | 'D' | 'B' | 'S') && self.owns_cs_outside_nodes(&ty, &mut HashSet::new())?;
        if !self.is_rc(&ty) && !bytes && !cs {
            return Ok(());
        }
        match ty {
            Ty::Bytes => {
                if mode == 'B' {
                    out.push_str(&format!("    rt_bytes_free({});\n", e));
                }
            }
            Ty::Vec(elem) => {
                if mode == 'B' {
                    if let Some(k) = self.cs_kind(&elem) {
                        let d = cs_code('d', &k, &format!("{}.data[i_]", e));
                        out.push_str(&format!("    if ({e}.data != NULL) {{ for (size_t i_ = 0; i_ < {e}.len; i_++) {{ {d} }} if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL; }}\n", e = e, d = d));
                    } else {
                        out.push_str(&format!("    if ({e}.data != NULL) {{ if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL; }}\n", e = e));
                    }
                }
            }
            Ty::Opt(x) => {
                let mut inner = String::new();
                self.walk(mode, &x, &format!("{}.some", e), a, &mut inner)?;
                out.push_str(&format!("    if ({}.tag == 1) {{\n{}    }}\n", e, inner));
            }
            Ty::Res(x, y) => {
                let (mut ok, mut err) = (String::new(), String::new());
                self.walk(mode, &y, &format!("{}.u.ok", e), a, &mut ok)?;
                self.walk(mode, &x, &format!("{}.u.err", e), a, &mut err)?;
                if !ok.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 0) {{\n{}    }}\n", e, ok));
                }
                if !err.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 1) {{\n{}    }}\n", e, err));
                }
            }
            Ty::Named(n) => {
                let (is_enum, fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.is_enum, ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(()),
                };
                if is_enum {
                    for (vi, (_, ptys)) in variants.iter().enumerate() {
                        let mut inner = String::new();
                        for (j, pt) in ptys.iter().enumerate() {
                            self.walk(mode, pt, &format!("{}.u.v{}.a{}", e, vi, j), a, &mut inner)?;
                        }
                        if !inner.is_empty() {
                            out.push_str(&format!("    if ({}.tag == {}) {{\n{}    }}\n", e, vi, inner));
                        }
                    }
                } else {
                    for (f, ft) in &fields {
                        self.walk(mode, ft, &format!("{}.f_{}", e, f), a, out)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The glue of a node type: `rc_drop_S_T` (release the children, free the Bytes, free the block; the node is dead
    /// and already off the count) and `rc_share_S_T` (push the children for the sharing walk).
    fn gen_node_glue(&mut self, n: &str) -> R<(String, String)> {
        let (is_enum, fields, variants) = {
            let ti = self.types.get(n).expect("named types are declared");
            (ti.is_enum, ti.fields.clone(), ti.variants.clone())
        };
        let cn = self.type_cn(n).to_string();
        let mut out = Vec::new();
        for (mode, fname, sig) in [
            ('B', "rc_drop", "void* n_, void** wl"),
            ('S', "rc_share", "void* n_, void*** stk, size_t* sn, size_t* scap"),
        ] {
            let a = if mode == 'B' { "wl" } else { "stk, sn, scap" };
            let mut body = format!("    S_{cn}* n = (S_{cn}*)n_;\n    (void)n;\n", cn = cn);
            if is_enum {
                for (vi, (_, ptys)) in variants.iter().enumerate() {
                    let mut inner = String::new();
                    for (j, pt) in ptys.iter().enumerate() {
                        self.walk(mode, pt, &format!("n->u.v{}.a{}", vi, j), a, &mut inner)?;
                    }
                    if !inner.is_empty() {
                        body.push_str(&format!("    if (n->tag == {}) {{\n{}    }}\n", vi, inner));
                    }
                }
            } else {
                for (f, ft) in &fields {
                    self.walk(mode, ft, &format!("n->f_{}", f), a, &mut body)?;
                }
            }
            if mode == 'B' {
                body.push_str("    rt_free_block(n);\n");
            }
            let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
            out.push((format!("{}void {}_S_{}({});\n", vis, fname, cn, sig), format!("{}void {}_S_{}({}) {{\n{}}}\n", vis, fname, cn, sig, body)));
        }
        let protos: String = out.iter().map(|(p, _)| p.clone()).collect();
        let defs: String = out.iter().map(|(_, d)| d.clone()).collect();
        Ok((protos, defs))
    }

    /// The retain (`R`), release (`L`) and share (`H`) helper of a counted value that is not a bare node pointer.
    fn gen_rc_helper(&mut self, kind: char, name: &str, t: &Ty) -> R<(String, String)> {
        let c = self.cty(t)?;
        let (proto, mut body) = match kind {
            'R' => {
                let mut b = String::new();
                self.walk('R', t, "v_", "", &mut b)?;
                (format!("void {}({} v_)", name, c), b)
            }
            'L' => {
                let mut b = String::from("    void* wl_ = NULL;\n");
                self.walk('D', t, "(*p_)", "&wl_", &mut b)?;
                b.push_str("    memset(p_, 0, sizeof *p_);\n    if (wl_ != NULL) rt_rc_drain(&wl_);\n");
                (format!("void {}({}* p_)", name, c), b)
            }
            _ => {
                let mut b = String::from("    void** stk = NULL;\n    size_t sn = 0, scap = 0;\n");
                self.walk('S', t, "v_", "&stk, &sn, &scap", &mut b)?;
                b.push_str("    rt_share_run(&stk, &sn, &scap);\n");
                (format!("void {}({} v_)", name, c), b)
            }
        };
        if body.is_empty() {
            body.push_str("    (void)0;\n");
        }
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        Ok((format!("{}{};\n", vis, proto), format!("{}{} {{\n{}}}\n", vis, proto, body)))
    }

    /// C statements that empty every Bytes buffer (and counted Str when `!is_rc(ty)`) inside the value `e` of type `ty`, freeing it first when `free` (lane 129).
    fn owned_code(&mut self, ty: &Ty, e: &str, free: bool, out: &mut String) -> R<()> {
        let include_cs = !self.is_rc(ty);
        self.owned_code_in(ty, e, free, include_cs, out, &mut Vec::new())
    }

    /// `owned_code` with the type names of the current path (lane 455, D2, B-898): see `drop_code_in`.
    fn owned_code_in(&mut self, ty: &Ty, e: &str, free: bool, include_cs: bool, out: &mut String, path: &mut Vec<String>) -> R<()> {
        let ty = self.zonk(ty)?;
        if !self.owns_bytes_outside_nodes(&ty, &mut HashSet::new())? && !(include_cs && self.owns_cs_outside_nodes(&ty, &mut HashSet::new())?) {
            return Ok(());
        }
        match ty {
            Ty::Bytes => {
                if free {
                    out.push_str(&format!("    rt_bytes_free({});\n", e));
                }
                out.push_str(&format!("    {e}.p = NULL; {e}.n = 0;\n", e = e));
            }
            Ty::Str => {
                if include_cs {
                    if free {
                        out.push_str(&format!("    rt_str_release_slot(&{});\n", e));
                    } else {
                        out.push_str(&format!("    {}.h = NULL;\n", e));
                    }
                }
            }
            Ty::Chan(_) => {
                if include_cs {
                    if free {
                        out.push_str(&format!("    {}\n", cs_code('d', "H", e)));
                    } else {
                        out.push_str(&format!("    {} = 0;\n", e));
                    }
                }
            }
            Ty::Vec(elem) => {
                if free {
                    if let Some(k) = self.cs_kind(&elem) {
                        let d = cs_code('d', &k, &format!("{}.data[i_]", e));
                        out.push_str(&format!("    if ({e}.data != NULL) {{ for (size_t i_ = 0; i_ < {e}.len; i_++) {{ {d} }} if ({e}.cap >= 0) rt_free_block({e}.data); }}\n", e = e, d = d));
                    } else {
                        out.push_str(&format!("    if ({e}.data != NULL && {e}.cap >= 0) {{ rt_free_block({e}.data); }}\n", e = e));
                    }
                }
                out.push_str(&format!("    {e}.data = NULL;\n", e = e));
            }
            Ty::Opt(a) => {
                out.push_str(&format!("    if ({}.tag == 1) {{\n", e));
                self.owned_code_in(&a, &format!("{}.some", e), free, include_cs, out, path)?;
                out.push_str("    }\n");
            }
            // Lane 887 (option D): the content is freed by the arena of the box in both modes (`cell_drop_fn`); the holder only
            // clears `set`, as a moved copy shares the box and must keep its content.
            Ty::Cell(_) => {
                out.push_str(&format!("    {e}.set = 0;\n", e = e));
            }
            Ty::Res(a, b) => {
                out.push_str(&format!("    if ({}.tag == 0) {{\n", e));
                self.owned_code_in(&b, &format!("{}.u.ok", e), free, include_cs, out, path)?;
                out.push_str("    } else {\n");
                self.owned_code_in(&a, &format!("{}.u.err", e), free, include_cs, out, path)?;
                out.push_str("    }\n");
            }
            Ty::Named(n) => {
                let (is_enum, fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.is_enum, ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(()),
                };
                if path.contains(&n) {
                    return Err(format!("cgen: unsupported: a recursive type reached by the by-tag drop ({})", n));
                }
                path.push(n);
                if is_enum {
                    for (vi, (_, ptys)) in variants.iter().enumerate() {
                        let mut inner = String::new();
                        for (j, pt) in ptys.iter().enumerate() {
                            self.owned_code_in(pt, &format!("{}.u.v{}.a{}", e, vi, j), free, include_cs, &mut inner, path)?;
                        }
                        if !inner.is_empty() {
                            out.push_str(&format!("    if ({}.tag == {}) {{\n{}    }}\n", e, vi, inner));
                        }
                    }
                } else {
                    for (f, ft) in &fields {
                        self.owned_code_in(ft, &format!("{}.f_{}", e, f), free, include_cs, out, path)?;
                    }
                }
                path.pop();
            }
            _ => {}
        }
        Ok(())
    }

    /// The helper of a lowered `unique dyn` (lane 129, B-653): `void ddropN(T* v_, int fr)` empties the Bytes buffers the
    /// implementor in the live variant holds, freeing them first when `fr` (the drop at the end of the scope; 0 is a move).
    fn gen_dyn_drop(&mut self, name: &str, t: &Ty) -> R<(String, String)> {
        let c = self.cty(t)?;
        let mut free = String::new();
        self.owned_code(t, "(*v_)", true, &mut free)?;
        let mut clear = String::new();
        self.owned_code(t, "(*v_)", false, &mut clear)?;
        let body = format!("    if (fr) {{\n{}    }} else {{\n{}    }}\n", free, clear);
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        Ok((format!("{}void {}({}* v_, int fr);\n", vis, name, c), format!("{}void {}({}* v_, int fr) {{\n{}}}\n", vis, name, c, body)))
    }

    /// T62 interaction fix (lane 533, B-1026): `int uwqN(int64_t s)` is 1 when the running riverflow's unwind queue holds a copy of a
    /// value of the resource type `t` whose serial is `s`. `rt_begin_unwind` makes that copy of each registered value, and the
    /// copy keeps the value's buffers, before it runs the frames' drops; the `on_unwind` then runs on the copy. A frame's drop
    /// therefore leaves an `Option` payload alone while this is 1 (`frame_release`). It is 0 for a payload that no copy holds: one
    /// no registration covers (a temporary, a waiting `send`'s value), or one an `on_unwind` registered when its deadline or a
    /// failure abandons it (no second unwind runs), so those drops free the buffers as before.
    fn gen_uw_queued(&mut self, name: &str, t: &Ty) -> R<(String, String)> {
        let k = match self.shallow(t) {
            Ty::Named(n) => self.unw.get(&n).copied(),
            _ => None,
        }
        .ok_or_else(|| "cgen: internal: an unwind-queue check of a type with no on_unwind".to_string())?;
        let c = self.cty(t)?;
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        let def = if self.is_node(t) {
            format!(
                "{vis}int {n}(int64_t s) {{\n    const rt_uwq* q;\n    if (s == 0) return 0;\n    for (q = rt_tasks[rt_cur]->uwq_head; q != NULL; q = q->next) {{\n        const {c}* p_ = (const {c}*)q->val;\n        if (q->k == {k} && *p_ != NULL && (*p_)->f_rt_serial == s) return 1;\n    }}\n    return 0;\n}}\n",
                vis = vis,
                n = name,
                k = k,
                c = c
            )
        } else {
            format!(
                "{vis}int {n}(int64_t s) {{\n    const rt_uwq* q;\n    if (s == 0) return 0;\n    for (q = rt_tasks[rt_cur]->uwq_head; q != NULL; q = q->next)\n        if (q->k == {k} && ((const {c}*)q->val)->f_rt_serial == s) return 1;\n    return 0;\n}}\n",
                vis = vis,
                n = name,
                k = k,
                c = c
            )
        };
        Ok((format!("{}int {}(int64_t s);\n", vis, name), def))
    }

    /// Whether the body of a dispatch arm calls a method whose receiver is `unique self` (lane 129, B-653).
    fn dispatch_takes_unique(&self, body: &Expr) -> bool {
        match &body.kind {
            ExprKind::Call { name, .. } => self.fn_idx.get(name).is_some_and(|&fi| self.fns[fi].def.params.first().is_some_and(|p| p.ty.name == "unique")),
            _ => false,
        }
    }

    /// Whether `t` is a lowered `unique dyn` whose implementors hold a Bytes buffer (lane 129, B-653).
    fn dyn_owned(&mut self, t: &Ty) -> bool {
        match self.shallow(t) {
            Ty::Named(n) if n.ends_with("$dyn") => {
                self.owns_bytes(t, &mut HashSet::new()).unwrap_or(false)
                    || (!self.is_rc(t) && self.owns_cs_outside_nodes(t, &mut HashSet::new()).unwrap_or(false))
            }
            // Lane 133 (B-374) & B-1945: a unique struct or enum that holds a Bytes or counted Str (and is not handled by `cs_kind`) is freed by tag the same way.
            Ty::Named(n) if self.types.get(&n).is_some_and(|ti| !ti.resource) && !self.is_rc(t) && !self.is_node(t) && self.cs_kind(t).is_none() => {
                self.owns_bytes(t, &mut HashSet::new()).unwrap_or(false) || self.owns_cs_outside_nodes(t, &mut HashSet::new()).unwrap_or(false)
            }
            // Lane 445 (D2, B-697): a record or enum that is not itself a node but holds one and also owns a buffer outside
            // every node: the buffer is freed by tag, the node and any counted Str are released by their count (`own_rc`), once each.
            Ty::Named(n) if self.types.get(&n).is_some_and(|ti| !ti.resource) && self.is_rc(t) && !self.is_node(t) => {
                self.owns_bytes_outside_nodes(t, &mut HashSet::new()).unwrap_or(false)
            }
            // Lane 320 (D2, B-887) & B-1945: a `Result` with a record/unique payload that holds a buffer or Str (when not handled by `cs_kind`) is freed by tag.
            Ty::Res(e, x) if self.cs_kind(t).is_none() && !self.is_rc(t) && (self.res_rec_payload(t) || ([&e, &x].iter().any(|p| self.rec_holds_owned(p)) && (self.owns_bytes(t, &mut HashSet::new()).unwrap_or(false) || self.owns_cs_outside_nodes(t, &mut HashSet::new()).unwrap_or(false)))) => true,
            // Lane 445 fix round 445b (B-697): a counted `Result` with a holder payload: the buffers outside the nodes are freed by tag.
            Ty::Res(..) if self.res_holder_payload(t) => self.owns_bytes_outside_nodes(t, &mut HashSet::new()).unwrap_or(false),
            // Lane 887 (B-1550): a `Cell` binder that holds an owned value (a hidden binder of a rest pattern, `let U { t, .. } = u;`) frees its
            // content by tag as the record it came from does.
            Ty::Cell(_) if !self.is_rc(t) => self.owns_bytes(t, &mut HashSet::new()).unwrap_or(false),
            // Lane 299 (A1) & B-1945: an `Option` of a unique payload that owns a buffer or Str (when not handled by `cs_kind`) is freed by tag too, matched or not.
            Ty::Opt(_) if self.cs_kind(t).is_none() && !self.is_rc(t) && !self.is_niche(t) => {
                self.owns_bytes(t, &mut HashSet::new()).unwrap_or(false) || self.owns_cs_outside_nodes(t, &mut HashSet::new()).unwrap_or(false)
            }
            // Lane 509 (D1, B-1684): a counted `Option` (not the niche) of a holder: the buffers outside the nodes are freed by tag,
            // as for the counted `Result` above; the count is released by its own entry (`own_rc`), once each.
            Ty::Opt(x) if self.is_rc(t) && !self.is_niche(t) && self.opt_holder_deep(&x) => {
                self.owns_bytes_outside_nodes(t, &mut HashSet::new()).unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Lane 444 (D1, D2): a binder of a match arm or of a destructuring `let` whose type is freed by tag (`dyn_owned`: a unique record or
    /// enum, an `Option` or a `Result` that owns a buffer) is owned by its arm or scope; a Bytes or Vec binder has its own entries.
    fn own_binder(&mut self, place: &str, pty: &Ty) -> R<()> {
        if !matches!(self.shallow(pty), Ty::Bytes | Ty::Vec(_)) && self.dyn_owned(pty) {
            self.own_dyn(place, pty)?;
        } else if !matches!(self.shallow(pty), Ty::Bytes | Ty::Vec(_)) {
            if let Some(k) = self.cs_kind(pty) {
                self.fx.cs_places.insert(place.to_string());
                self.own_place(&format!("cs:{}:{}", k, place));
            }
        }
        Ok(())
    }

    /// A lowered `unique dyn` place that owns Bytes: its payload is freed by tag at the end of the block, like an owned `Result`.
    fn own_dyn(&mut self, place: &str, t: &Ty) -> R<()> {
        let h = self.helper('Y', t)?;
        self.own_place(&format!("dyn:{}:{}", h, place));
        // T62 interaction fix (lane 533, B-1026): a state machine's `Option` of a resource that owns a buffer is unwound from a copy
        // of its payload (`resource_regs`) that keeps the buffers; the frame's drop must not free them under that copy.
        if self.fx.sm || self.plain_needs_clean(self.cur_fi) {
            if let Some(n) = self.opt_res_of(t) {
                let q = self.helper('U', &Ty::Named(n))?;
                self.fx.uw_opts.insert(place.to_string(), q);
            }
        }
        Ok(())
    }

    /// Lane 540 (D1): the one glue function of the counted plain record or enum `n`: `void csg_<n>(int op, S_<n>* p)` retains (op 0), releases
    /// (op 1, emptying each header it releases, so a second release finds NULL) or pins (any other op) every counted part of `*p`, with
    /// one case per variant in the tag switch of an enum. A nested record or enum is one call to its own glue (`cs_code`).
    fn gen_glue(&mut self, n: &str) -> R<(String, String)> {
        let ti = self.types.get(n).expect("a glue type is declared");
        let (is_enum, fields, variants) = (ti.is_enum, ti.fields.clone(), ti.variants.clone());
        let c = self.cty(&Ty::Named(n.to_string()))?;
        let mut body = String::new();
        for (label, op) in [("case 0:", 'r'), ("case 1:", 'd'), ("case 3:", 's'), ("default:", 'p')] {
            let mut code = String::new();
            if is_enum {
                let mut cases = String::new();
                for (vi, (_, tys)) in variants.iter().enumerate() {
                    let mut one = String::new();
                    for (j, pt) in tys.iter().enumerate() {
                        if let Some(k) = self.cs_kind(pt) {
                            one.push_str(&cs_code(op, &k, &format!("p->u.v{}.a{}", vi, j)));
                            one.push(' ');
                        }
                    }
                    if !one.is_empty() {
                        cases.push_str(&format!("case {}: {}break; ", vi, one));
                    }
                }
                if !cases.is_empty() {
                    code = format!("switch (p->tag) {{ {}default: break; }}", cases);
                }
            } else {
                for (f, ft) in &fields {
                    if let Some(k) = self.cs_kind(ft) {
                        code.push_str(&cs_code(op, &k, &format!("p->f_{}", f)));
                        code.push(' ');
                    }
                }
            }
            body.push_str(&format!("        {} {} break;\n", label, code));
        }
        let cn = self.type_cn(n);
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        let proto = format!("{vis}void csg_{cn}(int op, {c}* p);\n", vis = vis, cn = cn, c = c);
        let def = format!("{vis}void csg_{cn}(int op, {c}* p) {{\n    switch (op) {{\n{body}    }}\n}}\n", vis = vis, cn = cn, c = c, body = body);
        Ok((proto, def))
    }

    /// Lane 887 (option D): the drop of the content of a Cell box, `void cboxN(void* p_)`, run by the arena that owns the box when
    /// it frees. The content is freed as a value is freed by its holder (`owned_code`, free mode).
    fn gen_cell_drop(&mut self, name: &str, t: &Ty) -> R<(String, String)> {
        let c = self.cty(t)?;
        let mut body = format!("    {c}* v_ = ({c}*)p_;\n", c = c);
        self.owned_code(t, "(*v_)", true, &mut body)?;
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        Ok((format!("{}void {}(void* p_);\n", vis, name), format!("{}void {}(void* p_) {{\n{}}}\n", vis, name, body)))
    }

    /// Lane 887 (option D): the drop a Cell box registers with its arena, the `cbox` helper of the content, or `NULL` when the
    /// content owns no buffer outside a node (then the box has nothing to free).
    fn cell_drop_fn(&mut self, x: &Ty) -> R<String> {
        if self.owns_bytes_outside_nodes(x, &mut HashSet::new())? || (!self.is_rc(x) && self.has_chan(x)) {
            self.helper('C', x)
        } else {
            Ok("NULL".to_string())
        }
    }

    /// B-2220: whether a value of `ty` is or holds any resource (user `resource type` or host `File`/`Conn`/`Listener`).
    fn owns_resource(&self, ty: &Ty, seen: &mut HashSet<String>) -> bool {
        let Ok(ty) = self.zonk(ty) else { return false };
        match ty {
            Ty::Named(n) => {
                if self.types.get(&n).is_some_and(|ti| ti.resource) {
                    return true;
                }
                if !seen.insert(n.clone()) {
                    return false;
                }
                let Some(ti) = self.types.get(&n) else { return false };
                ti.fields.iter().any(|(_, ft)| self.owns_resource(ft, seen))
                    || ti.variants.iter().any(|(_, vt)| vt.iter().any(|pt| self.owns_resource(pt, seen)))
            }
            Ty::Opt(a) | Ty::Cell(a) | Ty::Vec(a) => self.owns_resource(&a, seen),
            Ty::Res(a, b) => self.owns_resource(&a, seen) || self.owns_resource(&b, seen),
            Ty::Syncx(n, args) => is_syncx_resource_c(&n) || args.iter().any(|a| self.owns_resource(a, seen)),
            _ => false,
        }
    }

    fn uw_expr_moves_self(e: &Expr, self_name: &str) -> bool {
        match &e.kind {
            ExprKind::Var(v) => v == self_name,
            ExprKind::Field { base, .. } => {
                if matches!(&base.kind, ExprKind::Var(v) if v == self_name) {
                    false
                } else {
                    Self::uw_expr_moves_self(base, self_name)
                }
            }
            ExprKind::Method { recv, name, args, .. } => {
                let recv_mv = if name == "close" && matches!(&recv.kind, ExprKind::Var(v) if v == self_name) {
                    false
                } else {
                    Self::uw_expr_moves_self(recv, self_name)
                };
                recv_mv || args.iter().any(|a| Self::uw_expr_moves_self(a, self_name))
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Decode { arg: x, .. } => {
                Self::uw_expr_moves_self(x, self_name)
            }
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
                Self::uw_expr_moves_self(lhs, self_name) || Self::uw_expr_moves_self(rhs, self_name)
            }
            ExprKind::If { cond, then, els } => {
                Self::uw_expr_moves_self(cond, self_name)
                    || Self::uw_block_moves_self(then, self_name)
                    || els.as_ref().is_some_and(|b| Self::uw_block_moves_self(b, self_name))
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => Self::uw_block_moves_self(b, self_name),
            ExprKind::With { value, body, .. } => Self::uw_expr_moves_self(value, self_name) || Self::uw_block_moves_self(body, self_name),
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, v)| Self::uw_expr_moves_self(v, self_name)),
            ExprKind::Variant { args, .. } | ExprKind::VecLit(args) | ExprKind::Call { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::Spawn { args, .. } => {
                args.iter().any(|a| Self::uw_expr_moves_self(a, self_name))
            }
            ExprKind::Match { scrut, arms } => {
                Self::uw_expr_moves_self(scrut, self_name) || arms.iter().any(|a| Self::uw_expr_moves_self(&a.body, self_name))
            }
            _ => false,
        }
    }

    fn uw_block_moves_self(b: &Block, self_name: &str) -> bool {
        for s in &b.stmts {
            let hit = match s {
                Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::SetVar { value, .. } | Stmt::LetPair { value, .. } | Stmt::Return(value, _) | Stmt::Assign { value, .. } | Stmt::Expr(value) | Stmt::Discard(value) => {
                    Self::uw_expr_moves_self(value, self_name)
                }
                Stmt::LetFields { value, .. } => {
                    matches!(&value.kind, ExprKind::Var(v) if v == self_name) || Self::uw_expr_moves_self(value, self_name)
                }
                Stmt::While { cond, body, .. } => Self::uw_expr_moves_self(cond, self_name) || Self::uw_block_moves_self(body, self_name),
                Stmt::IndexAssign { index, value, .. } => Self::uw_expr_moves_self(index, self_name) || Self::uw_expr_moves_self(value, self_name),
                Stmt::Break(_) | Stmt::Continue(_) => false,
            };
            if hit {
                return true;
            }
        }
        b.tail.as_ref().is_some_and(|t| Self::uw_expr_moves_self(t, self_name))
    }

    fn uw_takes_owned_fields(&self, res_name: &str) -> bool {
        let Some(&k) = self.unw.get(res_name) else { return true };
        let (_, fi, _) = self.unw_list[k];
        if fi == HOST_UNWIND || fi == SYNCX_UNWIND {
            return true;
        }
        let def = self.fns[fi].def;
        let Some(p) = def.params.first() else { return false };
        Self::uw_block_moves_self(&def.body, &p.name)
    }

    fn free_non_rc_fields(&mut self, ty: &Ty, e: &str, out: &mut String, path: &mut Vec<String>) -> R<()> {
        let ty = self.zonk(ty)?;
        match ty {
            Ty::Bytes => out.push_str(&format!("    rt_bytes_free({});\n", e)),
            Ty::Vec(elem) => {
                if let Some(k) = self.cs_kind(&elem) {
                    let d = cs_code('d', &k, &format!("{}.data[i_]", e));
                    out.push_str(&format!("    if ({e}.data != NULL) {{ for (size_t i_ = 0; i_ < {e}.len; i_++) {{ {d} }} if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL; }}\n", e = e, d = d));
                } else {
                    out.push_str(&format!("    if ({e}.data != NULL) {{ if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL; }}\n", e = e));
                }
            }
            Ty::Opt(ref a) => {
                if self.is_niche(&ty) {
                    return Ok(());
                }
                let mut inner = String::new();
                self.free_non_rc_fields(&a, &format!("{}.some", e), &mut inner, path)?;
                if !inner.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 1) {{\n{}    }}\n", e, inner));
                }
            }
            Ty::Res(a, b) => {
                let (mut ok, mut err) = (String::new(), String::new());
                self.free_non_rc_fields(&b, &format!("{}.u.ok", e), &mut ok, path)?;
                self.free_non_rc_fields(&a, &format!("{}.u.err", e), &mut err, path)?;
                if !ok.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 0) {{\n{}    }}\n", e, ok));
                }
                if !err.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 1) {{\n{}    }}\n", e, err));
                }
            }
            Ty::Named(n) => {
                if self.is_ptr(&Ty::Named(n.clone())) {
                    return Ok(());
                }
                let Some(ti) = self.types.get(&n) else { return Ok(()) };
                if ti.resource || path.contains(&n) {
                    return Ok(());
                }
                let (is_enum, fields, variants) = (ti.is_enum, ti.fields.clone(), ti.variants.clone());
                path.push(n);
                if is_enum {
                    for (vi, (_, ptys)) in variants.iter().enumerate() {
                        let mut inner = String::new();
                        for (j, pt) in ptys.iter().enumerate() {
                            self.free_non_rc_fields(pt, &format!("{}.u.v{}.a{}", e, vi, j), &mut inner, path)?;
                        }
                        if !inner.is_empty() {
                            out.push_str(&format!("    if ({}.tag == {}) {{\n{}    }}\n", e, vi, inner));
                        }
                    }
                } else {
                    for (f, ft) in &fields {
                        self.free_non_rc_fields(ft, &format!("{}.f_{}", e, f), out, path)?;
                    }
                }
                path.pop();
            }
            _ => {}
        }
        Ok(())
    }

    fn result_drop_code(&mut self, ty: &Ty, e: &str, wl: &str, out: &mut String, path: &mut Vec<String>) -> R<()> {
        let ty = self.zonk(ty)?;
        if !self.owns_resource(&ty, &mut HashSet::new()) {
            if self.is_rc(&ty) {
                self.walk('B', &ty, e, wl, out)?;
            } else if let Some(k) = self.cs_kind(&ty) {
                out.push_str(&format!("    {}\n", cs_code('d', &k, e)));
            } else {
                self.drop_code_in(&ty, e, out, path)?;
            }
            return Ok(());
        }
        match ty.clone() {
            Ty::Named(n) if self.types.get(&n).is_some_and(|ti| ti.resource) => {
                let k = self.unw.get(&n).copied().ok_or_else(|| format!("cgen: internal: no unwinder for resource `{n}`"))?;
                if self.is_node(&ty) {
                    let mut rest = String::new();
                    self.walk('B', &ty, e, wl, &mut rest)?;
                    out.push_str(&format!("    if ({e} != NULL && ({e})->f_rt_serial != 0) {{\n        rt_uw_drop({k}, &{e});\n    }} else {{\n{rest}    }}\n"));
                } else {
                    let mut rest = String::new();
                    if self.is_rc(&ty) {
                        self.walk('B', &ty, e, wl, &mut rest)?;
                    } else {
                        self.drop_code_in(&ty, e, &mut rest, path)?;
                    }
                    let mut post_uw = String::new();
                    if !self.uw_takes_owned_fields(&n) {
                        let fields = self.types.get(&n).map(|ti| ti.fields.clone()).unwrap_or_default();
                        for (f, ft) in &fields {
                            self.free_non_rc_fields(ft, &format!("{e}.f_{f}"), &mut post_uw, path)?;
                        }
                    }
                    out.push_str(&format!("    if ({e}.f_rt_serial != 0) {{\n        rt_uw_drop({k}, &{e});\n{post_uw}    }} else {{\n{rest}    }}\n"));
                }
            }
            Ty::Opt(a) => {
                if self.is_niche(&ty) {
                    self.result_drop_code(&a, e, wl, out, path)?;
                } else {
                    let mut inner = String::new();
                    self.result_drop_code(&a, &format!("{}.some", e), wl, &mut inner, path)?;
                    if !inner.is_empty() {
                        out.push_str(&format!("    if ({}.tag == 1) {{\n{}    }}\n", e, inner));
                    }
                }
            }
            Ty::Res(a, b) => {
                let (mut ok, mut err) = (String::new(), String::new());
                self.result_drop_code(&b, &format!("{}.u.ok", e), wl, &mut ok, path)?;
                self.result_drop_code(&a, &format!("{}.u.err", e), wl, &mut err, path)?;
                if !ok.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 0) {{\n{}    }}\n", e, ok));
                }
                if !err.is_empty() {
                    out.push_str(&format!("    if ({}.tag == 1) {{\n{}    }}\n", e, err));
                }
            }
            Ty::Vec(elem) => {
                let mut inner = String::new();
                self.result_drop_code(&elem, &format!("{e}.data[i_]"), wl, &mut inner, path)?;
                out.push_str(&format!("    if ({e}.data != NULL) {{\n        for (size_t i_ = 0; i_ < {e}.len; i_++) {{\n{inner}        }}\n        if ({e}.cap >= 0) rt_free_block({e}.data); {e}.data = NULL;\n    }}\n"));
            }
            Ty::Named(n) => {
                let (is_enum, fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.is_enum, ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(()),
                };
                if path.contains(&n) {
                    return Err(format!("cgen: unsupported: a recursive type reached by the result drop ({n})"));
                }
                path.push(n);
                if is_enum {
                    for (vi, (_, ptys)) in variants.iter().enumerate() {
                        let mut inner = String::new();
                        for (j, pt) in ptys.iter().enumerate() {
                            self.result_drop_code(pt, &format!("{}.u.v{}.a{}", e, vi, j), wl, &mut inner, path)?;
                        }
                        if !inner.is_empty() {
                            out.push_str(&format!("    if ({}.tag == {}) {{\n{}    }}\n", e, vi, inner));
                        }
                    }
                } else {
                    for (f, ft) in &fields {
                        self.result_drop_code(ft, &format!("{}.f_{}", e, f), wl, out, path)?;
                    }
                }
                path.pop();
            }
            _ => {}
        }
        Ok(())
    }

    /// B-2220: drop helper for an abandoned riverflow result (`void rdropN(void* p_)`), unwinding any live resource
    /// before releasing counted parts and freeing non-resource buffers.
    fn gen_result_drop(&mut self, name: &str, t: &Ty) -> R<(String, String)> {
        if !self.owns_resource(t, &mut HashSet::new()) {
            return self.gen_drop(name, t);
        }
        let c = self.cty(t)?;
        let mut body = format!("    {c}* v_ = ({c}*)p_;\n");
        let needs_wl = self.is_rc(t);
        if needs_wl {
            body.push_str("    void* wl_ = NULL;\n");
        }
        self.result_drop_code(t, "(*v_)", "&wl_", &mut body, &mut Vec::new())?;
        if needs_wl {
            body.push_str("    if (wl_ != NULL) rt_rc_drain(&wl_);\n");
        }
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        Ok((format!("{}void {}(void* p_);\n", vis, name), format!("{}void {}(void* p_) {{\n{}}}\n", vis, name, body)))
    }

    /// The drop helper of a channel element type: `void cdropN(void* p)`, called on a buffered or dropped message.
    fn gen_drop(&mut self, name: &str, t: &Ty) -> R<(String, String)> {
        let c = self.cty(t)?;
        let mut body = format!("    {c}* v_ = ({c}*)p_;\n", c = c);
        if self.is_rc(t) {
            // Counted parts are released through a local worklist; Bytes are freed.
            body.push_str("    void* wl_ = NULL;\n");
            self.walk('B', t, "(*v_)", "&wl_", &mut body)?;
            body.push_str("    if (wl_ != NULL) rt_rc_drain(&wl_);\n");
        } else if let Some(k) = self.cs_kind(t) {
            body.push_str(&format!("    {}\n", cs_code('d', &k, "(*v_)")));
        } else {
            self.drop_code(t, "(*v_)", &mut body)?;
        }
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        Ok((format!("{}void {}(void* p_);\n", vis, name), format!("{}void {}(void* p_) {{\n{}}}\n", vis, name, body)))
    }

    /// The display (`F`) or equality (`E`) helper's C text, and its prototype.
    fn gen_helper(&mut self, kind: char, name: &str, t: &Ty) -> R<(String, String)> {
        if kind == 'D' {
            return self.gen_decode(name, t);
        }
        if kind == 'X' {
            return self.gen_drop(name, t);
        }
        if kind == 'Z' {
            return self.gen_result_drop(name, t);
        }
        if kind == 'C' {
            return self.gen_cell_drop(name, t);
        }
        if kind == 'N' {
            return match t {
                Ty::Named(n) => self.gen_node_glue(n),
                _ => Err("cgen: internal: node glue of a non-node".to_string()),
            };
        }
        if matches!(kind, 'R' | 'L' | 'H') {
            return self.gen_rc_helper(kind, name, t);
        }
        if kind == 'Y' {
            return self.gen_dyn_drop(name, t);
        }
        if kind == 'U' {
            return self.gen_uw_queued(name, t);
        }
        let c = self.cty(t)?;
        // A node is passed by pointer; the body reads a copy of its struct (the header comes along, unused).
        let node = self.is_node(t);
        let (ret, params) = match (kind == 'F', node) {
            (true, false) => ("void", format!("rt_buf* b, {} v", c)),
            (true, true) => ("void", format!("rt_buf* b, {} v_", c)),
            (false, false) => ("int", format!("{} a, {} b", c, c)),
            (false, true) => ("int", format!("{} a_, {} b_", c, c)),
        };
        let mut body = String::new();
        if node {
            let sn = c.trim_end_matches('*');
            if kind == 'F' {
                body.push_str(&format!("    {} v = *v_;\n", sn));
            } else {
                body.push_str(&format!("    {sn} a = *a_;\n    {sn} b = *b_;\n", sn = sn));
            }
        }
        let mut push = |s: &str| {
            body.push_str("    ");
            body.push_str(s);
            body.push('\n');
        };
        match t.clone() {
            Ty::Int(w) => {
                if kind == 'F' {
                    if w == IntTy::UInt64 {
                        push("rt_b_uint(b, v);");
                    } else {
                        push("rt_b_int(b, v);");
                    }
                } else {
                    push("return a == b;");
                }
            }
            Ty::Float => {
                if kind == 'F' {
                    push("rt_b_float(b, v);");
                } else {
                    push("return a == b;");
                }
            }
            Ty::Bool => {
                if kind == 'F' {
                    push("rt_b_str(b, v ? \"true\" : \"false\");");
                } else {
                    push("return a == b;");
                }
            }
            Ty::Str => {
                if kind == 'F' {
                    push("rt_b_bytes(b, v.p, v.n);");
                } else {
                    push("return a.n == b.n && (a.n == 0 || memcmp(a.p, b.p, a.n) == 0);");
                }
            }
            Ty::Bytes => {
                if kind == 'F' {
                    push("rt_b_str(b, \"Bytes(\"); rt_b_int(b, v.n); rt_b_str(b, \")\");");
                } else {
                    // The debug profile guards both operands, as every other Bytes read does (B-705): a closed buffer of another length would compare false.
                    push("#ifdef RT_ARENA_GUARD");
                    push("RT_BYTES_ARENA_CHK(a); RT_BYTES_ARENA_CHK(b);");
                    push("#endif");
                    push("return a.n == b.n && (a.n == 0 || memcmp(a.p, b.p, (size_t)a.n) == 0);");
                }
            }
            Ty::Unit => {
                if kind == 'F' {
                    push("rt_b_str(b, \"()\");");
                } else {
                    push("return 1;");
                }
            }
            Ty::Chan(_) => {
                if kind == 'F' {
                    push("rt_b_str(b, \"<channel \"); rt_b_int(b, v > 0 ? rt_cnum(v - 1) : -1); rt_b_str(b, \">\");");
                } else {
                    push("return a == b;");
                }
            }
            Ty::Handle(_) => {
                if kind == 'F' {
                    push("rt_b_str(b, \"<riverflow \"); rt_b_int(b, rt_hnum(v)); rt_b_str(b, \">\");");
                } else {
                    push("return a == b;");
                }
            }
            Ty::Res(e, x) => {
                if kind == 'F' {
                    let fe = self.helper('F', &e)?;
                    let fx = self.helper('F', &x)?;
                    push("if (v.tag == 0) {");
                    push("    rt_b_str(b, \"Ok(\");");
                    push(&format!("    {}(b, v.u.ok);", fx));
                    push("    rt_b_str(b, \")\");");
                    push("} else {");
                    push("    rt_b_str(b, \"Err(\");");
                    push(&format!("    {}(b, v.u.err);", fe));
                    push("    rt_b_str(b, \")\");");
                    push("}");
                } else {
                    let ee = self.helper('E', &e)?;
                    let ex = self.helper('E', &x)?;
                    push("if (a.tag != b.tag) return 0;");
                    push(&format!("if (a.tag == 0) return {}(a.u.ok, b.u.ok);", ex));
                    push(&format!("return {}(a.u.err, b.u.err);", ee));
                }
            }
            Ty::Opt(x) if self.is_node(&x) => {
                let fx = self.helper(kind, &x)?;
                if kind == 'F' {
                    push("if (v != NULL) {");
                    push("    rt_b_str(b, \"Some(\");");
                    push(&format!("    {}(b, v);", fx));
                    push("    rt_b_str(b, \")\");");
                    push("} else {");
                    push("    rt_b_str(b, \"None\");");
                    push("}");
                } else {
                    push("if ((a == NULL) != (b == NULL)) return 0;");
                    push(&format!("return a == NULL || {}(a, b);", fx));
                }
            }
            Ty::Vec(_) => return unsup("a Vec in print or ==", 0),
            Ty::Opt(x) => {
                let fx = self.helper(kind, &x)?;
                if kind == 'F' {
                    push("if (v.tag == 1) {");
                    push("    rt_b_str(b, \"Some(\");");
                    push(&format!("    {}(b, v.some);", fx));
                    push("    rt_b_str(b, \")\");");
                    push("} else {");
                    push("    rt_b_str(b, \"None\");");
                    push("}");
                } else {
                    push("if (a.tag != b.tag) return 0;");
                    push(&format!("return a.tag == 0 || {}(a.some, b.some);", fx));
                }
            }
            Ty::Named(n) => {
                let info = self.types.get(&n).expect("named types are declared");
                let is_enum = info.is_enum;
                let fields = info.fields.clone();
                let variants = info.variants.clone();
                if !is_enum {
                    let mut ftypes = Vec::new();
                    for (f, ft) in &fields {
                        let h = self.helper(kind, ft)?;
                        ftypes.push((f.clone(), h));
                    }
                    if kind == 'F' {
                        push(&format!("rt_b_str(b, \"{} {{ \");", n));
                        for (j, (f, _)) in fields.iter().enumerate() {
                            if j > 0 {
                                push("rt_b_str(b, \", \");");
                            }
                            let h = ftypes.iter().find(|(d, _)| d == f).map(|(_, h)| h.clone()).unwrap_or_default();
                            push(&format!("rt_b_str(b, \"{}: \"); {}(b, v.f_{});", f, h, f));
                        }
                        push("rt_b_str(b, \" }\");");
                    } else {
                        let conds: Vec<String> = fields
                            .iter()
                            .map(|(f, _)| {
                                let h = ftypes.iter().find(|(d, _)| d == f).map(|(_, h)| h.clone()).unwrap_or_default();
                                format!("{}(a.f_{}, b.f_{})", h, f, f)
                            })
                            .collect();
                        let line = if conds.is_empty() { "return 1;".to_string() } else { format!("return {};", conds.join(" && ")) };
                        push(&line);
                    }
                } else if kind == 'F' {
                    push("switch (v.tag) {");
                    for (vi, (vn, tys)) in variants.iter().enumerate() {
                        let mut s = format!("case {}: rt_b_str(b, \"{}::{}\");", vi, n, vn);
                        if !tys.is_empty() {
                            s.push_str(" rt_b_str(b, \"(\");");
                            for (j, pt) in tys.iter().enumerate() {
                                if j > 0 {
                                    s.push_str(" rt_b_str(b, \", \");");
                                }
                                let h = self.helper('F', pt)?;
                                s.push_str(&format!(" {}(b, v.u.v{}.a{});", h, vi, j));
                            }
                            s.push_str(" rt_b_str(b, \")\");");
                        }
                        s.push_str(" break;");
                        push(&s);
                    }
                    push("default: break;");
                    push("}");
                } else {
                    push("if (a.tag != b.tag) return 0;");
                    push("switch (a.tag) {");
                    for (vi, (_, tys)) in variants.iter().enumerate() {
                        let mut conds = vec!["1".to_string()];
                        conds.clear();
                        for (j, pt) in tys.iter().enumerate() {
                            let h = self.helper('E', pt)?;
                            conds.push(format!("{}(a.u.v{}.a{}, b.u.v{}.a{})", h, vi, j, vi, j));
                        }
                        if conds.is_empty() {
                            push(&format!("case {}: return 1;", vi));
                        } else {
                            push(&format!("case {}: return {};", vi, conds.join(" && ")));
                        }
                    }
                    push("default: break;");
                    push("}");
                    push("return 1;");
                }
            }
            Ty::Cell(x) => {
                let h = self.helper(kind, &x)?;
                if kind == 'F' {
                    push("if (!v.set) { rt_b_str(b, \"()\"); } else {");
                    push(&format!("    {}(b, *v.v);", h));
                    push("}");
                } else {
                    push("if (a.set != b.set) return 0;");
                    push("if (!a.set) return 1;");
                    push(&format!("return {}(*a.v, *b.v);", h));
                }
            }
            Ty::SelNodes(_) => {
                if kind == 'F' {
                    push("rt_b_str(b, \"<selnodes>\");");
                } else {
                    push("return 1;");
                }
            }
            Ty::Syncx(n, args) => {
                if matches!(n.as_str(), "OnceAcquire" | "PoolAcquire" | "SfOutcome") {
                    let variants = syncx_enum_variants_c(&n, &args);
                    if kind == 'F' {
                        push("switch (v.tag) {");
                        for (vi, (vn, tys)) in variants.iter().enumerate() {
                            let mut s = format!("case {}: rt_b_str(b, \"{}::{}\");", vi, n, vn);
                            if !tys.is_empty() {
                                s.push_str(" rt_b_str(b, \"(\");");
                                for (j, pt) in tys.iter().enumerate() {
                                    if j > 0 {
                                        s.push_str(" rt_b_str(b, \", \");");
                                    }
                                    let h = self.helper('F', pt)?;
                                    s.push_str(&format!(" {}(b, v.u.v{}.a{});", h, vi, j));
                                }
                                s.push_str(" rt_b_str(b, \")\");");
                            }
                            s.push_str(" break;");
                            push(&s);
                        }
                        push("default: break;");
                        push("}");
                    } else {
                        push("if (a.tag != b.tag) return 0;");
                        push("switch (a.tag) {");
                        for (vi, (_, tys)) in variants.iter().enumerate() {
                            let mut conds = Vec::new();
                            for (j, pt) in tys.iter().enumerate() {
                                let h = self.helper('E', pt)?;
                                conds.push(format!("{}(a.u.v{}.a{}, b.u.v{}.a{})", h, vi, j, vi, j));
                            }
                            if conds.is_empty() {
                                push(&format!("case {}: return 1;", vi));
                            } else {
                                push(&format!("case {}: return {};", vi, conds.join(" && ")));
                            }
                        }
                        push("default: break;");
                        push("}");
                        push("return 1;");
                    }
                } else if kind == 'F' {
                    push(&format!("rt_b_str(b, \"<{}>\");", n));
                } else {
                    push("return memcmp(&a, &b, sizeof a) == 0;");
                }
            }
            Ty::Var(_) | Ty::Never => return Err("cgen: unsupported: a type that cannot be inferred".to_string()),
        }
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        let proto = format!("{}{} {}({});\n", vis, ret, name, params);
        let def = format!("{}{} {}({}) {{\n{}}}\n", vis, ret, name, params, body);
        Ok((proto, def))
    }

    /// The decoder of a struct (R-DER-7, the stand-in wire format `name=value;` of the interpreter): each field in
    /// declaration order, its first `name=` pair, parsed as its type. A missing field or a malformed one is an Err.
    fn gen_decode(&mut self, name: &str, t: &Ty) -> R<(String, String)> {
        let tn = match t {
            Ty::Named(n) => n.clone(),
            _ => return Err("cgen: internal: decode of a non-struct".to_string()),
        };
        let rty = Ty::Res(Box::new(Ty::Named("DecodeError".to_string())), Box::new(Ty::Named(tn.clone())));
        let rc = self.cty(&rty)?;
        let fields = self.types.get(&tn).expect("decode target is declared").fields.clone();
        let mut body = format!("    {} out;\n    rt_str v_;\n    memset(&out, 0, sizeof out);\n", rc);
        for (f, ft) in &fields {
            body.push_str(&format!(
                "    if (!rt_dec_find(raw, \"{f}\", {n}, &v_)) {{ out.tag = 1; out.u.err.tag = 0; return out; }}\n",
                f = f,
                n = f.len()
            ));
            match ft {
                Ty::Int(w) => {
                    // A fixed-width field parses as an integer and must lie in its width (DECISIONS.md 24.2).
                    let (lo, hi) = range_c(*w);
                    body.push_str(&format!(
                        "    {{ uint64_t n_; if (!rt_dec_int(v_, {lo}, {hi}, &n_)) {{ out.tag = 1; out.u.err.tag = 1; return out; }} out.u.ok.f_{f} = n_; }}\n",
                        lo = lo,
                        hi = hi,
                        f = f
                    ));
                }
                Ty::Bool => body.push_str(&format!(
                    "    if (rt_str_is(v_, \"true\")) out.u.ok.f_{f} = 1; else if (rt_str_is(v_, \"false\")) out.u.ok.f_{f} = 0; else {{ out.tag = 1; out.u.err.tag = 1; return out; }}\n",
                    f = f
                )),
                // R-FLT-6: the number text of the field, or Malformed.
                Ty::Float => body.push_str(&format!(
                    "    {{ double d_; if (!rt_float_text(v_.p, v_.n, &d_)) {{ out.tag = 1; out.u.err.tag = 1; return out; }} out.u.ok.f_{f} = d_; }}\n",
                    f = f
                )),
                _ => body.push_str(&format!("    out.u.ok.f_{f} = v_;\n", f = f)),
            }
        }
        body.push_str("    out.tag = 0;\n    return out;\n");
        let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        let proto = format!("{}{} {}(rt_str raw);\n", vis, rc, name);
        let def = format!("{}{} {}(rt_str raw) {{\n{}}}\n", vis, rc, name, body);
        Ok((proto, def))
    }

    /// Whether a type holds a channel of element type `t` (through records, variants, results, handles and cells).
    fn holds_chan(&mut self, ty: &Ty, t: &Ty, seen: &mut HashSet<String>) -> R<bool> {
        let ty = self.zonk(ty)?;
        Ok(match ty {
            // A channel of other messages hands out nothing by itself: what it delivers is a `send` payload (checked there).
            Ty::Chan(x) => *x == *t,
            Ty::Res(a, b) => self.holds_chan(&a, t, seen)? || self.holds_chan(&b, t, seen)?,
            Ty::Opt(a) => self.holds_chan(&a, t, seen)?,
            Ty::Handle(x) | Ty::Cell(x) => self.holds_chan(&x, t, seen)?,
            Ty::Var(_) => true,
            Ty::Named(n) => {
                if !seen.insert(n.clone()) {
                    return Ok(false);
                }
                let (fields, variants) = match self.types.get(&n) {
                    Some(ti) => (ti.fields.clone(), ti.variants.clone()),
                    None => return Ok(false),
                };
                let mut found = false;
                for (_, ft) in &fields {
                    found = found || self.holds_chan(ft, t, seen)?;
                }
                for (_, vt) in &variants {
                    for x in vt {
                        found = found || self.holds_chan(x, t, seen)?;
                    }
                }
                found
            }
            _ => false,
        })
    }

    /// Lane 029: for each `channel(..)` site, whether the channel may be freed when the riverflow that created it finishes:
    /// 0 no, 1 yes (local), and (lane 134) 2 when it is also sealed (below). The runtime's `rt_chan_new` takes it as `local`.
    /// A channel of element type T is local when only its creating riverflow can ever receive on it:
    ///  * the entries (`main` and every spawn or race target) whose call closure receives on a `Channel[T]` all create one;
    ///  * every place a `Channel[T]` can leave the creating riverflow (a spawn argument, a spawned function's result, a
    ///    `send` payload) hands it only to entries that do not receive on a `Channel[T]`.
    /// The receiver is then the creating instance, which has finished; the freed channel behaves like one nobody receives on
    /// (runtime `rt_send_dead`: the free room takes the value, then the policy decides, as in the interpreter). Anything
    /// unresolved, or not understood, makes the type not local.
    /// Lane 134 (R5): a local channel is sealed (2) when its value also never leaves the creating riverflow: no spawn or race-branch
    /// argument type (of any target, not only of one that receives), no spawned result type and no `send` payload type holds
    /// `Channel[T]` (`holds_chan`). Once that riverflow has finished nobody can name the channel, so no sender can exist: the
    /// runtime frees it without a tombstone a send could reach and gives its slot to the next channel. A local channel that is
    /// not sealed (1) keeps its tombstone and its slot, since a sender elsewhere may still hold it.
    fn chan_local(&mut self) -> R<Vec<u8>> {
        let nf = self.fns.len();
        let mut succ: Vec<Vec<usize>> = vec![Vec::new(); nf];
        for (a, b) in &self.facts.calls {
            succ[*a].push(*b);
        }
        let mut entries: Vec<usize> = self.facts.spawns.iter().map(|s| s.1).collect();
        if let Some(m) = self.fn_idx.get("main") {
            entries.push(*m);
        }
        if self.lib_mode {
            for (i, f) in self.fns.iter().enumerate() {
                if f.def.export_attr().is_some() {
                    entries.push(i);
                }
            }
        }
        entries.sort();
        entries.dedup();
        let closure = |e: usize| -> Vec<bool> {
            let mut seen = vec![false; nf];
            let mut stack = vec![e];
            while let Some(f) = stack.pop() {
                if seen[f] {
                    continue;
                }
                seen[f] = true;
                stack.extend(succ[f].iter().copied());
            }
            seen
        };
        let clos: Vec<(usize, Vec<bool>)> = entries.iter().map(|e| (*e, closure(*e))).collect();
        let creates: Vec<(usize, Ty)> = self.facts.creates.clone();
        let recvs: Vec<(usize, Ty)> = self.facts.recvs.clone();
        let sends: Vec<(usize, Ty)> = self.facts.sends.clone();
        let spawns = self.facts.spawns.clone();
        let mut zc = Vec::new();
        for (f, t) in &creates {
            zc.push((*f, self.zonk(t)?));
        }
        let mut zr = Vec::new();
        for (f, t) in &recvs {
            zr.push((*f, self.zonk(t)?));
        }
        let mut zs = Vec::new();
        for (f, t) in &sends {
            zs.push((*f, self.zonk(t)?));
        }
        let mut za = Vec::new();
        for t in self.facts.audit_sends.clone() {
            za.push(self.zonk(&t)?);
        }
        let mut cache: HashMap<Ty, u8> = HashMap::new();
        let mut flags: Vec<u8> = Vec::new();
        for (_, t) in &zc {
            if let Some(v) = cache.get(t) {
                flags.push(*v);
                continue;
            }
            let has = |ty: &Ty, this: &mut Self| this.holds_chan(ty, t, &mut HashSet::new());
            let mut ok = !matches!(t, Ty::Var(_));
            // entries that create / receive on Channel[t]
            let mut creators = Vec::new();
            let mut receivers = Vec::new();
            for (e, cl) in &clos {
                if zc.iter().any(|(f, x)| x == t && cl[*f]) {
                    creators.push(*e);
                }
                if zr.iter().any(|(f, x)| x == t && cl[*f]) {
                    receivers.push(*e);
                }
            }
            if receivers.iter().any(|r| !creators.contains(r)) {
                ok = false;
            }
            // Lane 351 (D2): an audit channel is never local (`ChanFacts::audit_sends`).
            if za.contains(t) {
                ok = false;
            }
            // a receive of t in a function no entry reaches is not understood
            if ok && zr.iter().any(|(f, x)| x == t && !clos.iter().any(|(_, cl)| cl[*f])) {
                ok = false;
            }
            // carriers: spawn arguments and results, send payloads. These three are every way a channel end moves between
            // riverflows in the C backend today (lane 029b review, section 3). A new way (function values and closures,
            // `scope` and `spawn(in: s)`, generics without per-instance facts, `extern fn`) must be added here, or the
            // type is not local; the runtime fails loudly on a receive from a freed channel, which is how a hole shows.
            for (_, target, atys, rty) in &spawns {
                for a in atys {
                    if ok && has(a, self)? && receivers.contains(target) {
                        ok = false;
                    }
                }
                if ok && has(rty, self)? {
                    ok = false;
                }
            }
            for (_, m) in &zs {
                if ok && has(m, self)? {
                    // destinations: entries that receive a message of exactly this type
                    for (e, cl) in &clos {
                        if zr.iter().any(|(f, x)| x == m && cl[*f]) && receivers.contains(e) {
                            ok = false;
                        }
                    }
                }
            }
            if std::env::var("CAIMAN_CHAN_DEBUG").is_ok() {
                let nm = |v: &Vec<usize>| v.iter().map(|f| self.fns[*f].def.name.clone()).collect::<Vec<_>>();
                eprintln!("chan_local {:?}: local={} creators={:?} receivers={:?}", t, ok, nm(&creators), nm(&receivers));
            }
            // Lane 134: sealed = local and carried by nothing (a hole in the carrier list above would, for a sealed channel, alias a
            // reused slot instead of failing loudly: `rt_reclaim_chans` keeps a never-reused slot under AddressSanitizer).
            let mut sealed = ok;
            if sealed {
                for (_, _, atys, rty) in &spawns {
                    for a in atys {
                        if sealed && has(a, self)? {
                            sealed = false;
                        }
                    }
                    if sealed && has(rty, self)? {
                        sealed = false;
                    }
                }
                for (_, m) in &zs {
                    if sealed && has(m, self)? {
                        sealed = false;
                    }
                }
            }
            let flag: u8 = if !ok { 0 } else if sealed { 2 } else { 1 };
            cache.insert(t.clone(), flag);
            flags.push(flag);
        }
        Ok(flags)
    }

    /// B-473: every `channel(..)` site whose element type resolved is counted uniformly across AST-C and MIR-C
    /// when `CAIMAN_CHAN_COUNT` is not `0`. Audit channels (`audit_sends`) remain counted per Lane 492/T43, while
    /// `chan_local` keeps `(flag & 3) == 0` so the runtime never frees an audit channel behind a sender (`117.351 D2`).
    fn chan_counted(&mut self) -> R<Vec<bool>> {
        let off = std::env::var("CAIMAN_CHAN_COUNT").map_or(false, |v| v == "0");
        let creates: Vec<(usize, Ty)> = self.facts.creates.clone();
        let mut out = Vec::with_capacity(creates.len());
        for (_, t) in &creates {
            let t = self.zonk(t)?;
            out.push(!off && !matches!(t, Ty::Var(_)));
        }
        Ok(out)
    }

    fn wrap_plain_fn(
        &mut self,
        fi: usize,
        cn: &str,
        o: &FnOut,
        param_cs: &[(String, String)],
        decl_cs: &[(String, String)],
        body: String,
        defs: &mut String,
    ) -> R<(String, String)> {
        let mut body = crate::frame_live::drop_slot_marks(&body);
        if !self.plain_needs_clean(fi) {
            self.uw_opts.remove(&fi);
            self.uw_regs.remove(&fi);
            let mut prologue = String::new();
            for ((c, n), (t, _)) in decl_cs.iter().zip(o.decls.iter()) {
                prologue.push_str(&format!("    {} {} = {};\n    (void){};\n", c, n, self.zero_init(t), n));
            }
            let body = body.replace("/*RT_PLAIN_EXIT*/ ", "").replace("/*RT_PLAIN_EXIT*/", "");
            return Ok((prologue, body));
        }
        let has_slots = has_rt_slot_push(&body);
        let uw = self.uw_opts.remove(&fi).unwrap_or_default();
        let regs = self.uw_regs.remove(&fi).unwrap_or_default();
        let mut dropped: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        if !o.drops.is_empty() && !o.has_musttail {
            for d in &o.drops {
                add_drop_vars(d, &mut dropped);
            }
        }
        let mut pframe_params: Vec<(&str, &str)> = Vec::new();
        for ((c, n), (_, _, is_var)) in param_cs.iter().zip(o.params.iter()) {
            if !*is_var && dropped.contains(n.as_str()) {
                pframe_params.push((c.as_str(), n.as_str()));
            }
        }
        let mut pframe_decls: Vec<(&str, &str)> = Vec::new();
        let mut local_decls: Vec<(&str, &str, &Ty)> = Vec::new();
        for ((c, n), (t, _)) in decl_cs.iter().zip(o.decls.iter()) {
            if dropped.contains(n.as_str()) {
                pframe_decls.push((c.as_str(), n.as_str()));
            } else {
                local_decls.push((c.as_str(), n.as_str(), t));
            }
        }
        let has_pclean = !pframe_params.is_empty() || !pframe_decls.is_empty();
        if has_pclean {
            let mut pf = format!("typedef struct {cn}_pframe {{\n    rt_pclean rt_pc;\n");
            for (c, n) in &pframe_params {
                pf.push_str(&format!("    {c} {n};\n"));
            }
            for (c, n) in &pframe_decls {
                pf.push_str(&format!("    {c} {n};\n"));
            }
            pf.push_str(&format!("}} {cn}_pframe;\n"));
            let mut drop = format!("static void {cn}_pdrop(void* hh) {{\n    {cn}_pframe* f = ({cn}_pframe*)hh;\n    (void)f;\n");
            for place in drop_order(&o.drops) {
                drop.push_str(&format!("    {}\n", frame_release(place, &uw, &regs)));
            }
            drop.push_str("}\n");
            let drop = self.replace_refs(&drop)?;
            let drop = rewrite_plain_fields(&drop, &dropped, "f->");
            defs.push_str(&pf);
            defs.push_str(&drop);
            body = rewrite_plain_fields(&body, &dropped, "f_.");
        }
        let mut prologue = String::new();
        for (c, n, t) in local_decls {
            prologue.push_str(&format!("    {} {} = {};\n    (void){};\n", c, n, self.zero_init(t), n));
        }
        if has_pclean {
            prologue.push_str(&format!("    {cn}_pframe f_;\n    memset(&f_, 0, sizeof f_);\n"));
            for (_, n) in &pframe_params {
                prologue.push_str(&format!("    f_.{n} = {n};\n"));
            }
            prologue.push_str("    rt_pclean* rt_pm_ = rt_tasks[rt_cur]->pclean;\n");
            prologue.push_str(&format!("    f_.rt_pc.fn = {cn}_pdrop;\n    f_.rt_pc.next = rt_pm_;\n    rt_tasks[rt_cur]->pclean = &f_.rt_pc;\n"));
        }
        if has_slots {
            prologue.push_str("    int rt_smark_ = rt_slot_mark();\n");
        }
        let mut exit_cleanup = String::new();
        if has_slots {
            exit_cleanup.push_str("rt_slot_pop(rt_smark_); ");
        }
        if has_pclean {
            exit_cleanup.push_str("rt_tasks[rt_cur]->pclean = rt_pm_; ");
        }
        let body = body.replace("/*RT_PLAIN_EXIT*/ ", &exit_cleanup).replace("/*RT_PLAIN_EXIT*/", &exit_cleanup);
        Ok((prologue, body))
    }

    fn assemble(mut self) -> R<Parts> {
        let outs = std::mem::take(&mut self.outs);
        let chan_flags = self.chan_local()?;
        // Lane 492: bit 2 of a site's flag says the creation is counted (`rt_chan_new`).
        let counted = self.chan_counted()?;
        let chan_flags: Vec<u8> = chan_flags.iter().zip(counted.iter()).map(|(f, c)| *f | if *c { 4 } else { 0 }).collect();
        // `RT_CHLOC_<n>_` is a macro, not a text marker: a user string literal that contains the same characters is not touched.
        // The flags stay in `Parts.chan_flags`: the one-file output defines them all before the types (`after_runtime`), a split
        // build defines in each unit only the ones its text uses (`chan_defines_for`, lane 388), so `rt.h` does not depend on them.
        let mut frames = String::new();
        let mut protos = String::new();
        if self.owed_used {
            protos.push_str("static int64_t tc_owed;\n");
        }
        // Rule R, loop extension (lane 065h): gcc -O2 also ICEs when a plain helper holding a loop is inlined into a function
        // holding a musttail, directly or through loop-free plain helpers. Only programs with a musttail pay.
        let mut loop_reached: std::collections::BTreeSet<usize> = Default::default();
        {
            let mut work: Vec<usize> = outs.iter().filter(|o| o.has_musttail).map(|o| o.index).collect();
            let mut seen: std::collections::BTreeSet<usize> = work.iter().copied().collect();
            while let Some(a) = work.pop() {
                for (_, b) in self.plain_edges.range((a, 0)..=(a, usize::MAX)) {
                    loop_reached.insert(*b);
                    if seen.insert(*b) {
                        work.push(*b);
                    }
                }
            }
        }
        let mut fn_defs: Vec<(usize, String)> = Vec::new();
        let mut fn_decls: BTreeMap<usize, FnDecl> = BTreeMap::new();
        let nofp = if self.nofp { "RT_SM_NOFP " } else { "" };
        let mut dispatch = format!("{}int rt_step_dispatch(rt_fhdr* h) {{\n    switch (h->fn) {{\n", nofp);
        let mut drop_dispatch = String::from("void rt_frame_drop(rt_fhdr* h) {\n    switch (h->fn) {\n");
        // Lane 522 (B-1209): `rt_frame_enter` registers the resource parameters of a spawn target's frame that never stepped (its
        // riverflow was cancelled before its first run), with the text its state-0 prologue would have run.
        let mut enter_dispatch = String::from("void rt_frame_enter(rt_fhdr* h) {\n    switch (h->fn) {\n");
        let spawn_targets: std::collections::BTreeSet<usize> = self.facts.spawns.iter().map(|s| s.1).collect();
        for o in &outs {
            let fi = o.index;
            let cn = self.cnames[fi].clone();
            let ret_c = self.cty(&o.ret)?;
            let mut param_cs = Vec::new();
            for (t, n, is_var) in &o.params {
                let c = self.cty(t)?;
                param_cs.push((if *is_var { format!("{}*", c) } else { c }, n.clone()));
            }
            let mut decl_cs = Vec::new();
            for (t, n) in &o.decls {
                decl_cs.push((self.cty(t)?, n.clone()));
            }
            let body = self.replace_refs(&o.body)?;
            let ld = { let l = line_directive(self.fns[fi].def.line); if l.is_empty() { l } else { format!("{}\n", l) } };
            let mut defs = String::new();
            if !o.preamble.is_empty() {
                defs.push_str(&o.preamble);
            }
            // Lane 134: `RT_HS_<C name>_` is 1 when the function may hold copies of a handle (`Fx::handle_shared`, decided for the
            // whole function), so none of its detaches runs. It is a macro, not a text marker (a user string literal that contains
            // the same characters is not touched), defined with the function's own text: no other unit and no header depends on it.
            if let Some(shared) = o.hs {
                defs.push_str(&format!("#define RT_HS_{}_ {}\n", cn, shared as u8));
            }
            let plist = if param_cs.is_empty() {
                "void".to_string()
            } else {
                // A `var` parameter is `restrict`: the caller passes its own slot, and no other name reaches it (R-VAR-4).
                // Proof sites: R-VAR-4 (E0118) rejects a call that names or borrows the root of a `var` argument in
                // another argument, and rejects the same inside the callee; R-SLC-2 freezes a root while a slice of it
                // lives. A `c.ends_with('*')` parameter is exactly a `var` slot (`borrow` and `unique` are by-value
                // structs, which gcc cannot qualify: lane 021 finding). `--no-restrict` leaves the qualifier out.
                let restrict = if NO_RESTRICT.with(|c| c.get()) { "" } else { " restrict" };
                param_cs
                    .iter()
                    .zip(o.params.iter())
                    .map(|((c, n), (_, _, is_var))| if *is_var { format!("{}{} {}", c, restrict, n) } else { format!("{} {}", c, n) })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if o.wrap {
                // Lane 070 & B-2298: the body is a plain C function, wrapped with a pclean frame and slot mark when needed so a
                // contained failure unwinds its resources and owned values before longjmp destroys the C stack frame.
                let (prologue, plain_body) = self.wrap_plain_fn(fi, &cn, o, &param_cs, &decl_cs, body, &mut defs)?;
                let noinline = o.has_goto || (o.has_loop && loop_reached.contains(&fi));
                let attr = if noinline { "__attribute__((noinline)) " } else { "" };
                let mut s = format!("{}static {}{} {}__body({}) {{\n", ld, attr, ret_c, cn, plist);
                if self.lib_mode {
                    for (_, n) in &param_cs {
                        s.push_str(&format!("    (void){};\n", n));
                    }
                }
                s.push_str(&prologue);
                s.push_str(&plain_body);
                s.push_str("}\n");
                defs.push_str(&s);
                let mut fields = format!("    rt_fhdr h;\n    {} ret;\n    int smark;\n", ret_c);
                for (c, n) in &param_cs {
                    fields.push_str(&format!("    {} {};\n", c, n));
                }
                let frame = format!("typedef struct {i}_frame {{\n{f}}} {i}_frame;\n", i = cn, f = fields);
                frames.push_str(&frame);
                let new_proto = format!("{i}_frame* {i}_new({p});\n", i = cn, p = plist);
                let step_proto = format!("int {i}_step(rt_fhdr* hh);\nvoid {i}_drop(rt_fhdr* hh);\n", i = cn);
                protos.push_str(&new_proto);
                protos.push_str(&step_proto);
                fn_decls.insert(fi, FnDecl { sm: true, proto: String::new(), frame, new_proto, step_proto });
                let mut newf = format!(
                    "{ld}{c}_frame* {c}_new({p}) {{\n    {c}_frame* f = ({c}_frame*)rt_frame_alloc(sizeof({c}_frame), 0, 0);\n    f->h.fn = {i};\n    f->h.state = 0;\n    f->h.ret = &f->ret;\n    f->h.retsz = sizeof f->ret;\n",
                    i = fi,
                    c = cn,
                    ld = ld,
                    p = plist
                );
                for (_, n) in &param_cs {
                    newf.push_str(&format!("    f->{n} = {n};\n", n = n));
                }
                newf.push_str("    return f;\n}\n");
                let args = param_cs.iter().map(|(_, n)| format!("f->{}", n)).collect::<Vec<_>>().join(", ");
                let step = format!(
                    "{ld}{nofp}int {c}_step(rt_fhdr* hh) {{\n    {c}_frame* f = ({c}_frame*)hh;\n    f->ret = {c}__body({a});\n    return RT_RET;\n}}\n",
                    c = cn,
                    ld = ld,
                    nofp = nofp,
                    a = args
                );
                let drop = format!("void {c}_drop(rt_fhdr* hh) {{\n    (void)hh;\n}}\n", c = cn);
                defs.push_str(&newf);
                defs.push_str(&step);
                defs.push_str(&drop);
                dispatch.push_str(&format!("        case {}: return {}_step(h);\n", fi, cn));
                drop_dispatch.push_str(&format!("        case {}: {}_drop(h); break;\n", fi, cn));
            } else if !o.sm {
                // clang (macOS) may turn a plain call into a tail call and a musttail function must see it; it only honours
                // `disable_tail_calls` on a prototype that comes before the first use, so a musttail function carries RT_OS_TAILFN
                // there. Linux and portable text is unchanged.
                let vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
                let tailfn = if o.has_musttail && rt_os() == RtOs::Macos { "RT_OS_TAILFN " } else { "" };
                let proto = format!("{}{}{} {}({});\n", vis, tailfn, ret_c, cn, plist);
                protos.push_str(&proto);
                fn_decls.insert(fi, FnDecl { sm: false, proto, frame: String::new(), new_proto: String::new(), step_proto: String::new() });
                // Rule R (lane 065g): a self-loop is always out of line; a musttail function only if a plain call reaches it.
                let is_defun_call = self.fns[fi].def.name.starts_with("Fn$") && self.fns[fi].def.name.ends_with("$call");
                let noinline = (!is_defun_call && o.has_goto) || (o.has_musttail && self.plain_called.contains(&fi)) || (o.has_loop && loop_reached.contains(&fi));
                let attr = if noinline {
                    "__attribute__((noinline)) "
                } else if self.fns[fi].inl {
                    "inline __attribute__((always_inline)) "
                } else {
                    ""
                };
                let (prologue, plain_body) = self.wrap_plain_fn(fi, &cn, o, &param_cs, &decl_cs, body, &mut defs)?;
                let mut s = format!("{}{}{}{} {}({}) {{\n", ld, vis, attr, ret_c, cn, plist);
                if self.lib_mode {
                    for (_, n) in &param_cs {
                        s.push_str(&format!("    (void){};\n", n));
                    }
                }
                s.push_str(&prologue);
                s.push_str(&plain_body);
                s.push_str("}\n");
                defs.push_str(&s);
            } else {
                let mut fields = format!("    rt_fhdr h;\n    {} ret;\n    int smark;\n", ret_c);
                // Frame layout (lanes 029, 140): the header, the result and the saved mark come first, then the parameters, then
                // every place `fN_drop` frees, then the other locals and temporaries. Only the dropped places are zeroed at
                // creation (`zo`, `zn`): a place the cancel path frees may not be assigned yet, so it must read as an empty
                // Bytes. `_new` assigns the header, the result pointer and every parameter before it returns the frame, the
                // result is written before the caller reads it (`child` is written at each call), and every other local is
                // assigned where its `let` or its expression is emitted, before any later statement reads it.
                let dropped: std::collections::BTreeSet<&str> = o.drops.iter().filter_map(|d| entry_place(d).strip_prefix("f->")).collect();
                // Lane 138 (L1): a temporary that no resume crosses and `fN_drop` does not read is a C local of the step function;
                // the others are frame fields (`frame_live.rs`).
                // Lane 138 (L5): a block that pushes no resource slot needs no mark and no pop.
                let body = if frame_locals_on() { crate::frame_live::drop_slot_marks(&body) } else { body };
                let dnames: Vec<String> = o.decls.iter().map(|(_, n)| n.clone()).collect();
                let dplaces: Vec<String> = o.drops.iter().map(|d| entry_place(d).to_string()).collect();
                let verdict = if frame_locals_on() {
                    crate::frame_live::analyze(&body, &dnames, &dplaces)
                } else {
                    crate::frame_live::Verdict { frame: dnames.iter().map(|n| (n.clone(), crate::frame_live::Why::Crossing)).collect(), locals: Default::default() }
                };
                let mut body = crate::frame_live::demote(&body, &verdict.locals);
                // Risk (e): a demoted name that is still a frame reference in the text would read a field that no longer exists
                // (the C compiler would catch the missing member; this says why).
                if let Some(n) = crate::frame_live::leftover(&body, &verdict.locals) {
                    return unsup(&format!("internal: `{}`: frame field `{}` is a C local but the body still reads `f->{}`", self.fns[fi].def.name, n, n), self.fns[fi].def.line);
                }
                if poison_locals() && !verdict.locals.is_empty() {
                    // Test mode (risk a): every C local is overwritten at each resume, so a read of a value that was not live
                    // across the resume reads garbage and the differential corpus shows it.
                    let poison: String = verdict.locals.iter().map(|n| format!(" memset(&{n}, 0xA5, sizeof {n});", n = n)).collect();
                    for k in &o.resumes {
                        body = body.replace(&format!("R{}: ;\n", k), &format!("R{}: ;{}\n", k, poison));
                    }
                }
                let mut local_text = String::new();
                for ((c, n), (t, _)) in decl_cs.iter().zip(o.decls.iter()) {
                    if verdict.locals.contains(n) {
                        local_text.push_str(&format!("    {} {} = {};\n    (void){};\n", c, n, self.zero_init(t), n));
                    }
                }
                if report_frames() {
                    let mut r = format!("/* frame {}:", cn);
                    for (c, n) in &param_cs {
                        let _ = c;
                        r.push_str(&format!(" {}=param", n));
                    }
                    for (n, w) in &verdict.frame {
                        r.push_str(&format!(" {}={}", n, match w { crate::frame_live::Why::Crossing => "crossing", crate::frame_live::Why::Drop => "drop", crate::frame_live::Why::Escape => "escape" }));
                    }
                    r.push_str(" */\n");
                    defs.push_str(&r);
                }
                let decl_cs: Vec<(String, String)> = decl_cs.into_iter().filter(|(_, n)| !verdict.locals.contains(n)).collect();
                let (zeroed_decls, plain_decls): (Vec<_>, Vec<_>) = decl_cs.iter().partition(|(_, n)| dropped.contains(n.as_str()));
                for (c, n) in &param_cs {
                    fields.push_str(&format!("    {} {};\n", c, n));
                }
                for (c, n) in &zeroed_decls {
                    fields.push_str(&format!("    {} {};\n", c, n));
                }
                let (zo, zn) = match (zeroed_decls.first(), plain_decls.first()) {
                    (None, _) => ("0".to_string(), "0".to_string()),
                    (Some((_, z)), Some((_, n))) => (format!("offsetof({}_frame, {})", cn, z), format!("offsetof({}_frame, {}) - offsetof({}_frame, {})", cn, n, cn, z)),
                    (Some((_, z)), None) => (format!("offsetof({}_frame, {})", cn, z), format!("sizeof({}_frame) - offsetof({}_frame, {})", cn, cn, z)),
                };
                for (c, n) in &plain_decls {
                    fields.push_str(&format!("    {} {};\n", c, n));
                }
                let frame = format!("typedef struct {i}_frame {{\n{f}}} {i}_frame;\n", i = cn, f = fields);
                frames.push_str(&frame);
                let new_proto = format!("{i}_frame* {i}_new({p});\n", i = cn, p = plist);
                let step_proto = format!("int {i}_step(rt_fhdr* hh);\nvoid {i}_drop(rt_fhdr* hh);\n", i = cn);
                protos.push_str(&new_proto);
                protos.push_str(&step_proto);
                fn_decls.insert(fi, FnDecl { sm: true, proto: String::new(), frame, new_proto, step_proto });
                let mut newf = format!(
                    "{ld}{c}_frame* {c}_new({p}) {{\n    {c}_frame* f = ({c}_frame*)rt_frame_alloc(sizeof({c}_frame), {zo}, {zn});\n    f->h.fn = {i};\n    f->h.state = 0;\n    f->h.ret = &f->ret;\n    f->h.retsz = sizeof f->ret;\n",
                    i = fi,
                    c = cn,
                    ld = ld,
                    p = plist,
                    zo = zo,
                    zn = zn
                );
                for (_, n) in &param_cs {
                    newf.push_str(&format!("    f->{n} = {n};\n", n = n));
                }
                newf.push_str("    return f;\n}\n");
                let mut step = format!(
                    "{ld}{nofp}int {c}_step(rt_fhdr* hh) {{\n    {c}_frame* f = ({c}_frame*)hh;\n{l}    switch (f->h.state) {{\n        case 0: break;\n",
                    c = cn,
                    ld = ld,
                    nofp = nofp,
                    l = local_text
                );
                for k in &o.resumes {
                    // A direct call stores its resume state negated (lane 285, `call_user`).
                    let neg = if o.direct_resumes.contains(k) { "-" } else { "" };
                    step.push_str(&format!("        case {neg}{k}: goto R{k};\n", k = k, neg = neg));
                }
                step.push_str("    }\n");
                step.push_str(&body);
                step.push_str("}\n");
                let mut drop = format!("void {c}_drop(rt_fhdr* hh) {{\n    {c}_frame* f = ({c}_frame*)hh;\n    (void)f;\n", c = cn);
                let uw = self.uw_opts.remove(&fi).unwrap_or_default();
                let regs = self.uw_regs.remove(&fi).unwrap_or_default();
                for place in drop_order(&o.drops) {
                    drop.push_str(&format!("    {}\n", frame_release(place, &uw, &regs)));
                }
                drop.push_str("}\n");
                let drop = self.replace_refs(&drop)?;
                defs.push_str(&newf);
                defs.push_str(&step);
                defs.push_str(&drop);
                if spawn_targets.contains(&fi) {
                    let mut regs = Vec::new();
                    let param_serials = self.res_param_serials.remove(&fi).unwrap_or_default();
                    for ((t, n, is_var), _) in o.params.iter().zip(0..) {
                        let place = if *is_var { format!("(*f->{})", n) } else { format!("f->{}", n) };
                        if let Some(entries) = param_serials.get(&place) {
                            for (node_expr, tag_opt, ser, k) in entries {
                                let init = match tag_opt {
                                    Some(tag) => format!("{ser} = ({p}.tag == {tag} && {ne} != NULL) ? (*{ne}).f_rt_serial : 0;", ser = ser, p = place, tag = tag, ne = node_expr),
                                    None => format!("{ser} = ({ne} != NULL) ? (*{ne}).f_rt_serial : 0;", ser = ser, ne = node_expr),
                                };
                                regs.push(init);
                                regs.push(format!("rt_slot_push(&{ne}, &{ser}, sizeof({ne}), {k});", ne = node_expr, ser = ser, k = k));
                            }
                        } else {
                            regs.extend(self.resource_regs(&place, t));
                        }
                    }
                    if !regs.is_empty() {
                        let mut enter = format!("void {c}_enter(rt_fhdr* hh) {{\n    {c}_frame* f = ({c}_frame*)hh;\n", c = cn);
                        for r in &regs {
                            enter.push_str(&format!("    {}\n", r));
                        }
                        enter.push_str("}\n");
                        defs.push_str(&enter);
                        if let Some(d) = fn_decls.get_mut(&fi) {
                            d.step_proto.push_str(&format!("void {}_enter(rt_fhdr* hh);\n", cn));
                        }
                        protos.push_str(&format!("void {}_enter(rt_fhdr* hh);\n", cn));
                        enter_dispatch.push_str(&format!("        case {}: {}_enter(h); break;\n", fi, cn));
                    }
                }
                dispatch.push_str(&format!("        case {}: return {}_step(h);\n", fi, cn));
                drop_dispatch.push_str(&format!("        case {}: {}_drop(h); break;\n", fi, cn));
            }
            if !ld.is_empty() {
                // The generated text after the function is not Caiman source: reports must not blame the last `.cm` line.
                defs.push_str("#line 1 \"caiman_generated.c\"\n");
            }
            fn_defs.push((fi, defs));
        }
        if self.uses_syncx {
            self.ensure_syncx_rt();
            dispatch.push_str("        case -2: { typedef struct { rt_fhdr h; rt_unit ret; rt_syncx_res res; } rt_syncx_uw_f_; rt_syncx_uw_f_* f_ = (rt_syncx_uw_f_*)h; rt_syncx_close_res(f_->res.handle, f_->res.kind); return RT_RET; }\n");
            drop_dispatch.push_str("        case -2: break;\n");
        }
        dispatch.push_str("        default: break;\n    }\n    return RT_UNWOUND;\n}\n");
        drop_dispatch.push_str("        default: break;\n    }\n}\n");
        dispatch.push_str(&drop_dispatch);
        enter_dispatch.push_str("        default: break;\n    }\n}\n");
        dispatch.push_str(&enter_dispatch);
        // The on_unwind table (`rt_uwtab`, one entry per resource type with an on_unwind) and the frame of each
        // unwinder, built from its value (`rt_uw_new`).
        let mut uwtab = String::new();
        let mut uwnew = if self.lib_mode {
            String::from("rt_fhdr* rt_uw_new(int k, void* v) {\n    (void)v;\n    switch (k) {\n")
        } else {
            String::from("rt_fhdr* rt_uw_new(int k, void* v) {\n    switch (k) {\n")
        };
        if self.unw_list.is_empty() {
            uwtab.push_str("{ 0, 0, 0, 0 }");
        }
        for (k, (tn, fi, dl)) in self.unw_list.clone().iter().enumerate() {
            if *fi == HOST_UNWIND {
                // The runtime closes the descriptor of a host resource itself (an empty name, rt_next_unwind).
                uwtab.push_str(&format!("    {{ \"\", \"{}\", 0, INT64_C(0) }},\n", c_escape(tn)));
                continue;
            }
            if *fi == SYNCX_UNWIND {
                uwtab.push_str(&format!("    {{ \"__syncx_uw\", \"{}\", 0, INT64_C(0) }},\n", c_escape(tn)));
                uwnew.push_str(&format!(
                    "        case {}: {{ typedef struct {{ rt_fhdr h; rt_unit ret; rt_syncx_res res; }} rt_syncx_uw_f_; rt_syncx_uw_f_* f_ = (rt_syncx_uw_f_*)rt_frame_alloc(sizeof(rt_syncx_uw_f_), 0, 0); f_->h.fn = -2; f_->h.state = 0; f_->h.ret = &f_->ret; f_->h.retsz = sizeof f_->ret; f_->res = *(rt_syncx_res*)v; return (rt_fhdr*)f_; }}\n",
                    k
                ));
                continue;
            }
            let fname = self.fns[*fi].def.name.clone();
            let (has_dl, dlv) = match dl {
                Some(d) => (1, *d),
                None => (0, 0),
            };
            uwtab.push_str(&format!("    {{ \"{}\", \"{}\", {}, INT64_C({}) }},\n", c_escape(&fname), c_escape(tn), has_dl, dlv));
            let ct = self.cty(&Ty::Named(tn.clone()))?;
            uwnew.push_str(&format!("        case {}: return (rt_fhdr*){}_new(*({}*)v);\n", k, self.cnames[*fi], ct));
        }
        uwnew.push_str("        default: break;\n    }\n    return NULL;\n}\n");
        let uwtab_text = format!("const rt_uwinfo rt_uwtab[] = {{\n{}}};\n", uwtab);
        dispatch.push_str(&uwtab_text);
        dispatch.push_str(&uwnew);
        // The helpers, until none is left (a helper can need another).
        let mut helper_protos = String::new();
        let mut helper_defs = String::new();
        let mut helper_decls: BTreeMap<String, String> = BTreeMap::new();
        while let Some((kind, name, t)) = self.helper_queue.pop() {
            let (p, d) = self.gen_helper(kind, &name, &t)?;
            helper_protos.push_str(&p);
            helper_defs.push_str(&d);
            helper_decls.insert(name, p);
        }
        // Lane 540 (D1): the glue function of each plain record or enum a counted-holder call names (`cs_code`, kind `T`): one function per
        // type, emitted only when a function, a helper or another glue function calls it.
        {
            let mut glue: BTreeMap<String, (String, String)> = BTreeMap::new();
            loop {
                let todo: Vec<String> = self.glue.borrow().iter().filter(|n| !glue.contains_key(*n)).cloned().collect();
                if todo.is_empty() {
                    break;
                }
                for n in todo {
                    let pd = self.gen_glue(&n)?;
                    glue.insert(n, pd);
                }
            }
            let calls = |text: &str, n: &str| text.contains(&format!("csg_{}(", self.type_cn(n)));
            let mut need: Vec<String> = glue.keys().filter(|n| fn_defs.iter().any(|(_, d)| calls(d, n)) || calls(&dispatch, n) || calls(&helper_defs, n)).cloned().collect();
            let mut i = 0;
            while i < need.len() {
                let body = glue[&need[i]].1.clone();
                for n in glue.keys() {
                    if !need.contains(n) && calls(&body, n) {
                        need.push(n.clone());
                    }
                }
                i += 1;
            }
            need.sort();
            for n in need {
                let (p, d) = glue.remove(&n).expect("generated above");
                helper_protos.push_str(&p);
                helper_defs.push_str(&d);
                helper_decls.insert(format!("csg_{}", self.type_cn(&n)), p);
            }
        }
        let mut statics = String::new();
        let mut static_decls: BTreeMap<String, String> = BTreeMap::new();
        let static_vis = if self.lib_mode { "static CM_UNUSED " } else { "" };
        for (name, t, init) in self.statics.clone() {
            let c = self.cty(&t)?;
            let sn = self.static_cn(&name).to_string();
            statics.push_str(&format!("{}const {} g_{} = {};\n", static_vis, c, sn, init));
            static_decls.insert(format!("g_{}", sn), format!("extern const {} g_{};\n", c, sn));
        }
        let main_fn = if self.lib_mode {
            String::new()
        } else {
            let main_idx = self.fn_idx["main"];
            let main_line = self.fns[main_idx].def.line;
            let root = self.prof.as_mut().and_then(|p| p.take_root(main_line));
            match root {
                Some(k) => format!(
                    "\nint main(int argc, char** argv) {{\n    rt_argc = argc;\n    rt_argv = argv;\n    rt_init_process();\n    RT_AT({});\n    rt_fhdr* root_ = (rt_fhdr*){}_new();\n    RT_AT(0);\n    return rt_main_big(root_);\n}}\n",
                    k, self.cnames[main_idx]
                ),
                None => format!(
                    "\nint main(int argc, char** argv) {{\n    rt_argc = argc;\n    rt_argv = argv;\n    rt_init_process();\n    return rt_main_big((rt_fhdr*){}_new());\n}}\n",
                    self.cnames[main_idx]
                ),
            }
        };
        let export_wrappers = if self.lib_mode {
            self.gen_export_wrappers()?
        } else {
            String::new()
        };
        let foreign = self.foreign_block()?;
        let uses_blocking = self.fns.iter().any(|f| crate::types::is_foreign_blocking(f.def));
        let has_user_unwinds = self.unw_list.iter().any(|(_, fi, _)| *fi != HOST_UNWIND);
        let ro_preamble = if self.lib_mode { crate::rodata_lib::emit_cgen_preamble() } else { String::new() };
        let need_float_rt = self.uses_float
            && (!self.lib_mode
                || fn_defs.iter().any(|(_, d)| {
                    d.contains("rt_parse_float") || d.contains("rt_bytes_parse_float") || d.contains("rt_float_text")
                })
                || helper_defs.contains("rt_float_text"));
        Ok(Parts {
            lib_mode: self.lib_mode,
            has_user_unwinds,
            ro_preamble,
            foreign,
            uses_blocking,
            chan_flags,
            tydefs: format!("{}{}{}{}{}{}", if self.group.is_empty() { "" } else { RUNTIME_RC }, if need_float_rt { RUNTIME_FLOAT } else { "" }, if self.uses_cell { RUNTIME_CELL } else { "" }, if self.uses_par_threads { RUNTIME_PAR_THREADS } else { "" }, self.fwds.concat(), self.tydefs.concat()),
            statics,
            helper_protos,
            helper_defs,
            frames,
            protos,
            fn_defs,
            fn_decls,
            helper_decls,
            static_decls,
            dispatch,
            main_fn: perf_main(main_fn),
            export_wrappers,
            cnames: self.cnames.clone(),
            prof: self.prof.take(),
        })
    }

    fn is_reserved_export_header_ident(base: &str, sym: &str) -> bool {
        if base.is_empty()
            || base == "_"
            || base == "_cm"
            || base == "rt"
            || base.starts_with(|c: char| c.is_ascii_digit())
            || base.starts_with("_cm_")
            || base.starts_with("__")
            || (base.starts_with('_') && base.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()))
            || base.starts_with("cm_runtime")
            || base.starts_with("rt_")
            || base == sym
        {
            return true;
        }
        matches!(
            base,
            // ISO C11 / C23 keywords
            "auto"
                | "break"
                | "case"
                | "char"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extern"
                | "float"
                | "for"
                | "goto"
                | "if"
                | "inline"
                | "int"
                | "long"
                | "register"
                | "restrict"
                | "return"
                | "short"
                | "signed"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "typedef"
                | "union"
                | "unsigned"
                | "void"
                | "volatile"
                | "while"
                | "alignas"
                | "alignof"
                | "static_assert"
                | "thread_local"
                | "typeof"
                | "typeof_unqual"
                // C++ keywords (generated `<stem>.h` supports `#ifdef __cplusplus extern "C"`)
                | "and"
                | "and_eq"
                | "asm"
                | "bitand"
                | "bitor"
                | "catch"
                | "char8_t"
                | "char16_t"
                | "char32_t"
                | "class"
                | "compl"
                | "concept"
                | "const_cast"
                | "consteval"
                | "constexpr"
                | "constinit"
                | "co_await"
                | "co_return"
                | "co_yield"
                | "decltype"
                | "delete"
                | "dynamic_cast"
                | "explicit"
                | "export"
                | "friend"
                | "mutable"
                | "namespace"
                | "new"
                | "noexcept"
                | "not"
                | "not_eq"
                | "nullptr"
                | "operator"
                | "or"
                | "or_eq"
                | "private"
                | "protected"
                | "public"
                | "reinterpret_cast"
                | "requires"
                | "static_cast"
                | "template"
                | "this"
                | "throw"
                | "try"
                | "typeid"
                | "typename"
                | "using"
                | "virtual"
                | "wchar_t"
                | "xor"
                | "xor_eq"
                // `<stdint.h>`, `<stddef.h>`, `<stdbool.h>` types and macros
                | "bool"
                | "true"
                | "false"
                | "size_t"
                | "ptrdiff_t"
                | "max_align_t"
                | "nullptr_t"
                | "NULL"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "intptr_t"
                | "uintptr_t"
                | "intmax_t"
                | "uintmax_t"
                | "int_least8_t"
                | "int_least16_t"
                | "int_least32_t"
                | "int_least64_t"
                | "uint_least8_t"
                | "uint_least16_t"
                | "uint_least32_t"
                | "uint_least64_t"
                | "int_fast8_t"
                | "int_fast16_t"
                | "int_fast32_t"
                | "int_fast64_t"
                | "uint_fast8_t"
                | "uint_fast16_t"
                | "uint_fast32_t"
                | "uint_fast64_t"
                | "SIZE_MAX"
                | "PTRDIFF_MIN"
                | "PTRDIFF_MAX"
                | "INT8_MIN"
                | "INT16_MIN"
                | "INT32_MIN"
                | "INT64_MIN"
                | "INT8_MAX"
                | "INT16_MAX"
                | "INT32_MAX"
                | "INT64_MAX"
                | "UINT8_MAX"
                | "UINT16_MAX"
                | "UINT32_MAX"
                | "UINT64_MAX"
                | "INTPTR_MIN"
                | "INTPTR_MAX"
                | "UINTPTR_MAX"
                | "INTMAX_MIN"
                | "INTMAX_MAX"
                | "UINTMAX_MAX"
                | "WCHAR_MIN"
                | "WCHAR_MAX"
                | "WINT_MIN"
                | "WINT_MAX"
                | "SIG_ATOMIC_MIN"
                | "SIG_ATOMIC_MAX"
        )
    }

    fn export_param_c(&mut self, fi: usize) -> R<(String, String, Vec<(String, crate::types::CAbi, String)>)> {
        let (sm, fname, sym, ret_ty, param_tys, ast_params) = {
            let f = &self.fns[fi];
            let sym = f
                .def
                .export_symbol()
                .ok_or_else(|| format!("cgen: `@export` on `{}` is missing `symbol:`", f.def.name))?
                .to_string();
            (f.sm, f.def.name.clone(), sym, f.ret.clone(), f.params.clone(), f.def.params.clone())
        };
        if sm {
            return Err(format!("cgen: unsupported: `@export` function `{}` cannot be a state machine", fname));
        }
        let ret_c = if matches!(ret_ty, Ty::Unit) {
            "void".to_string()
        } else {
            self.cty(&ret_ty)?
        };
        let mut used_names: HashSet<String> = HashSet::new();
        let mut out_params = Vec::with_capacity(ast_params.len());
        for (pi, p) in ast_params.iter().enumerate() {
            let abi = crate::types::export_param_abi(&p.ty, &self.ftypes)
                .map_err(|why| format!("cgen: `@export` parameter `{}` of `{}`: {}", p.name, self.fns[fi].def.name, why))?;
            let mut base: String = p
                .name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                .collect();
            let needs_len = matches!(
                abi,
                crate::types::CAbi::BorrowBytes
                    | crate::types::CAbi::BorrowStr
                    | crate::types::CAbi::VarBytes
                    | crate::types::CAbi::BorrowSliceFloat
                    | crate::types::CAbi::VarSliceFloat
                    | crate::types::CAbi::BorrowSliceInt
                    | crate::types::CAbi::VarSliceInt
            );
            let is_bad = |cand: &str, used: &HashSet<String>| -> bool {
                used.contains(cand)
                    || Self::is_reserved_export_header_ident(cand, &sym)
                    || (needs_len && {
                        let cand_n = format!("{}_n", cand);
                        used.contains(&cand_n) || Self::is_reserved_export_header_ident(&cand_n, &sym)
                    })
            };
            if Self::is_reserved_export_header_ident(&base, &sym)
                || (needs_len && Self::is_reserved_export_header_ident(&format!("{}_n", base), &sym))
            {
                base = format!("p{}", pi);
            }
            if is_bad(&base, &used_names) {
                let stem_cand = format!("{}_{}", base, pi);
                if !is_bad(&stem_cand, &used_names) {
                    base = stem_cand;
                } else {
                    let mut k = 0usize;
                    loop {
                        let cand = if k == 0 {
                            format!("p{}", pi)
                        } else {
                            format!("p{}_{}", pi, k)
                        };
                        if !is_bad(&cand, &used_names) {
                            base = cand;
                            break;
                        }
                        k += 1;
                    }
                }
            }
            used_names.insert(base.clone());
            if needs_len {
                used_names.insert(format!("{}_n", base));
            }
            let cty = self.cty(&param_tys[pi])?;
            out_params.push((base, abi, cty));
        }
        Ok((ret_c, sym, out_params))
    }

    fn export_c_proto(ret_c: &str, sym: &str, params: &[(String, crate::types::CAbi, String)]) -> String {
        use crate::types::CAbi;
        if params.is_empty() {
            return format!("{} {}(void)", ret_c, sym);
        }
        let mut args = Vec::new();
        for (pn, abi, cty) in params {
            match abi {
                CAbi::Scalar => args.push(format!("{} {}", cty, pn)),
                CAbi::BorrowBytes => args.push(format!("const uint8_t* {}, size_t {}_n", pn, pn)),
                CAbi::BorrowStr => args.push(format!("const char* {}, size_t {}_n", pn, pn)),
                CAbi::VarBytes => args.push(format!("uint8_t* {}, size_t {}_n", pn, pn)),
                CAbi::BorrowSliceFloat => args.push(format!("const double* {}, size_t {}_n", pn, pn)),
                CAbi::VarSliceFloat => args.push(format!("double* {}, size_t {}_n", pn, pn)),
                CAbi::BorrowSliceInt => args.push(format!("const int64_t* {}, size_t {}_n", pn, pn)),
                CAbi::VarSliceInt => args.push(format!("int64_t* {}, size_t {}_n", pn, pn)),
                _ => {}
            }
        }
        format!("{} {}({})", ret_c, sym, args.join(", "))
    }

    fn gen_export_header(&mut self, stem: &str) -> R<String> {
        let mut guard: String = stem
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
            .collect();
        if guard.is_empty() || guard.starts_with(|c: char| c.is_ascii_digit()) {
            guard = format!("CM_{}", guard);
        }
        guard.push_str("_H");

        let mut h = String::new();
        h.push_str(&format!("#ifndef {}\n#define {}\n\n", guard, guard));
        h.push_str("#include <stdint.h>\n#include <stddef.h>\n#include <stdbool.h>\n\n");
        h.push_str("#ifdef __cplusplus\nextern \"C\" {\n#endif\n\n");
        h.push_str("void cm_runtime_init(void);\n");
        h.push_str("void cm_runtime_shutdown(void);\n");
        for fi in 0..self.fns.len() {
            if self.fns[fi].def.export_attr().is_none() {
                continue;
            }
            let (ret_c, sym, params) = self.export_param_c(fi)?;
            h.push_str(&Self::export_c_proto(&ret_c, &sym, &params));
            h.push_str(";\n");
        }
        h.push_str("\n#ifdef __cplusplus\n}\n#endif\n\n");
        h.push_str(&format!("#endif /* {} */\n", guard));
        Ok(h)
    }

    fn gen_export_wrappers(&mut self) -> R<String> {
        use crate::types::CAbi;
        let mut out = String::from("\n");
        out.push_str(
            "static int cm_runtime_initialized = 0;\n\n\
             CM_EXPORT_VIS void cm_runtime_init(void) {\n\
                 if (cm_runtime_initialized) return;\n\
                 cm_runtime_initialized = 1;\n\
                 rt_init_process();\n\
                 if (rt_ntasks == 0) {\n\
                     rt_task* t_ = (rt_task*)rt_alloc(sizeof(rt_task));\n\
                     t_->name = \"export\";\n\
                     t_->status = ST_READY;\n\
                     t_->wnext = -1;\n\
                     t_->num = 0;\n\
                     t_->jw = -1;\n\
                     rt_add_task(t_);\n\
                     rt_cur = 0;\n\
                 }\n\
             }\n\n\
             CM_EXPORT_VIS void cm_runtime_shutdown(void) {\n\
                 if (!cm_runtime_initialized) return;\n\
                 fflush(stdout);\n\
                 rt_chan_tables_release();\n\
                 rt_free_frames();\n\
                 rt_buf_free(&rt_sb);\n\
                 rt_release_all();\n\
                 rt_tasks = NULL;\n\
                 rt_tfree = NULL;\n\
                 rt_ntasks = 0;\n\
                 rt_captasks = 0;\n\
                 rt_tfh = -1;\n\
                 rt_tft = -1;\n\
                 rt_nspawned = 0;\n\
                 rt_cur = 0;\n\
                 rt_chans = NULL;\n\
                 rt_nchans = 0;\n\
                 rt_capchans = 0;\n\
                 rt_cfree = NULL;\n\
                 rt_cfh = -1;\n\
                 rt_cft = -1;\n\
                 rt_nchanmade = 0;\n\
                 rt_dead_tab = NULL;\n\
                 rt_dead_cap = 0;\n\
                 cm_runtime_initialized = 0;\n\
             }\n\n",
        );
        for fi in 0..self.fns.len() {
            if self.fns[fi].def.export_attr().is_none() {
                continue;
            }
            let cname = self.cnames[fi].clone();
            let (ret_c, sym, params) = self.export_param_c(fi)?;
            let wrap_params: Vec<(String, CAbi, String)> = params
                .iter()
                .enumerate()
                .map(|(pi, (_, abi, cty))| (format!("_cm_p{}", pi), abi.clone(), cty.clone()))
                .collect();
            let proto = Self::export_c_proto(&ret_c, &sym, &wrap_params);
            out.push_str(&format!("CM_EXPORT_VIS {} {{\n", proto));
            out.push_str("    if (__builtin_expect(!cm_runtime_initialized, 0)) cm_runtime_init();\n");
            let mut call_args = Vec::with_capacity(wrap_params.len());
            for (pi, (pn, abi, cty)) in wrap_params.iter().enumerate() {
                match abi {
                    CAbi::Scalar => {
                        call_args.push(pn.clone());
                    }
                    CAbi::BorrowBytes => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (size_t)RT_BYTES_MAX) rt_fail_s(\"bytes size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty borrow Bytes\");\n\
                             \x20   rt_bytes _cm_b{pi} = rt_bytes_new((int64_t){pn}_n);\n\
                             \x20   if ({pn}_n > 0) memcpy(_cm_b{pi}.p, {pn}, {pn}_n);\n",
                        ));
                        call_args.push(format!("_cm_b{}", pi));
                    }
                    CAbi::VarBytes => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (size_t)RT_BYTES_MAX) rt_fail_s(\"bytes size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty var Bytes\");\n\
                             \x20   rt_bytes _cm_b{pi} = rt_bytes_new((int64_t){pn}_n);\n\
                             \x20   if ({pn}_n > 0) memcpy(_cm_b{pi}.p, {pn}, {pn}_n);\n",
                        ));
                        call_args.push(format!("&_cm_b{}", pi));
                    }
                    CAbi::BorrowStr => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (size_t)RT_BYTES_MAX) rt_fail_s(\"string size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty borrow Str\");\n\
                             \x20   if ({pn}_n > 0 && !rt_utf8_ok((const unsigned char*){pn}, {pn}_n)) rt_fail_s(\"borrow Str is not valid UTF-8\");\n\
                             \x20   rt_str _cm_s{pi};\n\
                             \x20   if ({pn}_n == 0) {{\n\
                             \x20       _cm_s{pi} = (rt_str){{ \"\", 0, NULL }};\n\
                             \x20   }} else {{\n\
                             \x20       char* _cm_q{pi} = NULL;\n\
                             \x20       _cm_s{pi} = rt_str_new({pn}_n, &_cm_q{pi});\n\
                             \x20       memcpy(_cm_q{pi}, {pn}, {pn}_n);\n\
                             \x20   }}\n",
                        ));
                        call_args.push(format!("_cm_s{}", pi));
                    }
                    CAbi::BorrowSliceFloat => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (SIZE_MAX / sizeof(double)) || {pn}_n > (size_t)INT64_MAX) rt_fail_s(\"slice size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty borrow Slice\");\n\
                             \x20   {cty} _cm_sl{pi} = {{ (double*){pn}, (int64_t){pn}_n, (int64_t){pn}_n }};\n",
                        ));
                        call_args.push(format!("_cm_sl{}", pi));
                    }
                    CAbi::VarSliceFloat => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (SIZE_MAX / sizeof(double)) || {pn}_n > (size_t)INT64_MAX) rt_fail_s(\"slice size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty var Slice\");\n\
                             \x20   {cty} _cm_sl{pi} = {{ {pn}, (int64_t){pn}_n, (int64_t){pn}_n }};\n",
                        ));
                        call_args.push(format!("&_cm_sl{}", pi));
                    }
                    CAbi::BorrowSliceInt => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (SIZE_MAX / sizeof(int64_t)) || {pn}_n > (size_t)INT64_MAX) rt_fail_s(\"slice size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty borrow Slice\");\n\
                             \x20   {cty} _cm_sl{pi} = {{ (int64_t*){pn}, (int64_t){pn}_n, (int64_t){pn}_n }};\n",
                        ));
                        call_args.push(format!("_cm_sl{}", pi));
                    }
                    CAbi::VarSliceInt => {
                        out.push_str(&format!(
                            "    if ({pn}_n > (SIZE_MAX / sizeof(int64_t)) || {pn}_n > (size_t)INT64_MAX) rt_fail_s(\"slice size out of range\");\n\
                             \x20   if ({pn}_n > 0 && {pn} == NULL) rt_fail_s(\"null pointer for non-empty var Slice\");\n\
                             \x20   {cty} _cm_sl{pi} = {{ {pn}, (int64_t){pn}_n, (int64_t){pn}_n }};\n",
                        ));
                        call_args.push(format!("&_cm_sl{}", pi));
                    }
                    other => {
                        return Err(format!("cgen: unsupported `@export` parameter ABI `{:?}` in `{}`", other, sym));
                    }
                }
            }
            if ret_c == "void" {
                out.push_str(&format!("    {}({});\n", cname, call_args.join(", ")));
            } else {
                out.push_str(&format!("    {} _cm_ret = {}({});\n", ret_c, cname, call_args.join(", ")));
            }
            for (pi, (pn, abi, _)) in wrap_params.iter().enumerate() {
                match abi {
                    CAbi::BorrowBytes => {
                        out.push_str(&format!(
                            "    #ifdef RT_ARENA_GUARD\n    RT_BYTES_ARENA_CHK(_cm_b{pi});\n    #endif\n    rt_bytes_free(_cm_b{pi});\n",
                        ));
                    }
                    CAbi::VarBytes => {
                        out.push_str(&format!(
                            "    #ifdef RT_ARENA_GUARD\n    RT_BYTES_ARENA_CHK(_cm_b{pi});\n    #endif\n\
                             \x20   int64_t _cm_out_n{pi} = rt_bytes_len(_cm_b{pi});\n\
                             \x20   size_t _cm_copy_n{pi} = (_cm_out_n{pi} <= 0) ? 0 : (((size_t)_cm_out_n{pi} < {pn}_n) ? (size_t)_cm_out_n{pi} : {pn}_n);\n\
                             \x20   if (_cm_copy_n{pi} > 0 && _cm_b{pi}.p != NULL && {pn} != NULL) memcpy({pn}, _cm_b{pi}.p, _cm_copy_n{pi});\n\
                             \x20   rt_bytes_free(_cm_b{pi});\n",
                        ));
                    }
                    CAbi::BorrowStr => {
                        out.push_str(&format!("    rt_str_release(_cm_s{pi});\n"));
                    }
                    CAbi::Scalar
                    | CAbi::BorrowSliceFloat
                    | CAbi::VarSliceFloat
                    | CAbi::BorrowSliceInt
                    | CAbi::VarSliceInt => {}
                    _ => {}
                }
            }
            if ret_c != "void" {
                out.push_str("    return _cm_ret;\n");
            }
            out.push_str("}\n\n");
        }
        Ok(out)
    }
}

/// The emitted text, in parts. `single_file` joins them in the order of the one-file output; `header`
/// and `main_c` are the split build's `rt.h` and `main.c`.
struct Parts {
    lib_mode: bool,
    has_user_unwinds: bool,
    ro_preamble: String,
    /// Lane 221: the foreign block (`#include <header>` lines, then one prototype per `@foreign` symbol); empty when the
    /// program has neither. `single_file` and `header` place it after the runtime.
    foreign: String,
    /// Stage F3 (B-974): true when the pruned program declares at least one `blocking: true` `@foreign` function.
    uses_blocking: bool,
    /// The channel-locality flag of each channel creation site, by site index (`chan_local`: 0 not local, 1 local, 2 sealed).
    chan_flags: Vec<u8>,
    tydefs: String,
    statics: String,
    helper_protos: String,
    helper_defs: String,
    frames: String,
    protos: String,
    /// (function index, its C text), in program order.
    fn_defs: Vec<(usize, String)>,
    /// Each function's declarations, by function index (the split build picks from these per unit).
    fn_decls: BTreeMap<usize, FnDecl>,
    /// Each helper's prototype, by helper name.
    helper_decls: BTreeMap<String, String>,
    /// Each program constant's `extern` declaration, by `g_` name.
    static_decls: BTreeMap<String, String>,
    dispatch: String,
    main_fn: String,
    export_wrappers: String,
    /// The C name of each function, by index (lane 051).
    cnames: Vec<String>,
    /// The profile build's site queues after emission (lane 020).
    prof: Option<Prof>,
}

/// The declarations of one user function. A plain function has `proto`. A state machine has its frame
/// layout (`frame`, a full definition, visible only in the unit that defines it), `new_proto` (the
/// allocator, returning the frame) and `step_proto` (the resume entry the dispatcher calls).
struct FnDecl {
    sm: bool,
    proto: String,
    frame: String,
    new_proto: String,
    step_proto: String,
}

impl Parts {
    fn single_file(&self) -> String {
        let mut text = String::new();
        if self.lib_mode {
            let mut body_check = String::new();
            body_check.push_str(&self.tydefs);
            body_check.push_str(&self.statics);
            body_check.push_str(&self.helper_defs);
            for (_, d) in &self.fn_defs {
                body_check.push_str(d);
            }
            let freestanding_flags_ok = !self.uses_blocking
                && self.frames.is_empty()
                && self.chan_flags.is_empty()
                && !self.has_user_unwinds
                && !test_clock_on()
                && !RUNNER_UNITS.with(|c| c.get())
                && !BENCH_RATE.with(|c| c.get())
                && !no_bounds_checks()
                && !no_overflow_checks();
            let use_freestanding = crate::rodata_lib::can_use_freestanding_runtime(freestanding_flags_ok, &body_check);
            let user = crate::rodata_lib::compact_lib_user_c(&self.after_runtime_with(!use_freestanding));
            let uses_be = uses_be_access(&user);
            let rt_text = crate::rodata_lib::prepare_lib_runtime(
                use_freestanding,
                uses_be,
                &body_check,
                &user,
                &BYTES_FAST_SUBS,
                &self.ro_preamble,
                || with_blocking_runtime(with_test_clock(checked_runtime(runtime(), uses_be)), self.uses_blocking).into_owned(),
            );
            text.push_str(&rt_text);
            text.push('\n');
            text.push_str(&self.foreign);
            text.push_str(&user);
            return text;
        }
        let user = self.after_runtime();
        text.push_str(&with_blocking_runtime(with_test_clock(checked_runtime(runtime(), uses_be_access(&user))), self.uses_blocking));
        text.push('\n');
        if BENCH_RATE.with(|c| c.get()) {
            text.push_str(RUNTIME_BENCH_RATE);
            text.push('\n');
        }
        text.push_str(&self.foreign);
        if RUNNER_UNITS.with(|c| c.get()) {
            text.push_str(UNIT_BLOCK);
        }
        text.push_str(&user);
        text
    }

    /// True when a user function, helper or the entry calls the big-endian get or put (lane 115).
    fn uses_be(&self) -> bool {
        self.fn_defs.iter().any(|(_, d)| uses_be_access(d)) || uses_be_access(&self.helper_defs) || uses_be_access(&self.main_fn) || uses_be_access(&self.dispatch)
    }

    /// Everything after the runtime text in the one-file output.
    fn after_runtime(&self) -> String {
        self.after_runtime_with(true)
    }

    fn after_runtime_with(&self, include_dispatch: bool) -> String {
        let mut text = if self.lib_mode {
            String::from(
                "#ifndef CM_UNUSED\n#if defined(__GNUC__) || defined(__clang__)\n#define CM_UNUSED __attribute__((unused))\n#define CM_EXPORT_VIS __attribute__((visibility(\"default\")))\n#else\n#define CM_UNUSED\n#define CM_EXPORT_VIS\n#endif\n#endif\n#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility push(hidden)\n#endif\n",
            )
        } else {
            String::from(
                "#if defined(__GNUC__) || defined(__clang__)\n__attribute__((visibility(\"default\"))) int main(int argc, char** argv);\n#endif\n",
            )
        };
        text.push_str(&self.chan_defines_for(None));
        text.push_str(&self.tydefs);
        text.push_str(&self.statics);
        text.push_str(&self.helper_protos);
        text.push_str(&self.frames);
        text.push_str(&self.protos);
        text.push_str(&self.helper_defs);
        for (_, d) in &self.fn_defs {
            if d.contains("inline __attribute__((always_inline)) ") {
                text.push_str(d);
            }
        }
        for (_, d) in &self.fn_defs {
            if !d.contains("inline __attribute__((always_inline)) ") {
                text.push_str(d);
            }
        }
        if include_dispatch {
            text.push_str(&self.dispatch);
        }
        if self.lib_mode {
            text.push_str("#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility pop\n#endif\n");
        }
        text.push_str(&self.main_fn);
        text.push_str(&self.export_wrappers);
        text
    }

    /// The `#define RT_CHLOC_<n>_ <flag>` lines, in increasing `n`: all of them for the one-file output (`None`), or only the ones whose
    /// token occurs in a split unit's text (the same identifier scan as `unit_decls`). The flags are program-wide, so they stay out
    /// of `rt.h`: an edit that flips one then changes only the units that use it (lane 388, B-511).
    fn chan_defines_for(&self, unit: Option<&str>) -> String {
        let used: HashSet<&str> = unit.map_or_else(HashSet::new, |t| t.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect());
        let mut out = String::new();
        for (n, f) in self.chan_flags.iter().enumerate() {
            let name = format!("RT_CHLOC_{}_", n);
            if unit.is_none() || used.contains(name.as_str()) {
                out.push_str(&format!("#define {} {}\n", name, f));
            }
        }
        out
    }

    /// `rt.h`: the runtime (with extern globals) and the types. Nothing that depends on a function is here.
    fn header(&self, runtime: &str) -> String {
        let mut text = String::from("/* caiman C backend: generated header. Shared by every file of a split build. */\n#ifndef CAIMAN_RT_H\n#define CAIMAN_RT_H\n");
        text.push_str(runtime);
        text.push_str(&self.foreign);
        text.push_str(
            "#ifndef CM_UNUSED\n#if defined(__GNUC__) || defined(__clang__)\n#define CM_UNUSED __attribute__((unused))\n#define CM_EXPORT_VIS __attribute__((visibility(\"default\")))\n#else\n#define CM_UNUSED\n#define CM_EXPORT_VIS\n#endif\n#endif\n#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility push(hidden)\n#endif\n",
        );
        text.push_str(&self.tydefs);
        text.push_str("#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility pop\n#endif\n");
        text.push_str("#endif\n");
        text
    }

    /// The declarations a unit needs: those of every user function, helper and program constant whose name
    /// occurs in the unit's text. `own` lists the functions the unit defines; their frame layouts are
    /// defined here, and every other state machine is only named (its frame type stays opaque). A unit's
    /// declarations therefore change only when its own call set or the signatures it uses change.
    fn unit_decls(&self, text: &str, own: &HashSet<usize>) -> String {
        let used: HashSet<&str> = text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
        let mut out = String::new();
        for (fi, d) in &self.fn_decls {
            let is_own = own.contains(fi);
            if d.sm {
                let new_name = format!("{}_new", self.cnames[*fi]);
                let step_name = format!("{}_step", self.cnames[*fi]);
                if !(is_own || used.contains(new_name.as_str()) || used.contains(step_name.as_str())) {
                    continue;
                }
                if is_own {
                    out.push_str(&d.frame);
                } else {
                    out.push_str(&format!("typedef struct {i}_frame {i}_frame;\n", i = self.cnames[*fi]));
                }
                out.push_str(&d.new_proto);
                out.push_str(&d.step_proto);
            } else if is_own || used.contains(self.cnames[*fi].as_str()) {
                out.push_str(&d.proto);
            }
        }
        for (name, proto) in &self.helper_decls {
            if used.contains(name.as_str()) {
                out.push_str(proto);
            }
        }
        for (name, decl) in &self.static_decls {
            if used.contains(name.as_str()) {
                out.push_str(decl);
            }
        }
        out
    }

    /// `main.c`: the runtime's global definitions, the declarations it uses, the program constants, the
    /// helpers, the dispatcher, main.
    fn main_c(&self, runtime_globals: &str) -> String {
        let body = format!("{}{}{}{}", self.statics, self.helper_defs, self.dispatch, self.main_fn);
        let mut text = String::from("/* caiman C backend: generated file. Globals, helpers, dispatch and main of a split build. */\n#include \"rt.h\"\n\n");
        text.push_str("#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility push(hidden)\n#endif\n");
        text.push_str(runtime_globals);
        text.push_str(&self.chan_defines_for(Some(&body)));
        text.push_str(&self.unit_decls(&body, &HashSet::new()));
        text.push('\n');
        text.push_str(&self.statics);
        text.push_str(&self.helper_defs);
        text.push_str(&self.dispatch);
        text.push_str("#if defined(__GNUC__) || defined(__clang__)\n#pragma GCC visibility pop\n#endif\n");
        text.push_str("#if defined(__GNUC__) || defined(__clang__)\n__attribute__((visibility(\"default\"))) int main(int argc, char** argv);\n#endif\n");
        text.push_str(&self.main_fn);
        text
    }
}

/// The C runtime. It mirrors the scheduler of interp.rs: the same FIFO ready queue, the same suspend
/// points and retries, and the same trace line texts. It is copied into every emitted file. The text is the area
/// headers of `runtime/` (listed in runtime/rt.h), concatenated by build.rs.
const RUNTIME: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime.c"));
/// The runtime with the allocation profiler (lane 020): the same text with the `RT_ALLOC_PROFILE` blocks kept.
const RUNTIME_PROF: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_prof.c"));
/// The same two texts for the portable platform (lane 025): the `runtime/os/portable/` implementation of `rt_os`.
const RUNTIME_PORTABLE: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_portable.c"));
const RUNTIME_PORTABLE_PROF: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_portable_prof.c"));
/// The same two texts for the macos platform: the `runtime/os/macos/` implementation of `rt_os`.
const RUNTIME_MACOS: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_macos.c"));
const RUNTIME_MACOS_PROF: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_macos_prof.c"));
/// The counted-node runtime (lane 120): added to a program only when it has a recursive type group.
const RUNTIME_RC: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_rc.c"));
/// The text-to-Float runtime (lane 161): added only to a program that calls `parse_float` or `bytes_parse_float`.
const RUNTIME_FLOAT: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_float.c"));
/// The open-loop rate runtime (lane 050): added only to a `--rate` bench build (`emit_for_bench_rate`).
const RUNTIME_BENCH_RATE: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_bench_rate.c"));
/// Stage F3 (B-974): optional bounded OS blocking thread pool, added only when `uses_blocking` is true.
const RUNTIME_BLOCKING: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_blocking.c"));
const RUNTIME_PORTABLE_BLOCKING: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_portable_blocking.c"));
const RUNTIME_MACOS_BLOCKING: &str = include_str!(concat!(env!("OUT_DIR"), "/runtime_macos_blocking.c"));

fn runtime_blocking() -> &'static str {
    match rt_os() {
        RtOs::Linux => RUNTIME_BLOCKING,
        RtOs::Portable => RUNTIME_PORTABLE_BLOCKING,
        RtOs::Macos => RUNTIME_MACOS_BLOCKING,
    }
}

fn patch_blocking_anchors(rt: std::borrow::Cow<'static, str>) -> std::borrow::Cow<'static, str> {
    const DECL_RUN_TASK: &str = "static inline __attribute__((noinline)) int rt_chain_base(rt_task* t, int b) {";
    const FORCED_RUN_TASK: &str = "    if (rt_forced(me)) {";
    const DECL_SIM_PICK: &str = "static rt_numslot* rt_sim_pickbuf = NULL;";
    const FORCED_SIM_PICK: &str = "if (t->status == ST_WFD ? (rt_forced(i) || t->fd_ready || t->timed_out) : rt_runnable(i))";
    assert!(
        rt.contains(DECL_RUN_TASK) && rt.contains(FORCED_RUN_TASK) && rt.contains(DECL_SIM_PICK) && rt.contains(FORCED_SIM_PICK),
        "cgen: blocking runtime: runtime text changed, no match for R-CAN-3 anchors"
    );
    let patched = rt
        .replacen(DECL_RUN_TASK, &format!("static inline int rt_blocking_pending(int me);\n{}", DECL_RUN_TASK), 1)
        .replacen(FORCED_RUN_TASK, "    if (rt_forced(me) && !rt_blocking_pending(me)) {", 1)
        .replacen(DECL_SIM_PICK, &format!("static inline int rt_blocking_waiting(int me);\n{}", DECL_SIM_PICK), 1)
        .replacen(
            FORCED_SIM_PICK,
            "if (t->status == ST_WFD ? ((rt_forced(i) && !rt_blocking_waiting(i)) || t->fd_ready || t->timed_out) : rt_runnable(i))",
            1,
        );
    std::borrow::Cow::Owned(patched)
}

fn with_blocking_runtime(rt: std::borrow::Cow<'static, str>, uses_blocking: bool) -> std::borrow::Cow<'static, str> {
    if !uses_blocking {
        return rt;
    }
    let mut t = patch_blocking_anchors(rt).into_owned();
    t.push('\n');
    t.push_str(runtime_blocking());
    std::borrow::Cow::Owned(t)
}

/// Which `rt_os` implementation the emitted C carries (DECISIONS 103.11): env `RT_OS` = `linux`, `portable` or `macos`,
/// else the platform this compiler was built for (linux on Linux, macos on macOS, portable anywhere else). Chosen when the C is emitted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RtOs {
    Linux,
    Portable,
    Macos,
}

fn rt_os() -> RtOs {
    match std::env::var("RT_OS").as_deref() {
        Ok("linux") => RtOs::Linux,
        Ok("portable") => RtOs::Portable,
        Ok("macos") => RtOs::Macos,
        _ if cfg!(target_os = "linux") => RtOs::Linux,
        _ if cfg!(target_os = "macos") => RtOs::Macos,
        _ => RtOs::Portable,
    }
}

/// Lane 081 (DECISIONS 103.76 AD3): the test clock. A build made with `--test-clock` (`set_test_clock`) or with CAIMAN_TEST_CLOCK=1 in the
/// environment of the compiler gets runtime/rt_testclock.h in front of the clocks and `test_clock_advance` compiles; every other build
/// has neither, so its C is the same as before and a binary cannot be told to override its clocks at run time.
const RUNTIME_TEST_CLOCK: &str = include_str!("../../runtime/rt_testclock.h");

thread_local! {
    static TEST_CLOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_test_clock(on: bool) {
    TEST_CLOCK.with(|c| c.set(on));
}

fn test_clock_on() -> bool {
    TEST_CLOCK.with(|c| c.get()) || std::env::var("CAIMAN_TEST_CLOCK").map_or(false, |v| v == "1")
}

/// The runtime text with the test clock in front of the two clocks, when the build asks for it.
fn with_test_clock(rt: std::borrow::Cow<'static, str>) -> std::borrow::Cow<'static, str> {
    if !test_clock_on() {
        return rt;
    }
    const WALL: &str = "static inline int64_t rt_wall_clock_ms(void) {\n";
    const MONO: &str = "static inline int64_t rt_monotonic_ms(void) {\n";
    assert!(rt.contains(WALL) && rt.contains(MONO), "cgen: test clock: runtime text changed, no match for the clock functions");
    let block: String = RUNTIME_TEST_CLOCK.lines().filter(|l| !l.trim_start().starts_with("//")).map(|l| format!("{l}\n")).collect();
    let t = rt.replacen(WALL, &format!("{block}{WALL}    return rt_tc_read(1);\n"), 1).replacen(MONO, &format!("{MONO}    return rt_tc_read(0);\n"), 1);
    std::borrow::Cow::Owned(t)
}

fn runtime() -> &'static str {
    match rt_os() {
        RtOs::Linux => RUNTIME,
        RtOs::Portable => RUNTIME_PORTABLE,
        RtOs::Macos => RUNTIME_MACOS,
    }
}

fn runtime_prof() -> &'static str {
    match rt_os() {
        RtOs::Linux => RUNTIME_PROF,
        RtOs::Portable => RUNTIME_PORTABLE_PROF,
        RtOs::Macos => RUNTIME_MACOS_PROF,
    }
}

/// Lane 010 step 3: per-binding ownership of Bytes payloads in match arms. The checker rejects every such match today
/// (E0115, E0109), so these tests skip it: they parse and emit C directly, build it with ASan, and compare the
/// live-block count at exit (CAIMAN_STATS) for two loop counts.
#[cfg(test)]
mod match_bytes_tests {
    use std::process::Command;

    const SRC: &str = r#"fn make(i: Int): Result[String, Bytes] {
    if i % 3 == 2 { Err("no") } else { Ok(bytes_new(16)) }
}
pub fn main() {
    let n = 200;
    var i = 0;
    var total = 0;
    while i < n {
        match make(i) {
            Ok(b) => { total = total + bytes_len(b); }
            Err(e) => { total = total + 1; }
        }
        match make(i) {
            Ok(_) => { total = total + 2; }
            Err(_) => { total = total + 3; }
        }
        i = i + 1;
    }
    print(i, total);
}
"#;

    /// Live blocks at exit and stdout of the program with loop count `n`; panics on a sanitizer report.
    fn live(n: u32) -> (u64, String) {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/match_bytes");
        std::fs::create_dir_all(&dir).unwrap();
        let src = SRC.replace("let n = 200;", &format!("let n = {};", n));
        let prog = crate::parser::parse(&src).expect("parses");
        let c = super::emit(&prog).expect("emits C");
        let (cp, bin) = (dir.join(format!("m{}.c", n)), dir.join(format!("m{}", n)));
        std::fs::write(&cp, c).unwrap();
        let cc = Command::new("gcc").args(["-O0", "-g", "-fsanitize=address,undefined", "-w", "-o"]).arg(&bin).arg(&cp).arg("-lm").output().unwrap();
        assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
        let out = Command::new(&bin).env("CAIMAN_STATS", "1").env("ASAN_OPTIONS", "detect_leaks=0").output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success() && !err.contains("Sanitizer") && !err.contains("runtime error"), "{}", err);
        let line = err.lines().find(|l| l.starts_with("stats:")).expect("stats line");
        let live = line.split(" live=").nth(1).and_then(|r| r.split(' ').next()).unwrap().parse().unwrap();
        (live, String::from_utf8_lossy(&out.stdout).to_string())
    }

    #[test]
    fn a_match_arm_owns_the_bytes_payload_it_binds() {
        let (small, out_small) = live(200);
        let (large, out_large) = live(2000);
        assert_ne!(out_small, out_large);
        assert_eq!(small, large, "live blocks grew with the loop count: n=200 {}, n=2000 {}", small, large);
    }
}

#[cfg(test)]
mod c_names_tests {
    const SRC: &str = "fn helper(a: Int): Int { a + 1 }\nfn foo(a: Int): Int { helper(a) }\nfn foo_new(a: Int): Int { a }\npub fn main() {\n    print(foo(1), foo_new(2));\n}\n";

    fn emit(src: &str) -> String {
        super::emit(&crate::parser::parse(src).expect("parses")).expect("emits C")
    }

    /// Every identifier of the text that is `f<digits>` optionally followed by `_new`, `_step`, `_drop` or `_frame`.
    fn legacy_names(c: &str) -> Vec<String> {
        c.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .filter(|t| {
                let r = t.strip_prefix('f').unwrap_or("");
                let d = r.trim_end_matches(|c: char| c.is_ascii_lowercase() || c == '_');
                !r.is_empty() && !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()) && ["", "_new", "_step", "_drop", "_frame"].contains(&&r[d.len()..])
            })
            .map(|t| t.to_string())
            .collect()
    }

    #[test]
    fn no_function_is_named_f_digits_and_names_are_readable() {
        let c = emit(SRC);
        assert!(legacy_names(&c).is_empty(), "{:?}", legacy_names(&c));
        assert!(c.contains("cm__helper(") && c.contains("cm__main_new("), "{}", c.lines().filter(|l| l.contains("__")).take(8).collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn names_are_deterministic_and_stable_across_unrelated_edits() {
        assert_eq!(emit(SRC), emit(SRC));
        let edited = SRC.replace("fn helper(a: Int): Int { a + 1 }", "fn extra(a: Int): Int { a }\nfn helper(a: Int): Int { a + 2 }");
        let (a, b) = (emit(SRC), emit(&edited));
        for n in ["cm__main_new", "cm__main_step"] {
            assert!(a.contains(n) && b.contains(n), "{}", n);
        }
        assert!(b.contains("cm__extra(") && b.contains("cm__helper("));
    }

    #[test]
    fn a_suffix_that_meets_another_function_gets_a_hash_not_a_counter() {
        // `foo` has the five names foo, foo_new, ...; `foo_new` is a function of its own: both are renamed by hash.
        let c = emit(SRC);
        assert!(!c.contains("cm__foo_new(") && !c.contains("cm__foo("), "unhashed name of a colliding pair");
        assert!(c.contains("cm__foo__i") && c.contains("cm__foo_new__i"));
    }

    #[test]
    fn an_impl_convert_function_gets_a_valid_c_name() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/programs/cgen_s7_try.cm")).unwrap();
        let c = super::emit(&crate::front_end(&src).expect("front end").0).expect("emits C");
        assert!(c.contains("cm__convert_ParseError_BrokerError") && !c.contains("convert["), "{}", c.lines().filter(|l| l.contains("convert")).take(3).collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn a_long_name_keeps_the_function_and_the_hash() {
        let long = "x".repeat(70);
        let c = emit(&format!("fn {}(): Int {{ 1 }}\npub fn main() {{ print({}(), 0); }}\n", long, long));
        let id = c.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).find(|t| t.starts_with("cm__") && t.contains("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx")).expect("long name");
        assert!(id.len() <= 64 && id.contains("__i"), "{}", id);
    }

    /// C2: a memory bug seeded in the emitted C of `helper` is reported by AddressSanitizer at the `.cm` file and line.
    #[test]
    fn a_sanitizer_report_points_at_the_cm_file_and_line() {
        let map: crate::allocs::LineMap = (1..=6).map(|n| (std::rc::Rc::from("pkg/seed.cm"), n)).collect();
        super::set_source_map(map);
        let c = emit(SRC);
        let at = c.find("pkg_seed__helper(int64_t v1) {").expect("helper definition");
        let mark = "#line 1 \"pkg/seed.cm\"\n";
        let ins = at + c[at..].find(mark).expect("a #line 1 inside helper") + mark.len();
        let bug = format!("{}{}{}", &c[..ins], "{ volatile char* p_ = (char*)malloc(4); p_[8] = 1; }\n", &c[ins..]);
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scratch/c_names");
        std::fs::create_dir_all(&dir).unwrap();
        let (cp, bin) = (dir.join("seed.c"), dir.join("seed"));
        std::fs::write(&cp, bug).unwrap();
        let cc = std::process::Command::new("gcc").args(["-O0", "-g", "-fsanitize=address", "-w", "-o"]).arg(&bin).arg(&cp).arg("-lm").output().unwrap();
        assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
        let out = std::process::Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=0").output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        // macOS symbolizes through atos, which prints the file's base name only (seed.cm:1, not pkg/seed.cm:1).
        let at_line = if cfg!(target_os = "macos") { "seed.cm:1" } else { "pkg/seed.cm:1" };
        assert!(err.contains("heap-buffer-overflow") && err.contains("in pkg_seed__helper") && err.contains(at_line), "{}", err);
    }

    #[test]
    fn line_directives_point_at_the_cm_file_and_can_be_turned_off() {
        let map: crate::allocs::LineMap = (1..=6).map(|n| (std::rc::Rc::from("pkg/a.cm"), n + 10)).collect();
        super::set_source_map(map);
        let c = emit(SRC);
        assert!(c.contains("pkg_a__helper(") && c.contains("#line 11 \"pkg/a.cm\""), "no module name or no #line");
        super::set_no_line(true);
        let c = emit(SRC);
        assert!(c.contains("pkg_a__helper(") && !c.contains("#line 11"));
    }
}

#[cfg(test)]
mod profile_nofp_tests {
    const SRC: &str = "fn helper(a: Int): Int { a + 1 }\nfn foo(a: Int): Int { helper(a) }\npub fn main() {\n    print(foo(1));\n}\n";

    /// Lane 198b: the profile build with the sampler marks the step functions and the dispatch RT_SM_NOFP; the default emit has no mark.
    #[test]
    fn the_sampler_build_marks_the_steps_and_the_default_emit_does_not() {
        let prog = crate::parser::parse(SRC).expect("parses");
        let p = super::emit_profile(&prog, None, "t", true).expect("emits the profile C");
        assert!(p.contains("RT_SM_NOFP int rt_step_dispatch(rt_fhdr* h) {"), "dispatch not marked");
        assert!(p.lines().any(|l| l.starts_with("RT_SM_NOFP int ") && l.ends_with("_step(rt_fhdr* hh) {")), "no step marked");
        let d = super::emit(&prog).expect("emits C");
        assert!(!d.contains("RT_SM_NOFP"), "the default emit has the mark");
    }

    /// Lane 221 (DECISIONS 116.183 D2/D7; FFI_DESIGN.md section 4): the header is included before the prototypes, each prototype
    /// has the C form of its ABI class, and a `@foreign` body calls its symbol with each buffer lowered to a pointer and a
    /// `size_t` length. The Caiman body of a body-less function (the generated stop) is not emitted.
    #[test]
    fn foreign_prototypes_and_lowering_lane_221() {
        let src = "@foreign(lib: Zlib, reason: \"r\")\nfn crc32_z(crc: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib];\n@foreign(lib: Libc, reason: \"r\", symbol: \"cm_getrandom\")\nfn getrandom(buf: var Bytes, flags: UInt32): Int with Foreign[Libc];\nfn main() with Foreign[Zlib], Foreign[Libc] { var b = bytes_new(4); print(crc32_z(0, b)); print(getrandom(b, 0)); }\n";
        // The front end types the literals (`0` is a UInt64 argument here), as the `--run-c` path does.
        let (prog, _) = crate::front_end(src).unwrap_or_else(|d| panic!("the front end rejects the program: {:?}", d));
        super::set_foreign_headers(vec!["zlib.h".into()]);
        let c = super::emit(&prog).expect("emits C");
        super::set_foreign_headers(Vec::new());
        let include = c.find("#include <zlib.h>").expect("the library header is included");
        let crc = c.find("unsigned long crc32_z(unsigned long, const uint8_t*, size_t);").expect("the crc32_z prototype");
        let rnd = c.find("int64_t cm_getrandom(uint8_t*, size_t, uint32_t);").expect("the getrandom prototype");
        assert!(include < crc && crc < rnd, "the include must come before the prototypes");
        assert!(c.contains("return crc32_z(v"), "crc32_z does not call its symbol");
        assert!(c.contains("return cm_getrandom(((*v") && c.contains(": &rt_foreign_empty_byte)"), "a `var Bytes` argument does not read through its pointer");
        assert!(c.contains("(const uint8_t*)") && c.contains("(size_t)"), "a buffer is not lowered to a pointer and a length");
        assert!(!c.contains("has no stand-in body"), "the generated stop of a body-less function is emitted");
    }

    #[test]
    fn b2124_long_prototypes_use_c_long_without_changing_non_long_programs() {
        let src = "\
@repr(c, ctype: \"ldiv_t\")
struct LDiv { quot: Int, rem: Int }
@foreign(lib: Libc, reason: \"pure\")
fn ldiv(num: Int, den: Int): LDiv with Foreign[Libc];
@foreign(lib: Zlib, reason: \"pure\")
fn crc32_z(crc: UInt64, buf: borrow Bytes): UInt64 with Foreign[Zlib];
@foreign(lib: Libm, reason: \"pure\")
fn cos(x: Float): Float with Foreign[Libm];
@foreign(lib: Libc, reason: \"pure\", symbol: \"cm_getrandom\")
fn getrandom(buf: var Bytes, flags: UInt32): Int with Foreign[Libc];
fn main() with Foreign[Libc], Foreign[Zlib], Foreign[Libm] {
    var b = bytes_new(4);
    print(ldiv(7, 2).quot, crc32_z(0, b), cos(0.0), getrandom(b, 0));
}
";
        let (prog, _) = crate::front_end(src).unwrap_or_else(|d| panic!("front end rejects program: {:?}", d));
        super::set_foreign_headers(vec!["stdlib.h".into(), "zlib.h".into(), "math.h".into()]);
        let c = super::emit(&prog).expect("emits C");
        super::set_foreign_headers(Vec::new());
        assert!(c.contains("ldiv_t ldiv(long, long);"), "ldiv prototype must use `long`");
        assert!(c.contains("unsigned long crc32_z(unsigned long, const uint8_t*, size_t);"), "crc32_z prototype must use `unsigned long`");
        assert!(c.contains("double cos(double);"), "non-long cos prototype unchanged");
        assert!(c.contains("int64_t cm_getrandom(uint8_t*, size_t, uint32_t);"), "non-long shim prototype unchanged");

        // Wrong Caiman parameter types still emit their non-long C type so `cc` catches header mismatches.
        let bad_src = "\
@repr(c, ctype: \"ldiv_t\")
struct LDiv { quot: Int, rem: Int }
@foreign(lib: Libc, reason: \"pure\")
fn ldiv(num: Float, den: Float): LDiv with Foreign[Libc];
fn main() with Foreign[Libc] { print(ldiv(7.0, 2.0).quot); }
";
        let (bad_prog, _) = crate::front_end(bad_src).unwrap_or_else(|d| panic!("front end rejects bad program: {:?}", d));
        super::set_foreign_headers(vec!["stdlib.h".into()]);
        let bad_c = super::emit(&bad_prog).expect("emits C");
        super::set_foreign_headers(Vec::new());
        assert!(bad_c.contains("ldiv_t ldiv(double, double);"), "wrong signature must stay `double` for cc check");
    }
}

#[cfg(test)]
mod direct_call_tests {
    use super::sm_heights;

    #[test]
    fn heights_of_a_chain_a_dag_and_a_cycle() {
        // 0 -> 1 -> 2 (chain), 3 -> {1, 2} (dag), 4 <-> 5 (cycle), 6 -> 4 (reaches the cycle), 7 plain, 8 -> 7.
        let sm = [true, true, true, true, true, true, true, false, true];
        let callees = vec![vec![1], vec![2], vec![], vec![1, 2], vec![5], vec![4], vec![4], vec![], vec![7]];
        let h = sm_heights(&sm, &callees);
        assert_eq!(&h[..4], &[3, 2, 1, 3]);
        assert_eq!(&h[4..7], &[usize::MAX, usize::MAX, usize::MAX]);
        assert_eq!(h[7], 0, "a plain function has no height");
        assert_eq!(h[8], 1, "a call of a plain function adds no height");
    }

    #[test]
    fn a_self_call_is_unbounded() {
        let h = sm_heights(&[true], &[vec![0]]);
        assert_eq!(h, vec![usize::MAX]);
    }
}

/// Lane 321 (B-751): the runner's counter patch fails early. A runtime edit that breaks one of its anchors shows up here,
/// in `cargo test --bins` of the lane that made it, and in a runner build as an ordinary emit error, not as a panic.
#[cfg(test)]
mod runner_counters_tests {
    const SRC: &str = "fn helper(a: Int): Int { a + 1 }\npub fn main() {\n    print(helper(1));\n}\n";

    /// The six embedded runtime texts, each as `checked_runtime_text` hands it on to the runner patch, `fast` on and off.
    fn texts() -> Vec<(String, String)> {
        let embedded: [(&str, &'static str); 6] = [
            ("RUNTIME", super::RUNTIME),
            ("RUNTIME_PROF", super::RUNTIME_PROF),
            ("RUNTIME_PORTABLE", super::RUNTIME_PORTABLE),
            ("RUNTIME_PORTABLE_PROF", super::RUNTIME_PORTABLE_PROF),
            ("RUNTIME_MACOS", super::RUNTIME_MACOS),
            ("RUNTIME_MACOS_PROF", super::RUNTIME_MACOS_PROF),
        ];
        let mut v = Vec::new();
        for (name, rt) in embedded {
            for fast in [false, true] {
                v.push((format!("{} fast={}", name, fast), super::checked_runtime_text(rt, fast).into_owned()));
            }
        }
        v
    }

    #[test]
    fn runner_counters_match_every_runtime_text() {
        let all = texts();
        assert_eq!(all.len(), 12, "six runtime texts, each with fast on and off");
        for (label, text) in &all {
            if let Err(missing) = super::runner_counters(text) {
                panic!("{}: the runner patch does not apply, no match for: {}", label, missing.join(", "));
            }
        }
    }

    #[test]
    fn runner_counters_name_every_missing_anchor() {
        let patterns = super::runner_patterns();
        assert_eq!(patterns.len(), 12, "FROM, ANCHOR, START and the nine QUIET pairs");
        let names: std::collections::HashSet<&str> = patterns.iter().map(|(n, _)| *n).collect();
        assert!(names.len() >= 10, "the anchors need distinct short names: {:?}", names);
        let (_, text) = texts().into_iter().next().expect("a runtime text");
        for (name, pattern) in &patterns {
            assert!(text.contains(pattern), "{}: the anchor is not in the runtime text", name);
            let altered = text.replacen(pattern, "/* altered */", 1);
            match super::runner_counters(&altered) {
                Ok(_) => panic!("{}: an altered anchor was accepted", name),
                Err(missing) => assert_eq!(missing, vec![name.to_string()], "{}: the error must name exactly this anchor", name),
            }
        }
        // two altered anchors are both named, in one error
        let (n1, p1) = &patterns[3];
        let (n2, p2) = &patterns[7];
        let altered = text.replacen(p1, "/* altered */", 1).replacen(p2, "/* altered */", 1);
        let missing = super::runner_counters(&altered).expect_err("two altered anchors");
        assert_eq!(missing, vec![n1.to_string(), n2.to_string()], "both anchors are named");
    }

    /// C4: the runner build reports a broken patch as an ordinary emit error, and leaves nothing set for the next emit.
    #[test]
    fn emit_for_runner_reports_a_missing_anchor_and_leaves_no_state() {
        let prog = crate::parser::parse(SRC).expect("parses");
        let (_, pattern) = super::runner_patterns().into_iter().find(|(n, _)| *n == "rt_frame_free").expect("rt_frame_free anchor");
        let bad: Vec<String> = texts().into_iter().map(|(_, t)| t.replacen(pattern, "/* altered */", 1)).collect();
        let err = super::emit_for_runner_over(&prog, &bad).expect_err("a missing anchor is an error");
        assert_eq!(
            err,
            "internal: runner counters: the runtime text changed; no match for: rt_frame_free; update runner_counters in prototype/src/cgen.rs (B-751)"
        );
        // a plain emit right after in the same thread is the non-runner C, equal to one from a fresh thread
        let after = super::emit(&prog).expect("emits C");
        let fresh = std::thread::spawn(|| {
            let prog = crate::parser::parse(SRC).expect("parses");
            super::emit(&prog).expect("emits C")
        })
        .join()
        .expect("the fresh thread");
        assert!(after == fresh, "the thread-locals of the runner were left set");
        assert!(!after.contains("rt_unit_snapshot"), "the runner counters are in a plain emit");
        // the real runtime still builds the runner C
        let ok = super::emit_for_runner(&prog).expect("the runner C");
        assert!(ok.contains("rt_unit_snapshot();"), "the runner C has no snapshot");
    }
}

/// B-1463: `checked_runtime_text` checks every `BYTES_FAST_SUBS` and unchecked-flag substitution together and names every mismatch.
#[cfg(test)]
mod checked_runtime_tests {
    struct ResetUncheckedFlags(bool, bool);
    impl Drop for ResetUncheckedFlags {
        fn drop(&mut self) {
            super::set_no_overflow_checks(self.0);
            super::set_no_bounds_checks(self.1);
        }
    }

    const EMBEDDED: [(&str, &'static str); 6] = [
        ("RUNTIME", super::RUNTIME),
        ("RUNTIME_PROF", super::RUNTIME_PROF),
        ("RUNTIME_PORTABLE", super::RUNTIME_PORTABLE),
        ("RUNTIME_PORTABLE_PROF", super::RUNTIME_PORTABLE_PROF),
        ("RUNTIME_MACOS", super::RUNTIME_MACOS),
        ("RUNTIME_MACOS_PROF", super::RUNTIME_MACOS_PROF),
    ];

    #[test]
    fn checked_runtime_text_matches_every_runtime_text_and_flag_mode() {
        let _guard = ResetUncheckedFlags(super::no_overflow_checks(), super::no_bounds_checks());
        for (ovf_off, bnd_off) in [(false, false), (true, false), (false, true), (true, true)] {
            super::set_no_overflow_checks(ovf_off);
            super::set_no_bounds_checks(bnd_off);
            for (name, rt) in EMBEDDED {
                for fast in [false, true] {
                    if let Err(missing) = super::try_checked_runtime_text(rt, fast) {
                        panic!(
                            "{name} (fast={fast}, ovf_off={ovf_off}, bnd_off={bnd_off}): mismatch for: {}",
                            missing.join(", ")
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn checked_runtime_text_names_every_missing_anchor_and_multi_mismatch() {
        let _guard = ResetUncheckedFlags(super::no_overflow_checks(), super::no_bounds_checks());
        let rt = super::RUNTIME;

        // Every BYTES_FAST_SUBS entry is named individually when altered.
        super::set_no_overflow_checks(false);
        super::set_no_bounds_checks(false);
        for ((from, _), name) in super::BYTES_FAST_SUBS.iter().zip(super::BYTES_FAST_NAMES.iter()) {
            let altered = rt.replacen(from, "/* altered */", 1);
            let missing = super::try_checked_runtime_text(&altered, true).expect_err("altered BYTES_FAST_SUBS entry must fail");
            assert_eq!(missing, vec![(*name).to_string()], "single altered fast anchor must report `{name}`");
        }

        // Every unchecked-flag substitution is named individually when altered (both fast=false and fast=true).
        super::set_no_overflow_checks(true);
        super::set_no_bounds_checks(true);
        let unchecked_anchors = [
            ("unchecked: rt_bytes_chk", "if (off < 0 || n < 0 || off > b.n || n > b.n - off) rt_fail_s(\"bytes index out of range\");"),
            ("unchecked: rt_bytes_wchk", "if (off < 0 || w < 0 || off > b.n || w > rt_bytes_cap(b) - off) rt_fail_s(\"bytes index out of range\");"),
            ("unchecked: stats line", "{\"stats: allocs=\""),
            ("unchecked: stats buf", "char buf[2048];"),
            ("unchecked: stats schema", r#""{\"schema\":\"caiman-stats/1\",\"shard\":0";"#),
        ];
        for fast in [false, true] {
            for (name, pat) in &unchecked_anchors {
                let altered = rt.replacen(pat, "/* altered */", 1);
                let missing = super::try_checked_runtime_text(&altered, fast).expect_err("altered unchecked anchor must fail");
                if fast && *name == "unchecked: rt_bytes_chk" {
                    assert_eq!(
                        missing,
                        vec!["bytes_fast: rt_bytes_chk".to_string(), (*name).to_string()],
                        "altering rt_bytes_chk's check line breaks both fast and unchecked chk"
                    );
                } else if fast && *name == "unchecked: rt_bytes_wchk" {
                    assert_eq!(
                        missing,
                        vec!["bytes_fast: rt_bytes_wchk".to_string(), (*name).to_string()],
                        "altering rt_bytes_wchk's check line is both BYTES_FAST_SUBS[1] and unchecked wchk"
                    );
                } else {
                    assert_eq!(missing, vec![(*name).to_string()], "fast={fast}: single altered unchecked anchor must report `{name}`");
                }
            }
        }

        // Combined multi-mismatch across BYTES_FAST_SUBS and unchecked-flag substitutions reports all mismatches together.
        let altered = rt
            .replacen(super::BYTES_FAST_SUBS[2].0, "/* altered be_get */", 1)
            .replacen(super::BYTES_FAST_SUBS[6].0, "/* altered get_i32 */", 1)
            .replacen("if (off < 0 || n < 0 || off > b.n || n > b.n - off) ", "/* altered chk */ ", 1)
            .replacen("char buf[2048];", "/* altered buf */", 1)
            .replacen(r#""{\"schema\":\"caiman-stats/1\",\"shard\":0";"#, "/* altered schema */", 1);
        let missing = super::try_checked_runtime_text(&altered, true).expect_err("multi-mismatch must fail");
        assert_eq!(
            missing,
            vec![
                "bytes_fast: rt_bytes_chk".to_string(),
                "bytes_fast: rt_bytes_be_get".to_string(),
                "bytes_fast: rt_bytes_get_i32".to_string(),
                "unchecked: rt_bytes_chk".to_string(),
                "unchecked: stats buf".to_string(),
                "unchecked: stats schema".to_string(),
            ]
        );
    }

    #[test]
    fn checked_runtime_text_reports_all_bytes_fast_and_unchecked_mismatches_together() {
        let _guard = ResetUncheckedFlags(super::no_overflow_checks(), super::no_bounds_checks());
        super::set_no_overflow_checks(true);
        super::set_no_bounds_checks(true);
        let err = std::panic::catch_unwind(|| {
            let _ = super::checked_runtime_text("/* empty dummy runtime */", true);
        })
        .expect_err("empty runtime text must panic in checked_runtime_text");
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&str>().copied())
            .unwrap_or("");
        for expected in [
            "bytes_fast: rt_bytes_chk",
            "bytes_fast: rt_bytes_wchk",
            "bytes_fast: rt_bytes_be_get",
            "bytes_fast: rt_bytes_be_put",
            "bytes_fast: rt_bytes_get_be",
            "bytes_fast: rt_bytes_get_i16",
            "bytes_fast: rt_bytes_get_i32",
            "bytes_fast: rt_bytes_get_i64",
            "unchecked: rt_bytes_chk",
            "unchecked: rt_bytes_wchk",
            "unchecked: stats line",
            "unchecked: stats buf",
            "unchecked: stats schema",
        ] {
            assert!(msg.contains(expected), "panic message must name `{expected}` alongside all other mismatches; got: {msg}");
        }
    }
}

/// Lane 455 (D2, B-898): the by-tag walks `drop_code` and `owned_code` carry the type names of the current path and refuse a type
/// they enter a second time. A lane 120 node is released by its count and never walked by them (`gen_drop` and `owns_bytes_outside_nodes`
/// keep it out), so the guard fires only on a bug elsewhere: on the base of the lane 293 review such a bug made `--emit-c` of the F1
/// program run for more than 60 seconds and die of memory. The test clears the node set so the walks meet the recursive type `Nd`.
#[cfg(test)]
mod walker_guard_tests {
    use super::*;

    const SRC: &str = r#"sealed trait Shape { fn area(borrow self): Int; }
unique type Nd { r: Result[ConvertError, Bytes], next: Result[ConvertError, Nd] }
impl Shape for Nd { fn area(borrow self): Int { 1 } }
unique type Q { a: Bytes, b: Bytes }
unique type W { x: Q, y: Q, z: Option[Q] }
fn take(r: Result[ConvertError, Bytes]): Int { match r { Ok(b) => bytes_len(b), Err(e) => 0 } }
fn mkn(): unique dyn Shape { Nd { r: Ok(bytes_new(3)), next: Err(ConvertError::Short) } }
fn mkw(): W { W { x: Q { a: bytes_new(1), b: bytes_new(2) }, y: Q { a: bytes_new(3), b: bytes_new(4) }, z: None } }
pub fn main() { let d: unique dyn Shape = mkn(); let w = mkw(); match d { Nd(n) => print(take(n.r)), _ => print(0) } let W { x, y, z } = w; print(bytes_len(x.a) + bytes_len(y.b)); }
"#;

    const MESSAGE: &str = "cgen: unsupported: a recursive type reached by the by-tag drop";

    #[test]
    fn the_by_tag_walks_refuse_a_recursive_type_instead_of_following_it_without_end() {
        let (prog, _) = crate::front_end(SRC).expect("the front end accepts it");
        let mut cg = Cg::new(&prog).expect("builds");
        assert!(cg.group.contains("Nd"), "Nd is a lane 120 node: {:?}", cg.group);
        cg.group.clear();
        let nd = Ty::Named("Nd".to_string());
        let mut out = String::new();
        let e = cg.drop_code(&nd, "x", &mut out).expect_err("drop_code must refuse the recursive type");
        assert!(e.starts_with(MESSAGE) && e.contains("(Nd)"), "{e}");
        let e = cg.owned_code(&nd, "x", true, &mut out).expect_err("owned_code must refuse the recursive type");
        assert!(e.starts_with(MESSAGE) && e.contains("(Nd)"), "{e}");
    }

    #[test]
    fn the_guard_lets_a_type_that_repeats_in_sibling_fields_through() {
        let (prog, _) = crate::front_end(SRC).expect("the front end accepts it");
        let mut cg = Cg::new(&prog).expect("builds");
        let w = Ty::Named("W".to_string());
        let (mut dropped, mut owned) = (String::new(), String::new());
        cg.drop_code(&w, "x", &mut dropped).expect("W is not recursive");
        cg.owned_code(&w, "x", true, &mut owned).expect("W is not recursive");
        for field in ["x.f_x.f_a", "x.f_x.f_b", "x.f_y.f_a", "x.f_y.f_b", "x.f_z.some.f_a"] {
            assert!(dropped.contains(field) && owned.contains(field), "{field} is freed by tag: {dropped}\n{owned}");
        }
    }
}

/// Lane 884 (B-2104, review B1): whether every value tail of `e` (through blocks, `if` and `match`) is a field read of a `?`
/// (`r?.buf`), a diverging tail aside. Any other tail (a lent field, a name, a call) makes the construct's value a view or a mix.
fn all_tails_try_field(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Field { base, .. } => matches!(base.kind, ExprKind::Try(..)),
        ExprKind::Block(b) => b.tail.as_ref().map_or(false, |t| all_tails_try_field(t)),
        ExprKind::If { then, els, .. } => {
            then.tail.as_ref().map_or(false, |t| all_tails_try_field(t)) && els.as_ref().and_then(|b| b.tail.as_ref()).map_or(false, |t| all_tails_try_field(t))
        }
        ExprKind::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| all_tails_try_field(&a.body)),
        _ => false,
    }
}

#[cfg(test)]
mod b864_tests {
    use super::*;

    fn find_dollar_outside_literals(src: &str) -> Option<(usize, String)> {
        let b = src.as_bytes();
        let mut i = 0;
        let mut line = 1usize;
        while i < b.len() {
            if b[i] == b'\n' {
                line += 1;
                i += 1;
                continue;
            }
            if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    if b[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                i = (i + 2).min(b.len());
                continue;
            }
            if b[i] == b'"' || b[i] == b'\'' {
                let q = b[i];
                i += 1;
                while i < b.len() {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        if b[i + 1] == b'\n' {
                            line += 1;
                        }
                        i += 2;
                        continue;
                    }
                    if b[i] == b'\n' {
                        line += 1;
                    }
                    let ch = b[i];
                    i += 1;
                    if ch == q {
                        break;
                    }
                }
                continue;
            }
            if b[i] == b'$' {
                let text = src.lines().nth(line - 1).unwrap_or("").to_string();
                return Some((line, text));
            }
            i += 1;
        }
        None
    }

    #[test]
    fn mangle_ident_map_preserves_clean_and_disambiguates_collisions() {
        let m = mangle_ident_map(["Point", "DecodeError", "Trait$dyn", "a$P", "a_P"]);
        assert_eq!(m["Point"], "Point");
        assert_eq!(m["DecodeError"], "DecodeError");
        assert_eq!(m["Trait$dyn"], "Trait_dyn");
        assert_ne!(m["a$P"], m["a_P"]);
        assert!(m["a$P"].starts_with("a_P__i"));
        assert!(m["a_P"].starts_with("a_P__i"));
        let vals: std::collections::HashSet<&str> = m.values().map(String::as_str).collect();
        assert_eq!(vals.len(), m.len());
    }

    #[test]
    fn b864_clashing_items_and_dyn_trait_emit_no_dollar_and_compile_pedantic_c11() {
        let dir = std::env::temp_dir().join(format!("caiman_b864_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let files: &[(&str, &str)] = &[
            (
                "shared.cm",
                "sealed trait Draw {\n    fn draw(borrow self): Int;\n}\n",
            ),
            (
                "a.cm",
                "import shared;\n\
                struct P { x: Int }\n\
                enum E { A(Int), B }\n\
                enum RecNode { Leaf, Link(RecNode) }\n\
                struct NodeBox { val: Int, next: Option[NodeBox] }\n\
                unique type CellHolder { c: Cell[P] }\n\
                struct PlainStr { s: Str, v: Int }\n\
                static K: Int = 10;\n\
                pub fn open(n: Int): Int { n + 1 }\n\
                registry Reg: Registry[Int, fn(Int): Int] { 1 => open };\n\
                sealed trait Shape { fn area(borrow self): Int; }\n\
                impl Shape for P { fn area(borrow self): Int { self.x * 2 } }\n\
                impl Draw for P { fn draw(borrow self): Int { self.x + 100 } }\n\
                pub fn run_a(n: Int): Int {\n\
                    let p = P { x: n };\n\
                    let e = E::A(n);\n\
                    let rn = RecNode::Link(RecNode::Leaf);\n\
                    let nb = NodeBox { val: n, next: Some(NodeBox { val: 1, next: None }) };\n\
                    var ch = 0;\n\
                    arena ar {\n\
                        let h = CellHolder.new_in(ar, c: P { x: 1 });\n\
                        ch = h.c.get().x;\n\
                    }\n\
                    let ps = PlainStr { s: \"aa_\" + \"1\", v: 1 };\n\
                    let s: dyn Shape = p;\n\
                    let d: dyn Draw = P { x: n };\n\
                    let ev = match e { E::A(v) => v, E::B => 0 };\n\
                    let rv = match rn { RecNode::Link(_) => 1, RecNode::Leaf => 0 };\n\
                    let rg = match Reg.call(1, n) { Some(v) => v, None => 0 };\n\
                    K + s.area() + d.draw() + ev + rv + rg + ps.v + nb.val + ch\n\
                }\n",
            ),
            (
                "b.cm",
                "import shared;\n\
                struct P { y: Int }\n\
                enum E { A(Int), B }\n\
                enum RecNode { Leaf, Link(RecNode) }\n\
                struct NodeBox { val: Int, next: Option[NodeBox] }\n\
                unique type CellHolder { c: Cell[P] }\n\
                struct PlainStr { s: Str, v: Int }\n\
                static K: Int = 20;\n\
                pub fn open(n: Int): Int { n + 2 }\n\
                registry Reg: Registry[Int, fn(Int): Int] { 1 => open };\n\
                sealed trait Shape { fn area(borrow self): Int; }\n\
                impl Shape for P { fn area(borrow self): Int { self.y * 3 } }\n\
                impl Draw for P { fn draw(borrow self): Int { self.y + 200 } }\n\
                pub fn run_b(n: Int): Int {\n\
                    let p = P { y: n };\n\
                    let e = E::A(n);\n\
                    let rn = RecNode::Link(RecNode::Leaf);\n\
                    let nb = NodeBox { val: n, next: Some(NodeBox { val: 2, next: None }) };\n\
                    var ch = 0;\n\
                    arena ar {\n\
                        let h = CellHolder.new_in(ar, c: P { y: 1 });\n\
                        ch = h.c.get().y;\n\
                    }\n\
                    let ps = PlainStr { s: \"bb_\" + \"2\", v: 2 };\n\
                    let s: dyn Shape = p;\n\
                    let d: dyn Draw = P { y: n };\n\
                    let ev = match e { E::A(v) => v, E::B => 0 };\n\
                    let rv = match rn { RecNode::Link(_) => 1, RecNode::Leaf => 0 };\n\
                    let rg = match Reg.call(1, n) { Some(v) => v, None => 0 };\n\
                    K + s.area() + d.draw() + ev + rv + rg + ps.v + nb.val + ch\n\
                }\n",
            ),
            (
                "main.cm",
                "import a;\n\
                import b;\n\
                struct a_P { z: Int }\n\
                static a_K: Int = 7;\n\
                pub fn main() {\n\
                    let ap = a_P { z: 5 };\n\
                    print(a.run_a(3), b.run_b(4), ap.z + a_K);\n\
                }\n",
            ),
        ];
        for (rel, text) in files {
            std::fs::write(dir.join(rel), text).unwrap();
        }
        let loaded = crate::loader::load_program(dir.join("main.cm").to_str().unwrap()).expect("loads");
        let (prog, _) = crate::front_end_prog(loaded.prog).expect("checks");

        let interp_out = crate::interp::run_args(&prog, Vec::new());
        assert!(interp_out.error.is_none(), "interp error: {:?}", interp_out.error);
        let want: Vec<&str> = interp_out.trace.iter().filter_map(|l| crate::printed_text(l)).collect();
        assert_eq!(want, vec!["132 254 12"]);

        let ast_c = emit(&prog).expect("AST emit-c");
        if let Some((ln, text)) = find_dollar_outside_literals(&ast_c) {
            panic!("AST C contains `$` outside literals/comments at line {}: {}", ln, text);
        }

        let base_mir = crate::mir_cli::lower_checked(&prog).expect("MIR lower");
        let mut opt_mir = base_mir.clone();
        crate::mir_opt::optimize(&mut opt_mir);
        let mir_c_o0 = super::cgen_mir::emit(&prog, &base_mir).expect("MIR O0 emit-c");
        let mir_c_o1 = super::cgen_mir::emit(&prog, &opt_mir).expect("MIR O1 emit-c");
        for (label, c) in [("MIR O0", &mir_c_o0), ("MIR O1", &mir_c_o1)] {
            if let Some((ln, text)) = find_dollar_outside_literals(c) {
                panic!("{} C contains `$` outside literals/comments at line {}: {}", label, ln, text);
            }
        }

        for (name, c_text) in [("ast", &ast_c), ("mir_o0", &mir_c_o0), ("mir_o1", &mir_c_o1)] {
            let c_path = dir.join(format!("{name}.c"));
            let bin_path = dir.join(format!("{name}_bin"));
            std::fs::write(&c_path, c_text).unwrap();
            let cc = std::process::Command::new("cc")
                .args(["-std=c11", "-pedantic-errors", "-Werror", "-o"])
                .arg(&bin_path)
                .arg(&c_path)
                .arg("-lm")
                .output()
                .expect("run cc");
            assert!(
                cc.status.success(),
                "{name}: cc -std=c11 -pedantic-errors -Werror failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&cc.stdout),
                String::from_utf8_lossy(&cc.stderr)
            );
            let run = std::process::Command::new(&bin_path).output().expect("run binary");
            assert!(run.status.success(), "{name} binary failed: {}", String::from_utf8_lossy(&run.stderr));
            let got: Vec<&str> = std::str::from_utf8(&run.stdout).unwrap().lines().collect();
            assert_eq!(got, want, "{name} stdout mismatch");
        }

        for (fname, content) in emit_split(&prog, 2).expect("AST split") {
            if let Some((ln, text)) = find_dollar_outside_literals(&content) {
                panic!("AST split {} contains `$` at line {}: {}", fname, ln, text);
            }
        }
        for (fname, content) in super::cgen_mir::emit_split(&prog, &opt_mir, 2).expect("MIR split") {
            if let Some((ln, text)) = find_dollar_outside_literals(&content) {
                panic!("MIR split {} contains `$` at line {}: {}", fname, ln, text);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
