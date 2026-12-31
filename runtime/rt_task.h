// area: sched: task and channel types, scheduler state
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* Lane 134: a sealed local channel's slot is given back for reuse when its creator finishes (rt_reclaim_chans). Under
   AddressSanitizer (gcc's __SANITIZE_ADDRESS__, clang's __has_feature(address_sanitizer)) it never is, so a hole in the
   compiler's sealed proof (a send on a freed channel) stays a loud error (rt_send_dead) instead of aliasing the next channel;
   -DRT_NO_CHAN_REUSE does the same in any build. */
#if defined(__SANITIZE_ADDRESS__) && !defined(RT_NO_CHAN_REUSE)
#define RT_NO_CHAN_REUSE 1
#endif
#if defined(__has_feature)
#if __has_feature(address_sanitizer) && !defined(RT_NO_CHAN_REUSE)
#define RT_NO_CHAN_REUSE 1
#endif
#endif
typedef struct rt_uwinfo { const char* fname; const char* tname; int has_dl; int64_t dl; } rt_uwinfo;
extern const rt_uwinfo rt_uwtab[];
extern rt_fhdr* rt_uw_new(int k, void* v);

/* A resource binding: where its value is, where its serial is, its size, and its unwinder (rt_uwtab). */
typedef struct rt_slot { void* val; int64_t* serial; size_t sz; int k; } rt_slot;
typedef struct rt_uwq { int k; void* val; const char* fname; const char* tname; int has_dl; int64_t dl; struct rt_uwq* next; } rt_uwq;
#ifndef ST_WSELECT
#define ST_WSELECT 8
#endif

typedef struct rt_trace_pod {
    int64_t trace_hi;
    int64_t trace_lo;
    int64_t span_id;
    int64_t apm_packed;
} rt_trace_pod;

typedef struct rt_ctx_pod {
    int64_t deadline_ns;           /* 0 = unbounded; monotonic ns */
    int64_t cancel_handle;         /* 0 = immortal root; ((gen_u32 << 32) | slot_u32) */
    rt_trace_pod trace;            /* 32 bytes */
    int64_t tenant_principal_hash; /* keyed 64-bit hash, 0 = anonymous */
    int64_t scope_epoch;           /* [63..48] depth | [47..0] origin_riverflow_num */
} rt_ctx_pod;
_Static_assert(sizeof(rt_ctx_pod) == 64, "rt_ctx_pod must be 64 bytes");

typedef struct rt_ctx_frame {
    uint64_t deadline_ns;
    int64_t  cancel_handle;
    int64_t  serial;
} rt_ctx_frame;

typedef struct rt_sel_node rt_sel_node;
typedef struct rt_sel_list {
    rt_sel_node* head;
    rt_sel_node* tail;
} rt_sel_list;

struct rt_sel_node {
    rt_sel_node* prev;
    rt_sel_node* next;
    rt_sel_list* list; /* &chan->sel_rw or &chan->sel_sw; NULL for ctx_done/after */
    int32_t task_id;
    int32_t arm_idx;
};
_Static_assert(sizeof(rt_sel_node) == 32, "rt_sel_node must be 32 bytes");

/* Cleanups of plain/wrapped C stack frames that longjmp(rt_fail_jb/rt_abandon_jb) would otherwise skip (B-2298). */
typedef struct rt_pclean { void (*fn)(void*); struct rt_pclean* next; } rt_pclean;

