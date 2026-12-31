// area: sched: channels and the logical clock
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
// core: id=runtime.rt_chan.rt_now cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_now(void) {
    if (__builtin_expect(rt_seeded, 0)) {
        /* Lane 077: the tick plus the skew of the calling riverflow, never below 0 (interp.rs `now`). */
        int64_t num = rt_tasks[rt_cur]->num;
        int64_t v = (int64_t)rt_sim_tick + (num >= 0 && num < rt_sim_nskew ? rt_sim_skew[num] : 0);
        return v < 0 ? 0 : v;
    }
    return (int64_t)rt_step;
}

/* Lane 078 (DECISIONS 103.76 AD1, AD3): the two real clocks, distinct from rt_now (the scheduler step count). wall_clock_ms is
   milliseconds since the Unix epoch; monotonic_ms never decreases and counts from an arbitrary start (the host's CLOCK_MONOTONIC).
   Lane 077: a seeded run reads a virtual time instead, the start the seed gives (rt_sim_clock_start, as the interpreter) plus one
   millisecond per tick; the skew of a riverflow does not move them. */
// core: id=runtime.rt_chan.rt_wall_clock_ms cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_wall_clock_ms(void) {
    if (__builtin_expect(rt_seeded, 0)) return rt_sim_wall0 + (int64_t)rt_sim_tick;
    return rt_os_wall_ms();
}
// core: id=runtime.rt_chan.rt_monotonic_ms cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_monotonic_ms(void) {
    if (__builtin_expect(rt_seeded, 0)) return rt_sim_mono0 + (int64_t)rt_sim_tick;
    return (int64_t)(rt_os_clock_ns() / 1000000ull);
}
// core: id=runtime.rt_chan.rt_dl_clock_ns cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_dl_clock_ns(void) {
#ifdef RT_DL_VIRTUAL_CLOCK
    return rt_dl_clock_ns_impl();
#else
    return rt_dl_virt_clock != NULL ? rt_dl_virt_clock() : rt_os_clock_ns();
#endif
}
// core: id=runtime.rt_chan.rt_dl_has_virtual_clock cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_dl_has_virtual_clock(void) {
#ifdef RT_DL_VIRTUAL_CLOCK
    return 1;
#else
    return rt_dl_virt_clock != NULL;
#endif
}

/* Lane 077: a message is accepted on the channel with creation number `cnum` (a send that queues it, the new value of a DropOldest
   send, or a send into a freed channel's free room): the seeded model draws its delay, 0 to 2 ticks (max_delay 2; loss is not ported),
   and says so when it is above 0. Returns the tick the message becomes visible at (interp.rs `push_msg`). */
// core: id=runtime.rt_chan.rt_sim_stamp cost=O1 alloc=bounded syscalls=0 hot=none tune=seeded runs only; one draw per accepted send
static inline __attribute__((noinline, cold)) uint64_t rt_sim_stamp(int64_t cnum) {
    uint64_t k = rt_sim_below(3);
    if (k > 0) {
        if (rt_tracing()) {
            rt_buf m;
            memset(&m, 0, sizeof m);
            rt_b_str(&m, "fault: ");
            rt_rf(&m, rt_cur);
            rt_b_str(&m, "message to channel ");
            rt_b_int(&m, cnum);
            rt_b_str(&m, " delayed ");
            rt_b_int(&m, (int64_t)k);
            rt_b_str(&m, " tick(s)");
            rt_logbuf(&m);
        } else rt_untraced();
    }
    return rt_sim_tick + k;
}

// core: id=runtime.rt_chan.rt_sel_link cost=O1 alloc=no syscalls=0 hot=none tune=O(1) doubly-linked append with zero allocations
static inline void rt_sel_link(rt_sel_list* list, rt_sel_node* node, int tid, int arm_idx) {
    node->task_id = (int32_t)tid;
    node->arm_idx = (int32_t)arm_idx;
    node->list = list;
    node->next = NULL;
    node->prev = list->tail;
    if (list->tail != NULL) list->tail->next = node;
    else list->head = node;
    list->tail = node;
}

// core: id=runtime.rt_chan.rt_sel_link_chan cost=O1 alloc=no syscalls=0 hot=none tune=links select node on channel and marks sw_head == -2 when sel_sw becomes non-empty
static inline void rt_sel_link_chan(rt_chan* c, int send, rt_sel_node* node, int tid, int arm_idx) {
    rt_sel_link(send ? &c->sel_sw : &c->sel_rw, node, tid, arm_idx);
    if (send && c->sw_head == -1) c->sw_head = -2;
}

