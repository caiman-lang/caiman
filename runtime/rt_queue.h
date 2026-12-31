// area: sched/queue: task table, runnable test, ready queue, wait lists
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* A riverflow's record goes into a slot of rt_tasks: the oldest free slot if there is one (lane 134: a freed record's slot is
   reused, first in first out), else a new one at the end. Returns the slot. */
// core: id=runtime.rt_queue.rt_add_task cost=O1 alloc=bounded syscalls=0 hot=none tune=amortized O(1): a freed slot is taken first (FIFO); the table and its free list double together when full
static inline int rt_add_task(rt_task* t) {
    int s;
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_QUEUE);
#endif
    if (rt_tfh >= 0) {
        s = rt_tfh;
        rt_tfh = rt_tfree[s];
        if (rt_tfh < 0) rt_tft = -1;
        rt_tasks[s] = t;
        return s;
    }
    if (rt_ntasks == rt_captasks) {
        int nc = rt_captasks ? rt_captasks * 2 : 8;
        rt_task** np = (rt_task**)rt_alloc(sizeof(rt_task*) * (size_t)nc);
        int* nf = (int*)rt_alloc(sizeof(int) * (size_t)nc);
        rt_task** old_tasks = rt_tasks;
        int* old_tfree = rt_tfree;
        if (rt_ntasks > 0) {
            memcpy(np, rt_tasks, sizeof(rt_task*) * (size_t)rt_ntasks);
            memcpy(nf, rt_tfree, sizeof(int) * (size_t)rt_ntasks);
        }
        rt_tasks = np;
        rt_tfree = nf;
        rt_captasks = nc;
        __asm__ volatile("" ::: "memory");
        if (old_tasks != NULL) rt_free_block(old_tasks);
        if (old_tfree != NULL) rt_free_block(old_tfree);
    }
    s = rt_ntasks++;
    rt_tasks[s] = t;
    rt_tfree[s] = -1;
    return s;
}

/* A slot whose record was freed (rt_tasks[s] is rt_dead_task) joins the free list, at its tail. Never called with slot 0 (main). */
// core: id=runtime.rt_queue.rt_free_slot cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_free_slot(int s) {
    rt_tfree[s] = -1;
    if (rt_tft < 0) rt_tfh = s;
    else rt_tfree[rt_tft] = s;
    rt_tft = s;
}

/* The record a handle names (lane 134: the slot in the high half, the riverflow number in the low half), or
   rt_dead_task (done, not cancelled, nothing owned) when the handle is stale: its slot was freed, or now holds a
   later riverflow. Slot 0 is main, which no handle names; a moved-from or never-assigned handle place holds 0.
   Lane 916 (B-2206): the compare is of the low 32 bits of the number only, so a stale handle equals a later riverflow's
   handle after 2^32 spawns in its slot. That window stays: a joined named handle place is zeroed after the copy
   (`<place> = 0;`), and the 32-bit compare is a second line of defence only, for copies in `handle_shared` functions and
   the MIR emitter's stale detach; it is exact below 2^32 riverflows. */
// core: id=runtime.rt_queue.rt_th cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline rt_task* rt_th(int64_t h) {
    int64_t s = h >> 32;
    rt_task* t;
    if (s <= 0 || s >= rt_ntasks) return &rt_dead_task;
    t = rt_tasks[s];
    return (uint32_t)t->num == (uint32_t)h ? t : &rt_dead_task;
}

/* The handle of the riverflow in slot s (live): the slot in the high half, its number in the low half. */
// core: id=runtime.rt_queue.rt_handle cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_handle(int s) {
    return ((int64_t)s << 32) | (uint32_t)rt_tasks[s]->num;
}

/* The number a handle prints as `<riverflow N>`: its riverflow's number while the record lives, else the low half of the
   handle (exact below 2^32 riverflows). */
// core: id=runtime.rt_queue.rt_hnum cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_hnum(int64_t h) {
    rt_task* t = rt_th(h);
    return t != &rt_dead_task ? t->num : (int64_t)(uint32_t)h;
}