typedef struct rt_task {
    const char* name;
    int status;
    int wait_arg;
    int* wait_ids;
    int wait_n;
    int cancelled;
    int unwinding;
    /* Lane 284 (F1): the riverflow failed (a runtime error): it unwinds like a cancelled one and a join of it fails (F2). */
    int failed;
    rt_fhdr** frames;
    int nframes;
    int capframes;
    void* result;
    size_t resultsz;
    int has_result;
    /* Lane 916 (B-2201, B-2202): the by-tag drop of the result, set at the spawn (rt_result_drop, rt_race_drop) when the result owns a
       buffer or is counted (NULL otherwise); rt_result_copy clears it when the join or the race winner moves the result out, and
       rt_reclaim_all runs it on a result nobody took. */
    void (*rdrop)(void*);
    int race_active;
    int race_n;
    int* race_ids;
    int race_winner;
    /* Resource bindings of a state machine's frames, innermost last (R-OWN-9): what unwinding runs. */
    rt_slot* slots;
    int nslots;
    int capslots;
    rt_slot slots_inl[8];
    /* The on_unwind calls still to run, in order, and the deadline counter of the running one (DECISIONS.md 17.5). */
    rt_uwq* uwq_head;
    rt_uwq* uwq_tail;
    int has_budget;
    int64_t budget;
    /* Host I/O (DECISIONS.md 25.4): a riverflow waiting on a descriptor (ST_WFD), its direction (1 for write),
       whether the scheduler saw it ready, and the descriptor of a connection in progress (fd + 1; 0 for none). */
    int wait_write;
    int fd_ready;
    /* B-1003 (lane 371): epoll refused this wait's descriptor, so it is waited on by poll(2) and counted in rt_npollonly. */
    int poll_only;
    int64_t pend_plus1;
    /* Socket wait deadline (lane 135 N4): milliseconds for this riverflow's next wait (0 none), the absolute monotonic
       time of the wait it is in (ns, 0 none), its index in the 4-ary deadline min-heap (-1 not in heap, B-2405), and
       whether that wait ended by timeout (the retried call then fails). */
    int64_t dl_ms_next;
    uint64_t wait_deadline_ns;
    int dl_heap_idx;
    int timed_out;
    /* Opt-in Linux io_uring batched send slot (-1 none) and saved deadline for EAGAIN fallback (B-2429). */
    int uring_slot;
    uint64_t uring_dl_ns;
    /* Ready queue (B4): in the queue; next waiter on the same channel (a task waits on at most one list). */
    int queued;
    int wnext;
    /* Reclaim (lane 029): detached = the spawn's handle was dropped, so nobody can join or cancel it; rest = the
       list a race waits on for its losers. */
    int detached;
    struct rt_chan* chans;
    /* Lane 492: the counted channels the spawn of this riverflow named as arguments (their slots), each held once until it finishes
       (rt_task_hold, rt_release_held in rt_finish): the first two in `held`, the rest in the block `heldx` (NULL until a third comes), `nheld`
       in all. A riverflow that never finishes (abandoned at exit, deadlocked) owns no block of its own for them in the common case. */
    int held[2];
    int nheld;
    int* heldx;
    int* rest;
    /* Lane 134: num = the riverflow's number (main 0, then 1, 2, ... one per spawn, never reused; what traces and
       `<riverflow N>` print, the interpreter's task index; the slot in rt_tasks is reused, the number is not). jw and jwn =
       the slot and the number of the riverflow waiting on this one in a join, race or cancel-wait (jw -1 for none). */
    int64_t num;
    int jw;
    int64_t jwn;
    rt_pclean* pclean;
#ifdef RT_ALLOC_PROFILE
    uint32_t psite; /* the task site of the spawn that made it: the result block is charged to it */
#endif
    /* B-2491 / B-2495: inline 8-frame Context stack, cancel waiter link, and select state. */
    rt_ctx_frame* ctx_stk;      /* NULL until ctx_depth > 8; freed on task teardown */
    int ctx_depth;
    int ctx_cap;
    int cancel_woke;            /* 1 if woken by rt_cancel_fire */
    int ctx_cancel_latched;     /* latched across rt_net_timed_out for ctx_was_canceled() */
    int cwait_slot;             /* <= 0 if not linked as cancel waiter */
    int cwait_prev;
    int cwait_next;
    int sel_winner;             /* -1 while ST_WSELECT; >= 0 once claimed */
    rt_sel_node* sel_nodes;     /* frame-embedded array from generated struct F_<fn> */
    int sel_n;                  /* count of nodes in sel_nodes */
    int sel_after_arm;          /* -1 or arm index for `after` deadline expiry */
    int sel_ctx_arm;            /* -1 or arm index for `ctx_done` cancel/deadline wake */
    uint64_t sel_ctx_dl_ns;     /* explicit deadline_ns of ctx_done(c) arm; 0 if unbounded */
    rt_ctx_frame ctx_inl[8];
} rt_task;