// core: id=runtime.rt_chan.rt_sel_wake_list cost=On alloc=no syscalls=0 hot=none tune=guarded by __builtin_expect(head != NULL, 0); out of line to preserve 1-chan K3 fast path
static inline __attribute__((noinline, cold)) void rt_sel_wake_list(rt_sel_list* list, int wake_all) {
    rt_sel_node* n = list->head;
    while (n != NULL) {
        rt_sel_node* nx = n->next;
        if (rt_sel_try_claim_raw((int)n->task_id, (int)n->arm_idx)) {
            if (!wake_all) return;
        } else if (n->list == list) {
            if (n->prev != NULL) n->prev->next = n->next;
            else list->head = n->next;
            if (n->next != NULL) n->next->prev = n->prev;
            else list->tail = n->prev;
            n->prev = NULL;
            n->next = NULL;
            n->list = NULL;
        }
        n = nx;
    }
}

static uint64_t rt_sel_rng = 0x9E3779B97F4A7C15ull;

// core: id=runtime.rt_chan.rt_sel_pick_ready cost=O1 alloc=no syscalls=0 hot=none tune=0 RNG draws when k == 1; 1 rt_sim_below(k) when seeded; xorshift64* otherwise
static inline int rt_sel_pick_ready(uint64_t mask) {
    if ((mask & (mask - 1)) == 0) return __builtin_ctzll(mask);
    {
        int k = __builtin_popcountll(mask);
        uint64_t pick;
        int idx = 0;
        if (__builtin_expect(rt_seeded, 0)) {
            pick = rt_sim_below((uint64_t)k);
        } else {
            uint64_t x = rt_sel_rng;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            rt_sel_rng = x;
            pick = (x * 0x2545F4914F6CDD1Dull) % (uint64_t)k;
        }
        while (mask != 0) {
            int bit = __builtin_ctzll(mask);
            if ((uint64_t)idx == pick) return bit;
            idx++;
            mask &= mask - 1;
        }
        return 0;
    }
}

/* Lane 134: the channel's creation number (c->num, what traces and `<channel N>` print: the interpreter's channel index) is
   separate from its slot in rt_chans (c->id), which a sealed channel's successor may take (rt_reclaim_chans). */
// core: id=runtime.rt_chan.rt_chan_new cost=alloc alloc=yes syscalls=0 hot=none tune=takes the oldest free slot of a sealed channel, else a new one (the table and its free list double together)
static inline int rt_chan_new(int64_t cap, int pol, size_t esz, int local, void (*drop)(void*)) {
    rt_chan* c;
    int s;
    /* Lane 492: bit 2 of the compiler's flag says the creation site may be counted (cgen.rs `chan_counted`); bits 0 and 1 are `local`. */
    int cnt = (local & 4) != 0;
    local &= 3;
    if (cap < 1) rt_fail_s("channel capacity must be at least 1");
    c = (rt_chan*)rt_alloc(sizeof(rt_chan));
    c->cap = cap;
    c->policy = pol;
    c->seeded = rt_seeded;
    c->esz = esz;
    c->sw_head = c->sw_tail = c->rw_head = c->rw_tail = -1;
    c->sel_rw.head = c->sel_rw.tail = NULL;
    c->sel_sw.head = c->sel_sw.tail = NULL;
    c->local = (unsigned char)local;
    /* A channel on its creator's list (local, made by another riverflow than main) is freed when that riverflow finishes, as before; the others
       that the compiler says are counted are freed when their last hold goes. */
    c->counted = (unsigned char)(cnt && !(local && rt_cur != 0));
    c->num = rt_nchanmade++;
    c->drop = drop;
    if (rt_cfh >= 0) {
        s = rt_cfh;
        rt_cfh = rt_cfree[s];
        if (rt_cfh < 0) rt_cft = -1;
    } else {
        if (rt_nchans == rt_capchans) {
            int nc = rt_capchans ? rt_capchans * 2 : 8;
            rt_chan** nch = (rt_chan**)rt_alloc(sizeof(rt_chan*) * (size_t)nc);
            int* nf = (int*)rt_alloc(sizeof(int) * (size_t)nc);
            if (rt_nchans > 0) {
                memcpy(nch, rt_chans, sizeof(rt_chan*) * (size_t)rt_nchans);
                memcpy(nf, rt_cfree, sizeof(int) * (size_t)rt_nchans);
            }
            if (rt_chans != NULL) rt_free_block(rt_chans);
            if (rt_cfree != NULL) rt_free_block(rt_cfree);
            rt_chans = nch;
            rt_cfree = nf;
            rt_capchans = nc;
        }
        s = rt_nchans++;
        rt_cfree[s] = -1;
    }
    c->id = s;
    if (local && rt_cur != 0) {
        c->onext = rt_tasks[rt_cur]->chans;
        rt_tasks[rt_cur]->chans = c;
    }
    rt_chans[s] = c;
    return s;
}