// core: id=runtime.rt_queue.rt_push_frame cost=O1 alloc=bounded syscalls=0 hot=none tune=amortized O(1): the frame array doubles when full
static inline void rt_push_frame(rt_task* t, rt_fhdr* f) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_QUEUE);
#endif
    if (t->nframes == t->capframes) {
        int nc = t->capframes ? t->capframes * 2 : 4;
        rt_fhdr** nf = (rt_fhdr**)rt_alloc(sizeof(rt_fhdr*) * (size_t)nc);
        rt_fhdr** old_frames = t->frames;
        if (t->nframes > 0) memcpy(nf, t->frames, sizeof(rt_fhdr*) * (size_t)t->nframes);
        t->frames = nf;
        t->capframes = nc;
        __asm__ volatile("" ::: "memory");
        if (old_frames != NULL) rt_free_block(old_frames);
    }
    t->frames[t->nframes++] = f;
}

// core: id=runtime.rt_queue.rt_push_child cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=none
static inline void rt_push_child(rt_fhdr* c) {
    rt_st_frames_call++;
#ifdef RT_PROFILER
    if (rt_stats_on) rt_sample_push(rt_tasks[rt_cur], c);
#endif
    rt_push_frame(rt_tasks[rt_cur], c);
}

// core: id=runtime.rt_queue.rt_forced cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=none
static inline int rt_forced(int i) {
    rt_task* t = rt_tasks[i];
    return t->cancelled && !t->unwinding && t->status != ST_DONE;
}

/* The number a channel prints as (lane 134): its creation number, from the record while it lives and from its tombstone
   after it was freed. The slot (`ci`, what the code passes around) is reused, the number is not. */
// core: id=runtime.rt_queue.rt_cnum cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_cnum(int ci) {
    return rt_chans[ci] == &rt_dead_chan ? rt_dead_tab[ci].num : rt_chans[ci]->num;
}

// core: id=runtime.rt_queue.rt_has_room cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_has_room(int c) {
    return (int64_t)rt_chans[c]->count < rt_chans[c]->cap;
}

/* Lane 077 (DECISIONS 103.76 AD1): the seeded schedule of the interpreter (interp.rs `Rng`, `draw_skew`, `front_visible`), ported draw
   for draw. splitmix64: the state advances by 0x9E3779B97F4A7C15 and is mixed; `below(n)` is the output modulo n. */