typedef struct rt_chan {
    int64_t cap;
    int policy;
    /* Lane 077: 1 when the run is seeded (a copy of rt_seeded made at rt_chan_new), else 0. The push and the receive test this field, not
       the global: it sits in the cache line they have just read, so the unseeded path pays one compare of memory with 0 (B-1262). It fills
       the padding after `policy`, so the channel is no larger for it. */
    unsigned char seeded;
    /* Lane 492 (B-473 first slice): counted = 1 when the channel is freed by its hold count (`holds`: the `let` bindings of the channel and the
       spawn arguments that name it, rt_chan_hold, rt_chan_release, rt_task_hold); 0 for every other channel, whose hold calls do nothing. It and
       `local` (a value of 0 to 2) share the padding after `seeded`, and `holds` sits where `local` was, so the record is no larger. */
    unsigned char counted;
    unsigned char local;
    size_t esz;
    unsigned char* buf;
    size_t bcap;
    size_t head;
    size_t count;
    /* FIFO lists of the riverflows blocked on a send (room) and on a recv (a message), by task id; -1 for none. */
    int sw_head, sw_tail, rw_head, rw_tail;
    int id;
    /* Reclaim (lane 029): local = the compiler proved no other riverflow can receive on it (cgen.rs chan_local); the
       creating riverflow's list of channels, freed when it finishes. Lane 134: local is 0 (not local), 1 (local: the creator
       is the only receiver, a sender may outlive it, so a tombstone is kept and the slot is never reused) or 2 (sealed: local,
       and the channel value never leaves the creating riverflow, so once that finished nobody can name the channel: no sender
       can exist, no tombstone is needed and the slot is reused). num = the creation number (the interpreter's channel index;
       id is the slot in rt_chans, which a sealed channel's successor may take). */
    int holds;
    int64_t num;
    struct rt_chan* onext;
    /* Frees what one buffered element owns (a Bytes buffer inside it); NULL when the element type owns nothing. */
    void (*drop)(void*);
    /* Lane 077: seeded runs only (NULL otherwise). The tick each buffered message becomes visible at, in step with buf (same
       ring: slot (head + i) % bcap), allocated and grown with it and freed with it. */
    uint64_t* vis;
    /* B-2495: select waiter lists (non-intrusive to sw_head/rw_head single-channel fast path). */
    rt_sel_list sel_rw;
    rt_sel_list sel_sw;
} rt_chan;

/* What a freed local channel leaves behind, by channel id (grown on demand): the sends it would still have buffered
   (capacity minus the buffered messages dropped at the free), its policy and its element drop. The channel then behaves
   exactly like one nobody receives on (the interpreter's view): the first `room` sends are dropped, the next ones follow
   the policy (Block waits forever, Fail gets Err(Full)). */
typedef struct rt_dead_info {
    int64_t room;
    int policy; /* -1: a sealed channel (lane 134): no sender can exist, a send on it is a compiler bug */
    void (*drop)(void*);
    int64_t num; /* the channel's creation number, for the traces of a send on it */
    int ghost1;  /* lane 077: seeded runs only: 1 + the index of the ghost (rt_ghost) of the messages the interpreter still holds, 0 for none */
} rt_dead_info;

/* Lane 077: the interpreter never frees a channel, so the messages a freed channel held (and the ones later sent into its free room)
   stay in its buffer, and the clock advance looks at their front. A ghost keeps just the visible ticks of those messages, as a ring
   (plain malloc; seeded runs only), so a seeded C run advances the clock where the interpreter does. */
typedef struct rt_ghost { uint64_t* tick; size_t head; size_t count; size_t cap; } rt_ghost;

static rt_task** rt_tasks = NULL;
/* What rt_tasks[id] points to once a riverflow's record is freed: done, not cancelled, nothing owned. */
/* What rt_chans[id] points to once a local channel is freed (its receiver is gone; rt_dead_info says what a send does).
   cap 0: it is never runnable for a blocked sender, so it is never woken. */
static rt_dead_info* rt_dead_tab = NULL;
static int rt_dead_cap = 0;
static rt_chan rt_dead_chan = { .cap = 0, .sw_head = -1, .sw_tail = -1, .rw_head = -1, .rw_tail = -1, .id = -1, .sel_rw = { NULL, NULL }, .sel_sw = { NULL, NULL } };
static rt_task rt_dead_task = { .name = "(freed)", .status = ST_DONE, .dl_heap_idx = -1, .uring_slot = -1, .num = -1, .jw = -1, .cwait_slot = -1, .cwait_prev = -1, .cwait_next = -1, .sel_winner = -1, .sel_after_arm = -1, .sel_ctx_arm = -1 };
/* Lane 134: the free slots of rt_tasks, a FIFO list threaded through rt_tfree (rt_tfree[s] is the next free slot after s,
   -1 for none; same capacity as rt_tasks), its head and tail; the number of riverflows spawned so far (the next one is
   rt_nspawned + 1); and the sticky flag set when a riverflow got a second live waiter (rt_jw_add): rt_wake_done then scans.
   One global per line: the split build (cgen.rs split_runtime) turns each `static` line into one `extern` declaration. */
static int* rt_tfree = NULL;
static int rt_tfh = -1;
static int rt_tft = -1;
static int64_t rt_nspawned = 0;
static int rt_jscan = 0;
/* The same for the slots of rt_chans (only a sealed channel's slot is given back, rt_reclaim_chans), and the number of
   channels made so far. */