/* Lane 492 (B-473 first slice, DECISIONS 117.492 D3): the free of a counted channel, when its last hold has gone: the buffered messages are
   dropped first-in first-out (decision 21.7), the ring, the ticks of a seeded run and the record are freed, the slot gets the dead sentinel and
   goes on the free list (never under RT_NO_CHAN_REUSE), and the free is counted in `chans_freed`. No tombstone: nobody can name the channel. A
   channel that a riverflow still waits on, or (seeded run) one with a message the interpreter still holds, is kept as it was (counted 0:
   never freed, as before the lane). */
// core: id=runtime.rt_chan.rt_chan_free_counted cost=On alloc=no syscalls=0 hot=none tune=out of line (cold): runs once per counted channel, at the release of its last hold; the cost is the buffered messages it drops
static inline __attribute__((noinline, cold)) void rt_chan_free_counted(int ci) {
    rt_chan* c = rt_chans[ci];
    size_t i;
    if (c->rw_head >= 0 || c->sw_head >= 0 || c->sel_rw.head != NULL || c->sel_sw.head != NULL || (c->seeded && c->count > 0)) {
        c->counted = 0;
        return;
    }
    if (c->drop != NULL)
        for (i = 0; i < c->count; i++) c->drop(c->buf + ((c->head + i) % c->bcap) * c->esz);
    rt_st_chans_freed++;
    rt_chans[ci] = &rt_dead_chan;
    if (c->buf != NULL) rt_free_block(c->buf);
    if (c->vis != NULL) rt_free_block(c->vis);
    rt_free_block(c);
#ifndef RT_NO_CHAN_REUSE
    rt_cfree[ci] = -1;
    if (rt_cft < 0) rt_cfh = ci;
    else rt_cfree[rt_cft] = ci;
    rt_cft = ci;
#endif
}

/* One more hold of the channel in slot `ci` (a `let` binding of it); nothing for a channel that is not counted. */
// core: id=runtime.rt_chan.rt_chan_hold cost=O1 alloc=no syscalls=0 hot=none tune=one load of the record, one test of counted, one increment
static inline void rt_chan_hold(int ci) {
    rt_chan* c = rt_chans[ci];
    if (c->counted) c->holds++;
}

/* One hold less; the channel is freed when the count reaches 0. */
// core: id=runtime.rt_chan.rt_chan_release cost=On alloc=no syscalls=0 hot=none tune=one load, one test of counted, one decrement and test (O1 unless it is the last hold); the free is out of line and drops the buffered messages
static inline void rt_chan_release(int ci) {
    rt_chan* c = rt_chans[ci];
    if (c->counted && --c->holds == 0) rt_chan_free_counted(ci);
}

/* The spawn of a riverflow names a channel as an argument: the new riverflow holds it from the spawn until it finishes (`h` is the handle
   rt_spawn returned; nothing runs between the two calls). A channel that is not counted is not recorded. */
// core: id=runtime.rt_chan.rt_task_hold cost=On alloc=bounded syscalls=0 hot=none tune=the first two counted channel arguments of a spawn sit in the task record; a third and later ones grow a small block by one (copied); none for a channel that is not counted
static inline void rt_task_hold(int64_t h, int ci) {
    rt_chan* c = rt_chans[ci];
    rt_task* t;
    if (!c->counted) return;
    t = rt_th(h);
    c->holds++;
    if (t->nheld < 2) {
        t->held[t->nheld++] = ci;
    } else {
        int n = t->nheld - 2;
        int* nh = (int*)rt_alloc(sizeof(int) * (size_t)(n + 1));
        if (n > 0) memcpy(nh, t->heldx, sizeof(int) * (size_t)n);
        if (t->heldx != NULL) rt_free_block(t->heldx);
        nh[n] = ci;
        t->heldx = nh;
        t->nheld++;
    }
}