// core: id=runtime.rt_queue.rt_sim_next cost=O1 alloc=no syscalls=0 hot=none tune=seeded runs only
static inline uint64_t rt_sim_next(void) {
    uint64_t z;
    rt_sim_rng += 0x9E3779B97F4A7C15ull;
    z = rt_sim_rng;
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

// core: id=runtime.rt_queue.rt_sim_below cost=O1 alloc=no syscalls=0 hot=none tune=seeded runs only
static inline uint64_t rt_sim_below(uint64_t n) {
    return rt_sim_next() % n;
}

/* The riverflow `num` has just been made: it gets its clock skew, a draw of 0 to 6 minus 3 (interp.rs `draw_skew`, max_skew 3). The table
   is indexed by riverflow number; plain malloc, so the allocation statistics do not move. */
// core: id=runtime.rt_queue.rt_sim_skew_draw cost=O1 alloc=bounded syscalls=0 hot=none tune=seeded runs only; amortized O(1): the table doubles when full
static inline __attribute__((noinline, cold)) void rt_sim_skew_draw(int64_t num) {
    int64_t k = (int64_t)rt_sim_below(7) - 3;
    int64_t i;
    if (num >= rt_sim_capskew) {
        int64_t nc = rt_sim_capskew ? rt_sim_capskew * 2 : 64;
        int64_t* ns;
        while (nc <= num) nc *= 2;
        ns = (int64_t*)realloc(rt_sim_skew, sizeof(int64_t) * (size_t)nc);
        if (ns == NULL) rt_fail_s("out of memory");
        rt_sim_skew = ns;
        rt_sim_capskew = nc;
    }
    for (i = rt_sim_nskew; i < num; i++) rt_sim_skew[i] = 0;
    rt_sim_skew[num] = k;
    if (num >= rt_sim_nskew) rt_sim_nskew = num + 1;
}

/* A decimal u64, as the interpreter's --seed takes it (Rust `u64::from_str`: digits, one leading + allowed, no spaces, no overflow). */
// core: id=runtime.rt_queue.rt_sim_parse_seed cost=O1 alloc=no syscalls=0 hot=none tune=runs once at start-up
static inline int rt_sim_parse_seed(const char* s, uint64_t* out) {
    uint64_t v = 0;
    if (*s == '+') s++;
    if (*s == 0) return 0;
    for (; *s != 0; s++) {
        uint64_t d;
        if (*s < '0' || *s > '9') return 0;
        d = (uint64_t)(*s - '0');
        if (v > (UINT64_MAX - d) / 10) return 0;
        v = v * 10 + d;
    }
    *out = v;
    return 1;
}

/* Start of a virtual clock (interp.rs `virtual_clock_start`): a hash of the seed, no draw from the run's generator. */
// core: id=runtime.rt_queue.rt_sim_clock_start cost=O1 alloc=no syscalls=0 hot=none tune=runs once at start-up
static inline int64_t rt_sim_clock_start(uint64_t seed, int wall) {
    uint64_t z = seed + (wall ? 0x9E3779B97F4A7C15ull : 0xD1B54A32D192ED03ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    z ^= z >> 31;
    return wall ? (int64_t)(1700000000000ull + z % 300000000000ull) : (int64_t)(z % 1000000000ull);
}

/* Starts the seeded run: the generator at the seed, tick 0, the two clock starts, and the clock skew of main (the first draw, before
   its first line). Called once from rt_init_process. */
// core: id=runtime.rt_queue.rt_sim_init cost=O1 alloc=bounded syscalls=0 hot=none tune=runs once at start-up
static inline void rt_sim_init(uint64_t seed) {
    int i;
    rt_seeded = 1;
    /* A channel made before the seed was set follows the run (a program seeds in rt_init_process, before main makes any channel; only a
       unit test makes one first). Each carries its own `seeded` byte for the push and the receive (rt_task.h). */
    for (i = 0; i < rt_nchans; i++)
        if (rt_chans[i] != &rt_dead_chan) rt_chans[i]->seeded = 1;
    rt_sim_rng = seed;
    rt_sim_tick = 0;
    rt_sim_nskew = 0;
    rt_sim_wall0 = rt_sim_clock_start(seed, 1);
    rt_sim_mono0 = rt_sim_clock_start(seed, 0);
    rt_sim_skew_draw(0);
}

/* A freed channel's buffered ticks (see rt_ghost): the ghost of channel `c`, made as the channel is freed. Returns 1 + its index. */
// core: id=runtime.rt_queue.rt_sim_ghost_new cost=On alloc=bounded syscalls=0 hot=none tune=seeded runs only; copies the ticks of the freed channel's messages
static inline __attribute__((noinline, cold)) int rt_sim_ghost_new(const rt_chan* c) {
    rt_ghost* g;
    size_t i;
    if (rt_nghosts == rt_capghosts) {
        int nc = rt_capghosts ? rt_capghosts * 2 : 8;
        rt_ghost* ng = (rt_ghost*)realloc(rt_ghosts, sizeof(rt_ghost) * (size_t)nc);
        if (ng == NULL) rt_fail_s("out of memory");
        rt_ghosts = ng;
        rt_capghosts = nc;
    }
    g = &rt_ghosts[rt_nghosts];
    g->cap = c->count < 4 ? 4 : c->count * 2;
    g->tick = (uint64_t*)malloc(sizeof(uint64_t) * g->cap);
    if (g->tick == NULL) rt_fail_s("out of memory");
    g->head = 0;
    g->count = c->count;
    for (i = 0; i < c->count; i++) g->tick[i] = c->vis[(c->head + i) % c->bcap];
    return ++rt_nghosts;
}

// core: id=runtime.rt_queue.rt_sim_ghost_push cost=O1 alloc=bounded syscalls=0 hot=none tune=seeded runs only; amortized O(1): the ring doubles when full
static inline __attribute__((noinline, cold)) void rt_sim_ghost_push(int g1, uint64_t at) {
    rt_ghost* g;
    if (g1 <= 0) return;
    g = &rt_ghosts[g1 - 1];
    if (g->count == g->cap) {
        size_t i, nc = g->cap * 2;
        uint64_t* nt = (uint64_t*)malloc(sizeof(uint64_t) * nc);
        if (nt == NULL) rt_fail_s("out of memory");
        for (i = 0; i < g->count; i++) nt[i] = g->tick[(g->head + i) % g->cap];
        free(g->tick);
        g->tick = nt;
        g->cap = nc;
        g->head = 0;
    }
    g->tick[(g->head + g->count) % g->cap] = at;
    g->count++;
}

// core: id=runtime.rt_queue.rt_sim_ghost_pop cost=O1 alloc=no syscalls=0 hot=none tune=seeded runs only
static inline __attribute__((noinline, cold)) void rt_sim_ghost_pop(int g1) {
    rt_ghost* g;
    if (g1 <= 0) return;
    g = &rt_ghosts[g1 - 1];
    if (g->count == 0) return;
    g->head = (g->head + 1) % g->cap;
    g->count--;
}

/* The front message of channel slot c can be received now: there is one, and (in a seeded run) its tick has come. */
// core: id=runtime.rt_queue.rt_front_visible cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=one predicted branch more than the buffer test when not seeded
static inline int rt_front_visible(const rt_chan* c) {
    if (c->count == 0) return 0;
    return __builtin_expect(!c->seeded, 1) || c->vis[c->head] <= rt_sim_tick;
}

// core: id=runtime.rt_queue.rt_runnable cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_runnable(int i) {
    rt_task* t = rt_tasks[i];
    int k;
    if (rt_forced(i)) return 1;
    switch (t->status) {
        case ST_READY: return 1;
        case ST_WSEND: return (__builtin_expect(rt_seeded, 0) && rt_chans[t->wait_arg] == &rt_dead_chan) ? (rt_dead_tab != NULL && t->wait_arg >= 0 && t->wait_arg < rt_dead_cap && rt_dead_tab[t->wait_arg].policy >= 0 && rt_dead_tab[t->wait_arg].room > 0) : rt_has_room(t->wait_arg);
        case ST_WRECV: return rt_front_visible(rt_chans[t->wait_arg]);
        case ST_WJOIN: return rt_tasks[t->wait_arg]->status == ST_DONE;
        case ST_WRACE:
            for (k = 0; k < t->wait_n; k++)
                if (rt_tasks[t->wait_ids[k]]->status == ST_DONE) return 1;
            return 0;
        case ST_WALL:
            for (k = 0; k < t->wait_n; k++)
                if (rt_tasks[t->wait_ids[k]]->status != ST_DONE) return 0;
            return 1;
        case ST_WFD: return t->fd_ready;
        default: return 0;
    }
}

/* The ready queue (B4; interp.rs mirrors it): riverflow ids in the order they became runnable, each at most once. A
   spawn, a yield and every wake-up appends; dispatch takes the front. A riverflow blocked on a channel is on that
   channel's wait list (in the order it blocked) and is moved to the queue by the send or receive that can satisfy it;
   a finished riverflow wakes the riverflow waiting on it in a join or race (its waiter field, lane 134; a counted scan by number
   only after a second waiter); a
   cancel wakes its target; the poll(2) wait wakes descriptor waiters when the queue is empty. A woken riverflow
   retries its operation, so a wake-up that finds the condition gone just blocks again. */
static int* rt_q = NULL;
static int rt_qcap = 0;
static int rt_qhead = 0;
static int rt_qn = 0;
static int rt_njoin = 0;   /* riverflows blocked in a join, race or cancel-wait */

// core: id=runtime.rt_queue.rt_enqueue cost=O1 alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=amortized O(1): the ring doubles when full
static inline void rt_enqueue(int i) {
    rt_task* t = rt_tasks[i];
    if (t->queued || t->status == ST_DONE) return;
    if (rt_qn == rt_qcap) {
        int nc = rt_qcap ? rt_qcap * 2 : 64;
        int* nq = (int*)malloc(sizeof(int) * (size_t)nc);
        int k;
        if (nq == NULL) rt_fail_s("out of memory");
        for (k = 0; k < rt_qn; k++) nq[k] = rt_q[(rt_qhead + k) & (rt_qcap - 1)];
        free(rt_q);
        rt_q = nq;
        rt_qcap = nc;
        rt_qhead = 0;
    }
    rt_q[(rt_qhead + rt_qn) & (rt_qcap - 1)] = i;
    rt_qn++;
    t->queued = 1;
#ifdef RT_PROFILER
    if (__builtin_expect(rt_sm_timing != 0, 0)) rt_sample_enqueue(i);
#endif
}

// core: id=runtime.rt_queue.rt_wl_add cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_wl_add(rt_chan* c, int send, int me) {
    if (c == &rt_dead_chan && !send) { rt_fail_fatal = 1; rt_fail_s("receive on a freed channel: internal error"); }
    int* head = send ? &c->sw_head : &c->rw_head;
    int* tail = send ? &c->sw_tail : &c->rw_tail;
    rt_tasks[me]->wnext = -1;
    if (*tail < 0) *head = me;
    else rt_tasks[*tail]->wnext = me;
    *tail = me;
}