static int* rt_cfree = NULL;
static int rt_cfh = -1;
static int rt_cft = -1;
static int64_t rt_nchanmade = 0;
static jmp_buf rt_abandon_jb;
/* Lane 284: where a failing riverflow other than main jumps back to (set once in rt_main, outside the step loop), and whether it
   is set (a runtime used without rt_main, as the C unit tests do, exits on every failure). */
static jmp_buf rt_fail_jb;
static int rt_fail_armed = 0;
/* Set right before an internal error (a broken compiler proof, never a program's own error): it ends the program wherever it
   happens, since the runtime's state can no longer be trusted. */
static int rt_fail_fatal = 0;
static int64_t rt_serial_ctr = 0;
static int rt_ntasks = 0;
static int rt_captasks = 0;
static rt_chan** rt_chans = NULL;
static int rt_nchans = 0;
static int rt_capchans = 0;
static int rt_cur = 0;
static int rt_halted = 0;
static int rt_error = 0;
static uint64_t rt_step = 0;
/* Lane 077 (DECISIONS 103.76 AD1): the seeded schedule. rt_seeded is set once, in rt_init_process, from CAIMAN_SEED; it is the one
   flag the dispatch, the send and the receive test (a predicted branch). rt_sim_rng is the interpreter's splitmix64 state (it
   starts at the seed), rt_sim_tick the logical tick, rt_sim_skew the clock skew of each riverflow by its number (rt_sim_nskew
   entries, rt_sim_capskew allocated), rt_sim_wall0 and rt_sim_mono0 the start of the two virtual clocks. One global per line. */
static int rt_seeded = 0;
static uint64_t rt_sim_rng = 0;
static uint64_t rt_sim_tick = 0;
static int64_t* rt_sim_skew = NULL;
static int64_t rt_sim_nskew = 0;
static int64_t rt_sim_capskew = 0;
static int64_t rt_sim_wall0 = 0;
static int64_t rt_sim_mono0 = 0;
static rt_ghost* rt_ghosts = NULL;
static int rt_nghosts = 0;
static int rt_capghosts = 0;

static rt_str* rt_pend = NULL;
static size_t rt_npend = 0;
static size_t rt_cappend = 0;
static rt_str* rt_dur = NULL;
static size_t rt_ndur = 0;
static size_t rt_capdur = 0;

/* B-2491: generational cancel tree table (slot 0 reserved as immortal root; handle = (gen << 32) | slot). */
#define RT_CANCEL_MAX_SLOTS (1 << 20)
typedef struct rt_cancel_slot {
    uint32_t gen;
    uint8_t  in_use;
    uint8_t  fired;
    int32_t  parent;
    int32_t  first_child;
    int32_t  next_sibling;
    int32_t  prev_sibling;
    int32_t  waiter_head;
    int32_t  next_free;
} rt_cancel_slot;

static rt_cancel_slot* rt_cancel_tab = NULL;
static int rt_cancel_cap = 0;
static int rt_cancel_n = 0;
static int rt_cancel_free_head = -1;
static int64_t rt_ctx_serial_ctr = 0;

static inline void rt_fail_s(const char* s);
static inline void rt_enqueue(int i);
static inline void rt_fd_close(int fd);
static inline void rt_wfd_detach(int h);
static inline int rt_sel_try_claim_raw(int tid, int arm_idx);

// core: id=runtime.rt_task.rt_ctx_min_nonzero cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_ctx_min_nonzero(uint64_t a, uint64_t b) {
    if (a == 0) return b;
    if (b == 0) return a;
    return a < b ? a : b;
}

// core: id=runtime.rt_task.rt_ctx_frame_at cost=O1 alloc=no syscalls=0 hot=none tune=inline 8-frame array before spill
static inline rt_ctx_frame* rt_ctx_frame_at(rt_task* t, int idx) {
    return idx < 8 ? &t->ctx_inl[idx] : &t->ctx_stk[idx - 8];
}

// core: id=runtime.rt_task.rt_ctx_top_deadline_ns cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_ctx_top_deadline_ns(int tid) {
    rt_task* t;
    if (tid < 0 || tid >= rt_ntasks) return 0;
    t = rt_tasks[tid];
    if (t == &rt_dead_task || t->ctx_depth <= 0) return 0;
    return rt_ctx_frame_at(t, t->ctx_depth - 1)->deadline_ns;
}