/* A riverflow has finished (rt_finish), or was cancelled and has unwound: the channels it held as spawn arguments are released. */
// core: id=runtime.rt_chan.rt_release_held cost=On alloc=no syscalls=0 hot=none tune=one release per spawn argument that named a counted channel
static inline void rt_release_held(rt_task* t) {
    int i;
    int* x = t->heldx;
    int n = t->nheld;
    int first[2];
    first[0] = t->held[0];
    first[1] = t->held[1];
    t->heldx = NULL;
    t->nheld = 0;
    for (i = 0; i < n; i++) rt_chan_release(i < 2 ? first[i] : x[i - 2]);
    if (x != NULL) rt_free_block(x);
}

/* Lane 077: the push of a seeded run. The delay draw and its line come before the message is queued, and the tick the message becomes
   visible at is kept in step with the buffer (the same ring, grown with it). Out of line (noinline, cold): the seeded code inside
   rt_chan_push made gcc 16 -O2 stop inlining the unseeded push into rt_chan_send and rt_chan_send into its callers (train T33, B-1262:
   ch_forward_add +11.0, sem_new +9.7 percent instructions), so the unseeded push is the text it was before lane 077 plus one test, on the
   channel's own `seeded` byte (two instructions: a compare of memory with 0 and a jump). always_inline keeps it in rt_chan_send. */
// core: id=runtime.rt_chan.rt_chan_push_seeded cost=O1 alloc=bounded syscalls=0 hot=none tune=seeded runs only; one draw per push, the tick ring doubles with the buffer
static inline __attribute__((noinline, cold)) void rt_chan_push_seeded(rt_chan* c, const void* v) {
    uint64_t at = rt_sim_stamp(c->num);
    if (c->count == c->bcap) {
        size_t nc = c->bcap == 0 ? 4 : c->bcap * 2;
        unsigned char* nb;
        uint64_t* nv;
        size_t i;
        if ((int64_t)nc > c->cap) nc = (size_t)c->cap;
        nb = (unsigned char*)rt_alloc(nc * c->esz);
        for (i = 0; i < c->count; i++)
            memcpy(nb + i * c->esz, c->buf + ((c->head + i) % c->bcap) * c->esz, c->esz);
        if (c->buf != NULL) rt_free_block(c->buf);
        nv = (uint64_t*)rt_alloc(nc * sizeof(uint64_t));
        for (i = 0; i < c->count; i++) nv[i] = c->vis[(c->head + i) % c->bcap];
        if (c->vis != NULL) rt_free_block(c->vis);
        c->vis = nv;
        c->buf = nb;
        c->bcap = nc;
        c->head = 0;
    }
    c->vis[(c->head + c->count) % c->bcap] = at;
    memcpy(c->buf + ((c->head + c->count) % c->bcap) * c->esz, v, c->esz);
    c->count++;
    if (__builtin_expect(c->sel_rw.head != NULL, 0)) rt_sel_wake_list(&c->sel_rw, 0);
    rt_wl_wake(c, 0);
}

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Warray-bounds"
#pragma GCC diagnostic ignored "-Wstringop-overflow"
#pragma GCC diagnostic ignored "-Wstringop-overread"
/* Lane 453 (B-874): an element is copied by a constant-size move for the sizes most channels carry (8, 16 and 24 bytes: an Int, a pair, a
   small record); any other size goes through memcpy with the run-time size, as before. A compare on c->esz replaces a library call per
   send and per receive (K3: 40,003 memcpy calls at the small scale). The tests are in this order (8, above 24, 16, 24) so that the
   common small channel pays one compare and a large element (the broker's 48 and 72 bytes) two; a switch on 8, 16, 24 made K3 gain
   5.8 instead of 7.5 percent and the broker's Produce row pay three compares. c->esz stays the allocation size of the ring. The
   pragmas keep -Warray-bounds and the string warnings quiet in the branches for sizes that a caller's object (a local Int) is too small
   for: they are dead code for that channel, but gcc cannot prove it. */