/* Moves the whole wait list to the queue, in blocking order. */
// core: id=runtime.rt_queue.rt_wl_wake cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_wl_wake(rt_chan* c, int send) {
    int i = send ? c->sw_head : c->rw_head;
    int st = send ? ST_WSEND : ST_WRECV;
    if (i < 0) return;
    if (send) c->sw_head = c->sw_tail = -1;
    else c->rw_head = c->rw_tail = -1;
    while (i >= 0) {
        rt_task* t = rt_tasks[i];
        int nx = t->wnext;
        t->wnext = -1;
        if (t->status == st && t->wait_arg == c->id) rt_enqueue(i);
        i = nx;
    }
}

/* Takes a riverflow off the wait list it is on (a cancelled one is woken without the event it waited for). */
// core: id=runtime.rt_queue.rt_wl_remove cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_wl_remove(int me) {
    rt_task* t = rt_tasks[me];
    rt_chan* c = rt_chans[t->wait_arg];
    int send = t->status == ST_WSEND;
    int* head = send ? &c->sw_head : &c->rw_head;
    int* tail = send ? &c->sw_tail : &c->rw_tail;
    int prev = -1;
    int i = *head;
    while (i >= 0 && i != me) {
        prev = i;
        i = rt_tasks[i]->wnext;
    }
    if (i < 0) return;
    if (prev < 0) *head = t->wnext;
    else rt_tasks[prev]->wnext = t->wnext;
    if (*tail == me) *tail = prev;
    t->wnext = -1;
}