// core: id=runtime.rt_task.rt_ctx_top_cancel cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_ctx_top_cancel(int tid) {
    rt_task* t;
    if (tid < 0 || tid >= rt_ntasks) return 0;
    t = rt_tasks[tid];
    if (t == &rt_dead_task || t->ctx_depth <= 0) return 0;
    return rt_ctx_frame_at(t, t->ctx_depth - 1)->cancel_handle;
}

// core: id=runtime.rt_task.rt_cancel_ensure_init cost=O1 alloc=bounded syscalls=0 hot=none tune=lazy one-time allocation of 64-slot generational cancel table
static inline void rt_cancel_ensure_init(void) {
    if (__builtin_expect(rt_cancel_tab != NULL, 1)) return;
    rt_cancel_cap = 64;
    rt_cancel_tab = (rt_cancel_slot*)rt_alloc(sizeof(rt_cancel_slot) * (size_t)rt_cancel_cap);
    rt_cancel_tab[0].gen = 0;
    rt_cancel_tab[0].in_use = 1;
    rt_cancel_tab[0].fired = 0;
    rt_cancel_tab[0].parent = -1;
    rt_cancel_tab[0].first_child = -1;
    rt_cancel_tab[0].next_sibling = -1;
    rt_cancel_tab[0].prev_sibling = -1;
    rt_cancel_tab[0].waiter_head = -1;
    rt_cancel_tab[0].next_free = -1;
    rt_cancel_n = 1;
    rt_cancel_free_head = -1;
}

// core: id=runtime.rt_task.rt_cancel_lookup cost=O1 alloc=no syscalls=0 hot=none tune=O(1) generation-checked slot lookup
static inline int rt_cancel_lookup(int64_t handle) {
    uint32_t slot, gen;
    if (handle <= 0 || rt_cancel_tab == NULL) return -1;
    slot = (uint32_t)((uint64_t)handle & 0xffffffffu);
    gen = (uint32_t)((uint64_t)handle >> 32);
    if (slot == 0 || (int)slot >= rt_cancel_n) return -1;
    if (!rt_cancel_tab[slot].in_use || rt_cancel_tab[slot].gen != gen) return -1;
    return (int)slot;
}

// core: id=runtime.rt_task.rt_cwait_detach cost=O1 alloc=no syscalls=0 hot=none tune=O(1) doubly-linked unlink from cancel slot waiter list
static inline void rt_cwait_detach(int tid) {
    rt_task* t;
    int slot, pv, nx;
    if (tid < 0 || tid >= rt_ntasks) return;
    t = rt_tasks[tid];
    if (t == &rt_dead_task) return;
    slot = t->cwait_slot;
    if (slot <= 0 || rt_cancel_tab == NULL || slot >= rt_cancel_n) {
        t->cwait_slot = -1;
        t->cwait_prev = -1;
        t->cwait_next = -1;
        return;
    }
    pv = t->cwait_prev;
    nx = t->cwait_next;
    if (pv >= 0 && pv < rt_ntasks && rt_tasks[pv] != &rt_dead_task) rt_tasks[pv]->cwait_next = nx;
    else if (rt_cancel_tab[slot].waiter_head == tid) rt_cancel_tab[slot].waiter_head = nx;
    if (nx >= 0 && nx < rt_ntasks && rt_tasks[nx] != &rt_dead_task) rt_tasks[nx]->cwait_prev = pv;
    t->cwait_slot = -1;
    t->cwait_prev = -1;
    t->cwait_next = -1;
}

// core: id=runtime.rt_task.rt_cwait_attach cost=O1 alloc=no syscalls=0 hot=none tune=O(1) intrusive link onto cancel slot waiter list
static inline void rt_cwait_attach(int tid, int64_t cancel_handle) {
    int slot, old;
    rt_task* t;
    rt_cwait_detach(tid);
    if (cancel_handle <= 0) return;
    slot = rt_cancel_lookup(cancel_handle);
    if (slot <= 0) return;
    t = rt_tasks[tid];
    old = rt_cancel_tab[slot].waiter_head;
    t->cwait_slot = slot;
    t->cwait_prev = -1;
    t->cwait_next = old;
    if (old >= 0 && old < rt_ntasks && rt_tasks[old] != &rt_dead_task) rt_tasks[old]->cwait_prev = tid;
    rt_cancel_tab[slot].waiter_head = tid;
}