// core: id=runtime.rt_chan.rt_chan_copy cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=a constant-size move for esz 8, 16 and 24, memcpy(esz) otherwise
static inline __attribute__((always_inline)) void rt_chan_copy(void* dst, const void* src, size_t esz) {
    if (esz == 8) memcpy(dst, src, 8);
    else if (esz > 24) memcpy(dst, src, esz);
    else if (esz == 16) memcpy(dst, src, 16);
    else if (esz == 24) memcpy(dst, src, 24);
    else memcpy(dst, src, esz);
}
#pragma GCC diagnostic pop

/* Append to a channel buffer. The caller has checked there is room. */
// core: id=runtime.rt_chan.rt_chan_push cost=O1 alloc=bounded syscalls=0 hot=none tune=amortized O(1): the ring doubles up to the channel capacity
static inline __attribute__((always_inline)) void rt_chan_push(rt_chan* c, const void* v) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_CHAN);
#endif
    if (__builtin_expect(c->seeded, 0)) { rt_chan_push_seeded(c, v); return; } /* lane 077: the one test the unseeded push pays */
    if (c->count == c->bcap) {
        size_t nc = c->bcap == 0 ? 4 : c->bcap * 2;
        unsigned char* nb;
        size_t i;
        if ((int64_t)nc > c->cap) nc = (size_t)c->cap;
        nb = (unsigned char*)rt_alloc(nc * c->esz);
        for (i = 0; i < c->count; i++)
            memcpy(nb + i * c->esz, c->buf + ((c->head + i) % c->bcap) * c->esz, c->esz);
        if (c->buf != NULL) rt_free_block(c->buf);
        c->buf = nb;
        c->bcap = nc;
        c->head = 0;
    }
    rt_chan_copy(c->buf + ((c->head + c->count) % c->bcap) * c->esz, v, c->esz);
    c->count++;
    if (__builtin_expect(c->sel_rw.head != NULL, 0)) rt_sel_wake_list(&c->sel_rw, 0);
    rt_wl_wake(c, 0);
}

// core: id=runtime.rt_chan.rt_chan_pop_wake cost=On alloc=bounded syscalls=0 hot=none tune=out of line (cold): wakes blocked or select senders after a pop
static inline __attribute__((noinline, cold)) void rt_chan_pop_wake(rt_chan* c) {
    if (c->sw_head >= 0) rt_wl_wake_one(c);
    if (c->sel_sw.head != NULL) {
        rt_sel_wake_list(&c->sel_sw, 0);
        if (c->sw_head < 0) c->sw_head = (c->sel_sw.head != NULL) ? -2 : -1;
    } else if (c->sw_head < 0) {
        c->sw_head = -1;
    }
}

// core: id=runtime.rt_chan.rt_chan_pop cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_chan_pop(rt_chan* c, void* out) {
    if (out != NULL) rt_chan_copy(out, c->buf + c->head * c->esz, c->esz);
    c->head = (c->head + 1) % c->bcap;
    c->count--;
    if (__builtin_expect(c->sw_head != -1, 0)) rt_chan_pop_wake(c);
}

/* Lane 396 (B-1062, L2): the trace line of a full channel is built out of line, so a send pays only the test of rt_tracing() for it. */
enum { RT_FULL_NEW, RT_FULL_OLD, RT_FULL_ERR };
__attribute__((noinline, cold)) static void rt_trace_full(int what, int64_t num) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, what == RT_FULL_NEW ? "drops the new value on full channel " : what == RT_FULL_OLD ? "drops the oldest value on full channel " : "gets Err(Full) from full channel ");
    rt_b_int(&m, num);
    rt_logbuf(&m);
}