/* Lane 470 (B-838, ruling 118.11): a sender that blocks again in the slice it was woken in, on the channel it was woken for, goes back
   to the HEAD of the sender list (rt_wl_add_front), not to the tail. The base woke every sender, they ran back to back, and the one that ran
   first and blocked again entered the emptied list before the ones that failed after it; the head is that place now that the others stay on
   the list. rt_woken_for is the channel (its slot) the running riverflow was woken for; the dispatch that started the slice records it
   with the number of that dispatch (rt_woken_disp, the value of rt_st_dispatches once the dispatch counted), so it is current only in that
   slice and no dispatch pays a store to clear it: rt_woken_now() is the channel or -1. */
static int rt_woken_for = -1;
static uint64_t rt_woken_disp = 0;

// core: id=runtime.rt_queue.rt_woken_now cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_woken_now(void) {
    return rt_woken_disp == rt_st_dispatches ? rt_woken_for : -1;
}

// core: id=runtime.rt_queue.rt_wl_add_front cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_wl_add_front(rt_chan* c, int send, int me) {
    int* head = send ? &c->sw_head : &c->rw_head;
    int* tail = send ? &c->sw_tail : &c->rw_tail;
    rt_tasks[me]->wnext = *head;
    if (*tail < 0) *tail = me;
    *head = me;
}

/* The seeded run's sender wake: every listed sender (its pick ignores the lists). Out of line so the wake-one frame stays small. */
// core: id=runtime.rt_queue.rt_wl_wake_seeded cost=On alloc=bounded syscalls=0 hot=none tune=seeded runs only
static inline __attribute__((noinline, cold)) void rt_wl_wake_seeded(rt_chan* c) {
    rt_wl_wake(c, 1);
}