// core: id=runtime.rt_task.rt_sel_detach_all cost=On alloc=no syscalls=0 hot=none tune=O(N) doubly-linked unlink of frame-embedded select nodes
static inline void rt_sel_detach_all(int tid) {
    rt_task* t = rt_tasks[tid];
    int k;
    if (t == &rt_dead_task || t->sel_nodes == NULL || t->sel_n <= 0) return;
    for (k = 0; k < t->sel_n; k++) {
        rt_sel_node* nd = &t->sel_nodes[k];
        rt_sel_list* lst = nd->list;
        if (lst == NULL) continue;
        if (nd->prev != NULL) nd->prev->next = nd->next;
        else lst->head = nd->next;
        if (nd->next != NULL) nd->next->prev = nd->prev;
        else lst->tail = nd->prev;
        nd->prev = NULL;
        nd->next = NULL;
        nd->list = NULL;
    }
}

// core: id=runtime.rt_task.rt_cancel_wake_waiters cost=On alloc=bounded syscalls=0 hot=none tune=wakes ST_WFD and ST_WSELECT waiters on a fired cancel slot
static inline void rt_cancel_wake_waiters(int slot) {
    while (rt_cancel_tab[slot].waiter_head >= 0) {
        int tid = rt_cancel_tab[slot].waiter_head;
        rt_task* wt = (tid >= 0 && tid < rt_ntasks) ? rt_tasks[tid] : &rt_dead_task;
        rt_cwait_detach(tid);
        if (wt == &rt_dead_task) continue;
        if (wt->status == ST_WFD) {
            rt_wfd_detach(tid);
            if (wt->pend_plus1 > 0) {
                rt_fd_close((int)(wt->pend_plus1 - 1));
                wt->pend_plus1 = 0;
            }
            wt->fd_ready = 0;
            wt->cancel_woke = 1;
            wt->status = ST_READY;
            rt_enqueue(tid);
        } else if (wt->status == ST_WSELECT && wt->sel_ctx_arm >= 0) {
            if (rt_sel_try_claim_raw(tid, wt->sel_ctx_arm)) wt->cancel_woke = 1;
        }
    }
}

// core: id=runtime.rt_task.rt_cancel_new cost=O1 alloc=bounded syscalls=0 hot=none tune=allocates generational child slot from freelist or geometric table growth
static inline int64_t rt_cancel_new(int64_t parent_handle) {
    int parent_slot = -1;
    int parent_fired = 0;
    int s;
    rt_cancel_ensure_init();
    if (parent_handle == 0) {
        parent_slot = 0;
    } else {
        parent_slot = rt_cancel_lookup(parent_handle);
        if (parent_slot < 0) {
            parent_fired = 1;
        } else {
            parent_fired = rt_cancel_tab[parent_slot].fired != 0;
        }
    }
    if (rt_cancel_free_head >= 0) {
        s = rt_cancel_free_head;
        rt_cancel_free_head = rt_cancel_tab[s].next_free;
    } else {
        if (rt_cancel_n == rt_cancel_cap) {
            int nc;
            rt_cancel_slot* nt;
            if (rt_cancel_cap >= RT_CANCEL_MAX_SLOTS) return -1;
            nc = rt_cancel_cap * 2;
            if (nc > RT_CANCEL_MAX_SLOTS) nc = RT_CANCEL_MAX_SLOTS;
            nt = (rt_cancel_slot*)rt_alloc(sizeof(rt_cancel_slot) * (size_t)nc);
            memcpy(nt, rt_cancel_tab, sizeof(rt_cancel_slot) * (size_t)rt_cancel_n);
            rt_free_block(rt_cancel_tab);
            rt_cancel_tab = nt;
            rt_cancel_cap = nc;
        }
        s = rt_cancel_n++;
        rt_cancel_tab[s].gen = 1;
    }
    if (rt_cancel_tab[s].gen == 0) rt_cancel_tab[s].gen = 1;
    rt_cancel_tab[s].in_use = 1;
    rt_cancel_tab[s].fired = (uint8_t)(parent_fired ? 1 : 0);
    rt_cancel_tab[s].first_child = -1;
    rt_cancel_tab[s].waiter_head = -1;
    rt_cancel_tab[s].next_free = -1;
    if (parent_slot >= 0) {
        int fc = rt_cancel_tab[parent_slot].first_child;
        rt_cancel_tab[s].parent = parent_slot;
        rt_cancel_tab[s].prev_sibling = -1;
        rt_cancel_tab[s].next_sibling = fc;
        if (fc >= 0) rt_cancel_tab[fc].prev_sibling = s;
        rt_cancel_tab[parent_slot].first_child = s;
    } else {
        rt_cancel_tab[s].parent = -1;
        rt_cancel_tab[s].prev_sibling = -1;
        rt_cancel_tab[s].next_sibling = -1;
    }
    return ((int64_t)rt_cancel_tab[s].gen << 32) | (int64_t)(uint32_t)s;
}

