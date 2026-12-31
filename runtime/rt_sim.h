// area: sim: pending and durable message lists, simulated disk
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
// core: id=runtime.rt_sim.rt_vec_push cost=O1 alloc=bounded syscalls=0 hot=none tune=amortized O(1): doubles when full
static inline void rt_vec_push(rt_str** arr, size_t* n, size_t* cap, rt_str s) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_TEXT);
#endif
    if (*n == *cap) {
        size_t nc = *cap ? *cap * 2 : 8;
        rt_str* na = (rt_str*)rt_alloc(sizeof(rt_str) * nc);
        if (*n > 0) memcpy(na, *arr, sizeof(rt_str) * *n);
        if (*arr != NULL) rt_free_block(*arr);
        *arr = na;
        *cap = nc;
    }
    (*arr)[(*n)++] = s;
}

/* Lane 077: the simulated disk draws from the interpreter's generator (a tick per operation, a crash point, the fate of each unsynced
   write) and the C runtime has none of that, so a seeded run that reaches it stops rather than run with a different draw sequence. */
// core: id=runtime.rt_sim.rt_disk_refuse cost=O1 alloc=no syscalls=0 hot=none tune=seeded runs only
static inline void rt_disk_refuse(void) {
    rt_fail_fatal = 1;
    rt_fail_s("disk simulation is interpreter only: a seeded compiled program (CAIMAN_SEED) cannot call disk_write or disk_sync");
}

// core: id=runtime.rt_sim.rt_disk_write cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_disk_write(void) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_TEXT);
#endif
    rt_buf m;
    rt_str s;
    char* p;
    if (__builtin_expect(rt_seeded, 0)) rt_disk_refuse();
    memset(&m, 0, sizeof m);
    if (rt_tracing()) {
        rt_rf(&m, rt_cur);
        rt_b_str(&m, "writes ");
        rt_b_bytes(&m, rt_sb.p, rt_sb.n);
        rt_b_str(&m, " to disk (unsynced)");
        rt_logbuf(&m);
    } else rt_untraced();
    p = (char*)rt_alloc(rt_sb.n > 0 ? rt_sb.n : 1);
    if (rt_sb.n > 0) memcpy(p, rt_sb.p, rt_sb.n);
    s.p = p;
    s.n = rt_sb.n;
    s.h = NULL;
    rt_vec_push(&rt_pend, &rt_npend, &rt_cappend, s);
}

// core: id=runtime.rt_sim.rt_disk_sync cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_disk_sync(void) {
    size_t i;
    rt_buf m;
    if (__builtin_expect(rt_seeded, 0)) rt_disk_refuse();
    memset(&m, 0, sizeof m);
    for (i = 0; i < rt_npend; i++) rt_vec_push(&rt_dur, &rt_ndur, &rt_capdur, rt_pend[i]);
    rt_npend = 0;
    if (rt_tracing()) {
        rt_rf(&m, rt_cur);
        rt_b_str(&m, "syncs the disk: durable [");
        for (i = 0; i < rt_ndur; i++) {
            if (i > 0) rt_b_str(&m, ", ");
            rt_b_bytes(&m, rt_dur[i].p, rt_dur[i].n);
        }
        rt_b_str(&m, "]");
        rt_logbuf(&m);
    } else rt_untraced();
}

/* B-2395: deterministic virtual signal schedule for --seed / CAIMAN_SEED runs. One global per line. */
static int rt_sim_sig_active[8];
static int rt_sim_sig_val[8];
static uint64_t rt_sim_sig_tick[8];

static inline void rt_drain_fire_sig(int sig);

// core: id=runtime.rt_sim.rt_sim_drain_reset cost=O1 alloc=no syscalls=0 hot=none tune=clears pending seeded drain signals
static inline void rt_sim_drain_reset(void) {
    int k;
    for (k = 0; k < 8; k++) rt_sim_sig_active[k] = 0;
}

// core: id=runtime.rt_sim.rt_sim_schedule_signal cost=O1 alloc=no syscalls=0 hot=none tune=schedules deterministic drain signal at virtual tick (no-op when unseeded)
static inline void rt_sim_schedule_signal(int sig, int64_t at_tick) {
    int k;
    uint64_t t;
    if (!rt_seeded) return;
    t = at_tick < 0 ? 0 : (uint64_t)at_tick;
    for (k = 0; k < 8; k++) {
        if (!rt_sim_sig_active[k]) {
            rt_sim_sig_active[k] = 1;
            rt_sim_sig_val[k] = sig;
            rt_sim_sig_tick[k] = t;
            return;
        }
    }
}

// core: id=runtime.rt_sim.rt_sim_drain_next_tick cost=O1 alloc=no syscalls=0 hot=none tune=finds earliest scheduled virtual signal strictly after now_tick
static inline int rt_sim_drain_next_tick(uint64_t now_tick, uint64_t* out_tick) {
    int k, found = 0;
    uint64_t best = 0;
    for (k = 0; k < 8; k++) {
        if (rt_sim_sig_active[k] && rt_sim_sig_tick[k] > now_tick) {
            if (!found || rt_sim_sig_tick[k] < best) {
                best = rt_sim_sig_tick[k];
                found = 1;
            }
        }
    }
    if (found) *out_tick = best;
    return found;
}

// core: id=runtime.rt_sim.rt_sim_drain_fire_due cost=O1 alloc=no syscalls=0 hot=none tune=fires scheduled virtual drain signals due at or before now_tick
static inline void rt_sim_drain_fire_due(uint64_t now_tick) {
    for (;;) {
        int k, pick = -1;
        uint64_t best = 0;
        for (k = 0; k < 8; k++) {
            if (rt_sim_sig_active[k] && rt_sim_sig_tick[k] <= now_tick) {
                if (pick < 0 || rt_sim_sig_tick[k] < best) {
                    best = rt_sim_sig_tick[k];
                    pick = k;
                }
            }
        }
        if (pick < 0) break;
        rt_sim_sig_active[pick] = 0;
        rt_drain_fire_sig(rt_sim_sig_val[pick]);
    }
}