/* A send to a freed channel (rt_reclaim_chans): the channel acts as one nobody receives on, as in the interpreter. */
// core: id=runtime.rt_chan.rt_send_dead cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline int rt_send_dead(int ci, void* v) {
    rt_dead_info* d = &rt_dead_tab[ci];
    if (d->policy < 0) { rt_fail_fatal = 1; rt_fail_s("send on a freed channel: internal error"); } /* a sealed channel (lane 134): no sender can exist */
    if (d->room > 0) {
        d->room--;
        /* Lane 077: the interpreter never frees a channel, so this send is an accepted one there: it draws its delay. */
        if (__builtin_expect(rt_seeded, 0)) rt_sim_ghost_push(d->ghost1, rt_sim_stamp(d->num));
        if (d->drop != NULL) d->drop(v);
        return 0;
    }
    switch (d->policy) {
        case POL_BLOCK:
            rt_suspend_on(rt_cur, ST_WSEND, ci, NULL, 0);
            return 1;
        case POL_DROPNEWEST:
        case POL_DROPOLDEST:
            if (__builtin_expect(rt_seeded, 0) && d->policy == POL_DROPOLDEST) { /* the interpreter pops the front and pushes: a draw */
                rt_sim_ghost_pop(d->ghost1);
                rt_sim_ghost_push(d->ghost1, rt_sim_stamp(d->num));
            }
            if (rt_tracing()) rt_trace_full(d->policy == POL_DROPNEWEST ? RT_FULL_NEW : RT_FULL_OLD, d->num);
            else rt_untraced();
            if (d->drop != NULL) d->drop(v);
            return 0;
        default:
            if (rt_tracing()) rt_trace_full(RT_FULL_ERR, d->num);
            else rt_untraced();
            if (d->drop != NULL) d->drop(v);
            return 2;
    }
}

/* 0: queued (or dropped by policy), 1: blocked (the riverflow has suspended), 2: Err(Full).
   Lane 537 (B-1292): a send that does not suspend leaves nothing behind. The runtime frees, through the channel's drop helper (when it is not
   NULL, as rt_send_dead does for a freed channel), what it does not keep: the value a full Fail channel refuses (2), the new value a full
   DropNewest channel drops (0), the oldest value a full DropOldest channel pushes out (0). A blocked send (1) keeps its value with the frame. */
// core: id=runtime.rt_chan.rt_chan_send cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=O(1) ring push and wait-list wake; a full channel under Block suspends through rt_suspend_on
static inline int rt_chan_send(int ci, const void* v) {
    rt_chan* c = rt_chans[ci];
    if (c == &rt_dead_chan) return rt_send_dead(ci, (void*)v);
    if (rt_has_room(ci)) {
        rt_chan_push(c, v);
        return 0;
    }
    switch (c->policy) {
        case POL_BLOCK:
            rt_suspend_on(rt_cur, ST_WSEND, ci, NULL, 0);
            return 1;
        case POL_DROPNEWEST:
            if (rt_tracing()) rt_trace_full(RT_FULL_NEW, c->num);
            else rt_untraced();
            if (c->drop != NULL) c->drop((void*)v);
            return 0;
        case POL_DROPOLDEST:
            if (c->drop != NULL) c->drop(c->buf + c->head * c->esz); /* the oldest value, in its slot, before the pop moves head */
            rt_chan_pop(c, NULL);
            rt_chan_push(c, v);
            if (rt_tracing()) rt_trace_full(RT_FULL_OLD, c->num);
            else rt_untraced();
            return 0;
        default:
            if (rt_tracing()) rt_trace_full(RT_FULL_ERR, c->num);
            else rt_untraced();
            if (c->drop != NULL) c->drop((void*)v);
            return 2;
    }
}

/* Lane 135 N3: 1 when a message was taken into *out, 0 when the channel is empty. Never suspends. */
// core: id=runtime.rt_chan.rt_chan_try_recv cost=On alloc=bounded syscalls=0 hot=none tune=O(1) ring pop and wait-list wake; an empty channel returns 0 at once
static inline int rt_chan_try_recv(int ci, void* out) {
    rt_chan* c = rt_chans[ci];
    if (c == &rt_dead_chan) { rt_fail_fatal = 1; rt_fail_s("receive on a freed channel: internal error"); }
    if (rt_front_visible(c)) {
        rt_chan_pop(c, out);
        return 1;
    }
    return 0;
}

/* 0: received, 1: blocked (the riverflow has suspended). */
// core: id=runtime.rt_chan.rt_chan_recv cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=O(1) ring pop and wait-list wake; an empty channel suspends through rt_suspend_on
static inline int rt_chan_recv(int ci, void* out) {
    rt_chan* c = rt_chans[ci];
    /* The compiler proved nobody receives after the creator finished: a receive here is a wrong proof, and loud. */
    if (c == &rt_dead_chan) { rt_fail_fatal = 1; rt_fail_s("receive on a freed channel: internal error"); }
    if (rt_front_visible(c)) {
        rt_chan_pop(c, out);
        return 0;
    }
    rt_suspend_on(rt_cur, ST_WRECV, ci, NULL, 0);
    return 1;
}