// core: id=runtime.rt_task.rt_cancel_fire cost=On alloc=bounded syscalls=0 hot=none tune=iterative 0-alloc O(subtree) cancel cascade
static inline void rt_cancel_fire(int64_t handle) {
    int root = rt_cancel_lookup(handle);
    int cur;
    if (root <= 0 || rt_cancel_tab[root].fired) return;
    cur = root;
    for (;;) {
        if (!rt_cancel_tab[cur].fired) {
            rt_cancel_tab[cur].fired = 1;
            rt_cancel_wake_waiters(cur);
        }
        if (rt_cancel_tab[cur].first_child >= 0) {
            cur = rt_cancel_tab[cur].first_child;
            continue;
        }
        while (cur != root && rt_cancel_tab[cur].next_sibling < 0) {
            cur = rt_cancel_tab[cur].parent;
            if (cur < 0) return;
        }
        if (cur == root) break;
        cur = rt_cancel_tab[cur].next_sibling;
    }
}

// core: id=runtime.rt_task.rt_cancel_release cost=On alloc=no syscalls=0 hot=none tune=detaches slot, bumps generation, and pushes onto freelist
static inline void rt_cancel_release(int64_t handle) {
    int s = rt_cancel_lookup(handle);
    int p, ps, ns, c;
    uint32_t ng;
    if (s <= 0) return;
    while (rt_cancel_tab[s].waiter_head >= 0) rt_cwait_detach(rt_cancel_tab[s].waiter_head);
    p = rt_cancel_tab[s].parent;
    ps = rt_cancel_tab[s].prev_sibling;
    ns = rt_cancel_tab[s].next_sibling;
    if (p >= 0 && p < rt_cancel_n && rt_cancel_tab[p].in_use) {
        if (ps >= 0) rt_cancel_tab[ps].next_sibling = ns;
        else rt_cancel_tab[p].first_child = ns;
        if (ns >= 0) rt_cancel_tab[ns].prev_sibling = ps;
    }
    rt_cancel_tab[s].parent = -1;
    rt_cancel_tab[s].prev_sibling = -1;
    rt_cancel_tab[s].next_sibling = -1;
    c = rt_cancel_tab[s].first_child;
    while (c >= 0) {
        int nc = rt_cancel_tab[c].next_sibling;
        rt_cancel_tab[c].parent = -1;
        rt_cancel_tab[c].prev_sibling = -1;
        rt_cancel_tab[c].next_sibling = -1;
        c = nc;
    }
    rt_cancel_tab[s].first_child = -1;
    ng = (rt_cancel_tab[s].gen + 1u) & 0x7fffffffu;
    if (ng == 0) ng = 1;
    rt_cancel_tab[s].gen = ng;
    rt_cancel_tab[s].in_use = 0;
    rt_cancel_tab[s].fired = 0;
    rt_cancel_tab[s].next_free = rt_cancel_free_head;
    rt_cancel_free_head = s;
}

// core: id=runtime.rt_task.rt_cancel_is_fired cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_cancel_is_fired(int64_t handle) {
    int s;
    if (handle == 0) return 0;
    s = rt_cancel_lookup(handle);
    if (s <= 0) return 0;
    return rt_cancel_tab[s].fired ? 1 : 0;
}

// core: id=runtime.rt_task.rt_cancel_tab_release cost=O1 alloc=no syscalls=0 hot=none tune=reclaims rt_cancel_tab at exit for live_allocs == 0
static inline void rt_cancel_tab_release(void) {
    rt_cancel_slot* tab = rt_cancel_tab;
    if (tab == NULL) return;
    rt_cancel_tab = NULL;
    rt_cancel_cap = 0;
    rt_cancel_n = 0;
    rt_cancel_free_head = -1;
    rt_free_block(tab);
}