/* Lane 470 (B-838): one freed slot wakes one sender, the one that has waited longest (the head of the list). Entries whose state changed
   are dropped and do not count as the wake. A woken sender is queued and still in ST_WSEND until it is dispatched: that state is its claim
   on one free slot of the channel (rt_claims_below counts the claims), and the others stay on the list in blocking order. A seeded run keeps
   wake-all: its pick ignores the lists (rt_sim_pick). Out of line, as lane 453's measured build had it: with the loop inlined into the pop gcc
   stopped inlining rt_chan_recv into the step functions (K3 +3.6 percent instructions). The receivers' wake stays wake-all (rt_wl_wake). */
// core: id=runtime.rt_queue.rt_wl_wake_one cost=On alloc=bounded syscalls=0 hot=none tune=O(1) unless stale entries sit at the head; one rt_enqueue
static inline __attribute__((noinline)) void rt_wl_wake_one(rt_chan* c) {
    if (__builtin_expect(rt_seeded, 0)) {
        rt_wl_wake_seeded(c);
        return;
    }
    while (c->sw_head >= 0) {
        int i = c->sw_head;
        rt_task* t = rt_tasks[i];
        c->sw_head = t->wnext;
        if (c->sw_head < 0) c->sw_tail = -1;
        t->wnext = -1;
        if (t->status == ST_WSEND && t->wait_arg == c->id) {
            rt_enqueue(i);
            return;
        }
    }
}

/* Lane 470 (B-838, D3): true when fewer than `room` senders woken for channel `ci` wait in the ready queue (each holds one free slot).
   The scan stops at `room` claims; it runs only when the channel has room and a sender waits, which is a path out of a woken sender. */
// core: id=runtime.rt_queue.rt_claims_below cost=On alloc=no syscalls=0 hot=none tune=stops at room claims; the ready queue is short on the paths that call it
static inline int rt_claims_below(int ci, int64_t room) {
    int k;
    int64_t n = 0;
    for (k = 0; k < rt_qn; k++) {
        rt_task* x = rt_tasks[rt_q[(rt_qhead + k) & (rt_qcap - 1)]];
        if (x->status == ST_WSEND && x->wait_arg == ci && ++n >= room) return 0;
    }
    return 1;
}

/* Lane 470 (B-838, D3): a sender that leaves without sending hands its slot on. The invariant is: while senders wait on a channel,
   its free room is not above the claims of the woken senders that have not run. This restores it: when the room exceeds the claims,
   the head of the list is woken. It is idempotent, so every way out calls it once and a path that is reached twice (a double cancel,
   an abandon after a send) wakes nobody the second time. A freed channel has no list (rt_reclaim_chans wakes its senders). */
// core: id=runtime.rt_queue.rt_slot_hand_on cost=On alloc=bounded syscalls=0 hot=none tune=one room test; one rt_wl_wake_one when a slot is unclaimed
static inline __attribute__((noinline)) void rt_slot_hand_on(int ci) {
    rt_chan* c = rt_chans[ci];
    int64_t room;
    if (c == &rt_dead_chan || c->sw_head < 0 || rt_seeded) return;
    room = c->cap - (int64_t)c->count;
    if (room > 0 && rt_claims_below(ci, room)) rt_wl_wake_one(c);
}

/* Lane 134: the riverflow `me` (slot) now waits in a join, race or cancel-wait on each of the n target slots ids[k] (for a
   join pass &arg, 1): each target records it as its waiter (slot and number), so its finish wakes it without a scan. By
   R-SCP-1 only the riverflow holding a handle joins it (a handle never leaves the function that spawned it) and a race's
   branches belong to the racer, so a target has one waiter. A target that already has a different live waiter in a wait
   (a case the rules should not reach) sets rt_jscan: rt_wake_done then scans, by riverflow number, from then on. */
// core: id=runtime.rt_queue.rt_jw_add cost=On alloc=no syscalls=0 hot=none tune=one store per target; a target that already has another live waiter sets rt_jscan
static inline void rt_jw_add(int me, const int* ids, int n) {
    int k;
    for (k = 0; k < n; k++) {
        rt_task* x = rt_tasks[ids[k]];
        if (x == &rt_dead_task) continue;
        if (x->jw >= 0 && x->jw != me) {
            rt_task* w = rt_tasks[x->jw];
            if (w->num == x->jwn && (w->status == ST_WJOIN || w->status == ST_WRACE || w->status == ST_WALL)) rt_jscan = 1;
        }
        x->jw = me;
        x->jwn = rt_tasks[me]->num;
    }
}