// core: id=runtime.rt_task.rt_ctx_scope_enter cost=O1 alloc=bounded syscalls=0 hot=none tune=0 allocs for depth < 8 in inline ctx_inl[8]
static inline int64_t rt_ctx_scope_enter(int64_t cand_dl_ns, int64_t child_cancel) {
    rt_task* t = rt_tasks[rt_cur];
    uint64_t top_dl = rt_ctx_top_deadline_ns(rt_cur);
    uint64_t cand = cand_dl_ns > 0 ? (uint64_t)cand_dl_ns : 0;
    uint64_t eff_dl = rt_ctx_min_nonzero(top_dl, cand);
    int64_t ser = ++rt_ctx_serial_ctr;
    rt_ctx_frame* dst;
    if (t->ctx_depth < 8) {
        dst = &t->ctx_inl[t->ctx_depth++];
    } else {
        int spill_idx = t->ctx_depth - 8;
        if (spill_idx >= t->ctx_cap) {
            int nc = t->ctx_cap ? t->ctx_cap * 2 : 8;
            rt_ctx_frame* ns = (rt_ctx_frame*)rt_alloc(sizeof(rt_ctx_frame) * (size_t)nc);
            if (t->ctx_stk != NULL) {
                memcpy(ns, t->ctx_stk, sizeof(rt_ctx_frame) * (size_t)t->ctx_cap);
                rt_free_block(t->ctx_stk);
            }
            t->ctx_stk = ns;
            t->ctx_cap = nc;
        }
        dst = &t->ctx_stk[spill_idx];
        t->ctx_depth++;
    }
    dst->deadline_ns = eff_dl;
    dst->cancel_handle = child_cancel;
    dst->serial = ser;
    return ser;
}

// core: id=runtime.rt_task.rt_ctx_scope_exit cost=On alloc=no syscalls=0 hot=none tune=O(1) LIFO pop in common case; handles out-of-order close and fires owned cancel handle
static inline void rt_ctx_scope_exit(int64_t serial, int64_t owned_cancel_handle) {
    rt_task* t = rt_tasks[rt_cur];
    if (serial > 0 && t != &rt_dead_task && t->ctx_depth > 0) {
        int i;
        for (i = t->ctx_depth - 1; i >= 0; i--) {
            if (rt_ctx_frame_at(t, i)->serial == serial) {
                int j;
                for (j = i; j < t->ctx_depth - 1; j++) {
                    *rt_ctx_frame_at(t, j) = *rt_ctx_frame_at(t, j + 1);
                }
                t->ctx_depth--;
                break;
            }
        }
    }
    if (owned_cancel_handle > 0) {
        rt_cancel_fire(owned_cancel_handle);
        rt_cancel_release(owned_cancel_handle);
    }
}

// core: id=runtime.rt_task.rt_ctx_was_canceled cost=O1 alloc=no syscalls=0 hot=none tune=reads and clears cancel_woke and latched cancel flags on current riverflow
static inline int rt_ctx_was_canceled(void) {
    rt_task* t = rt_tasks[rt_cur];
    int w = t->cancel_woke || t->ctx_cancel_latched;
    t->cancel_woke = 0;
    t->ctx_cancel_latched = 0;
    return w;
}

#define RT_ROTL64(x, b) (((x) << (b)) | ((x) >> (64 - (b))))
#define RT_SIPROUND() do { \
    v0 += v1; v1 = RT_ROTL64(v1, 13); v1 ^= v0; v0 = RT_ROTL64(v0, 32); \
    v2 += v3; v3 = RT_ROTL64(v3, 16); v3 ^= v2; \
    v0 += v3; v3 = RT_ROTL64(v3, 21); v3 ^= v0; \
    v2 += v1; v1 = RT_ROTL64(v1, 17); v1 ^= v2; v2 = RT_ROTL64(v2, 32); \
} while (0)

// core: id=runtime.rt_task.rt_ctx_siphash cost=O1 alloc=no syscalls=0 hot=none tune=0-alloc keyed SipHash-2-4 over two 64-bit words
static inline int64_t rt_ctx_siphash(int64_t key0, int64_t key1, int64_t a, int64_t b) {
    uint64_t k0 = (uint64_t)key0, k1 = (uint64_t)key1;
    uint64_t v0 = UINT64_C(0x736f6d6570736575) ^ k0;
    uint64_t v1 = UINT64_C(0x646f72616e646f6d) ^ k1;
    uint64_t v2 = UINT64_C(0x6c7967656e657261) ^ k0;
    uint64_t v3 = UINT64_C(0x7465646279746573) ^ k1;
    uint64_t m0 = (uint64_t)a, m1 = (uint64_t)b;
    uint64_t bend = UINT64_C(16) << 56;
    v3 ^= m0; RT_SIPROUND(); RT_SIPROUND(); v0 ^= m0;
    v3 ^= m1; RT_SIPROUND(); RT_SIPROUND(); v0 ^= m1;
    v3 ^= bend; RT_SIPROUND(); RT_SIPROUND(); v0 ^= bend;
    v2 ^= 0xff;
    RT_SIPROUND(); RT_SIPROUND(); RT_SIPROUND(); RT_SIPROUND();
    return (int64_t)(v0 ^ v1 ^ v2 ^ v3);
}
#undef RT_SIPROUND
#undef RT_ROTL64