/* A riverflow number with its slot: what the ordered scan and the exit sort order by (the interpreter's id order). */
typedef struct rt_numslot { int64_t num; int slot; } rt_numslot;

// core: id=runtime.rt_queue.rt_cmp_numslot cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_cmp_numslot(const void* a, const void* b) {
    int64_t x = ((const rt_numslot*)a)->num, y = ((const rt_numslot*)b)->num;
    return x < y ? -1 : (x > y ? 1 : 0);
}

/* A finished riverflow (slot id, its record still live): the waiter registered on it (rt_jw_add) is woken if it can run now.
   Called by rt_finish before the record is reclaimed. After a second waiter (rt_jscan) every join, race and cancel-wait is
   examined and the runnable ones are queued by riverflow number (a counted fallback; plain malloc, so the stats do not move). */
// core: id=runtime.rt_queue.rt_wake_done cost=O1 alloc=bounded syscalls=0 hot=none tune=reads the waiter field (rt_jw_add); the ordered scan runs only after a riverflow got a second live waiter (rt_jscan)
static inline void rt_wake_done(int id) {
    rt_task* t = rt_tasks[id];
    if (rt_njoin == 0) return;
    if (rt_jscan) {
        int i, n = 0;
        rt_numslot* a;
        rt_st_scan_fallbacks++;
        a = (rt_numslot*)malloc(sizeof(rt_numslot) * (size_t)(rt_ntasks > 0 ? rt_ntasks : 1));
        if (a == NULL) rt_fail_s("out of memory");
        for (i = 0; i < rt_ntasks; i++) {
            int st = rt_tasks[i]->status;
            if ((st == ST_WJOIN || st == ST_WRACE || st == ST_WALL) && !rt_tasks[i]->queued && rt_runnable(i)) {
                a[n].num = rt_tasks[i]->num;
                a[n].slot = i;
                n++;
            }
        }
        qsort(a, (size_t)n, sizeof *a, rt_cmp_numslot);
        for (i = 0; i < n; i++) rt_enqueue(a[i].slot);
        free(a);
        return;
    }
    if (t->jw >= 0) {
        int w = t->jw;
        t->jw = -1;
        if (rt_tasks[w]->num == t->jwn) {
            int st = rt_tasks[w]->status;
            if ((st == ST_WJOIN || st == ST_WRACE || st == ST_WALL) && rt_runnable(w)) rt_enqueue(w);
        }
    }
}

static inline void rt_fd_close(int fd);
static inline void rt_wfd_detach(int h);

/* A riverflow was cancelled: if it is blocked it must run to unwind. A connect that was waiting (ST_WFD with a pending
   descriptor) closes that descriptor now: nobody else owns it, and rt_fd_close also drops it from the reactor
   (lane 135 N1). The descriptor is not a handle yet (lane 487), so it is closed by number. */
// core: id=runtime.rt_queue.rt_wake_cancelled cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_wake_cancelled(int h) {
    rt_task* t = rt_tasks[h];
    int wsend = t->status == ST_WSEND;
    int woken = wsend && t->queued; /* lane 470: queued in ST_WSEND = woken by a receive, off the list, holding a claim on a free slot */
    int arg = t->wait_arg;
    if (t->status == ST_READY || t->status == ST_DONE || t->unwinding) return;
    if (!woken && (t->status == ST_WSEND || t->status == ST_WRECV)) rt_wl_remove(h);
    if (t->status == ST_WFD) {
        rt_wfd_detach(h);
        if (t->pend_plus1 > 0) {
            rt_fd_close((int)(t->pend_plus1 - 1));
            t->pend_plus1 = 0;
        }
        t->fd_ready = 0;
        t->status = ST_READY;
    }
    rt_enqueue(h);
    if (wsend) {
        /* lane 470 (B-838): the sender is READY from here (it was waiting in ST_WSEND; a second cancel returns above), so a woken one no
           longer holds a claim: it will unwind without sending and the slot goes on, once */
        t->status = ST_READY;
        if (woken) rt_slot_hand_on(arg);
    }
}

