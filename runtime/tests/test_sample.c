/* Area sample: the profiler of lane 024 (runtime/rt_sample.h and the timers of rt_os), compiled with RT_PROFILER and a
   table of three functions (1 work, 2 spin, 3 main). The tests call the sampler's handlers directly (a NULL context has no
   native stack, so only the logical stack is sampled), check the aggregation, the riverflow records, the recursion depth,
   the synthetic leaves, the live series and the file the writer produces, and then run the real CPU timer. On the portable
   rt_os the timers are unavailable: the test checks that the answer is the defined one. */
#define RT_PROFILER 1
#define RT_NFN 3
#define RT_PROF_PROGRAM "test_sample.c"
#include "harness.h"

void rt_prof_anchor(void) {}
static const rt_fn_info rt_fn_tab[RT_NFN] = {
    {"t.work", "t__work", "t.cm", 3, "main", 0, 0},
    {"t.spin", "t__spin", "t.cm", 9, "main", 1, 64},
    {"t.main", "t__main", "t.cm", 15, "main", 1, 32},
};

static rt_fhdr fr[64];

/* The index of the entry of table kind with this task and last logical id, or -1. */
static int find_entry(int kind, int task, int last) {
    int i;
    for (i = 0; i < RT_SM_HASH; i++) {
        const rt_sm_ent* e = &rt_sm_tab[kind][i];
        if (!e->used || e->task != task || e->nids == 0) continue;
        if ((int)rt_sm_id[e->ido + e->nids - 1] == last) return i;
    }
    return -1;
}

static void a_synthetic_leaf_names_its_chan_and_is_reused(void) {
    uint32_t a, b, c;
    t_init();
    a = rt_sm_syn(RT_SYN_SEND, 12);
    b = rt_sm_syn(RT_SYN_SEND, 12);
    c = rt_sm_syn(RT_SYN_RECV, 3);
    CHECK_EQ(a, b);
    CHECK(c != a);
    CHECK(strcmp(rt_syn_tab[a - RT_NFN].name, "(blocked: send chan 12)") == 0);
    CHECK(strcmp(rt_syn_tab[c - RT_NFN].name, "(blocked: recv chan 3)") == 0);
    CHECK(strcmp(rt_syn_tab[rt_sm_syn(RT_SYN_FDR, -1) - RT_NFN].name, "(blocked: fd read)") == 0);
    CHECK(strcmp(rt_syn_tab[rt_sm_syn(RT_SYN_IDLE, -1) - RT_NFN].name, "(idle: waiting for descriptors)") == 0);
}

static void identical_stacks_are_aggregated_and_others_are_not(void) {
    uint32_t ids[2] = {1, 2};
    uint64_t pcs[1] = {0x1234};
    int i, before;
    t_init();
    before = (int)rt_sm_nent[RT_SK_WALL];
    rt_sm_add(RT_SK_WALL, ids, 2, pcs, 1, 0);
    rt_sm_add(RT_SK_WALL, ids, 2, pcs, 1, 0);
    rt_sm_add(RT_SK_WALL, ids, 2, pcs, 1, 1);
    CHECK_EQ((int)rt_sm_nent[RT_SK_WALL] - before, 2);
    i = find_entry(RT_SK_WALL, 0, 2);
    CHECK(i >= 0);
    CHECK_EQ(rt_sm_tab[RT_SK_WALL][i].count, 2);
}

static void recursion_depth_is_exact_at_push_and_seen_at_samples(void) {
    rt_task* t;
    int k;
    t_init();
    rt_sm_mode = 1;
    rt_stats_on = 1; /* the hook sits in the stats branch of rt_push_child */
    rt_cur = 0;
    t = rt_tasks[0];
    for (k = 0; k < 40; k++) {
        memset(&fr[k], 0, sizeof fr[k]);
        fr[k].fn = 1;
        rt_push_child(&fr[k]);
    }
    CHECK_EQ(rt_fn_run[1], 40);
    CHECK_EQ(fr[39].prun, 40);
    CHECK_EQ(fr[0].prun, 1);
    /* a different function on top ends the run */
    memset(&fr[40], 0, sizeof fr[40]);
    fr[40].fn = 2;
    rt_push_child(&fr[40]);
    CHECK_EQ(fr[40].prun, 1);
    CHECK_EQ(rt_fn_run[2], 1);
    t->nframes -= 1;
    /* a running riverflow with 40 frames of spin: the sample carries the whole stack and maxdepth_seen is 40 */
    rt_sample_switch_in(0);
    rt_sm_tick(NULL, 0);
    CHECK_EQ(rt_fn_seen[1], 40);
    CHECK(rt_cur == 0);
    t->nframes = 0;
    rt_stats_on = 0;
}

static void a_blocked_riverflow_gets_a_wall_sample_with_its_leaf(void) {
    rt_task* b;
    t_init();
    rt_sm_mode = 2;
    b = t_new_task("reader");
    b->status = ST_WFD;
    b->wait_write = 0;
    b->wait_arg = 5;
    rt_sample_switch_out();
    rt_sample_switch_in(0);
    rt_sm_tick(NULL, 1);
    CHECK(rt_sm_rec(1)->blocked_ticks > 0);
    {
        uint32_t syn = rt_sm_syn(RT_SYN_FDR, -1);
        CHECK(find_entry(RT_SK_WALL, 1, (int)syn) >= 0);
    }
    /* a join leaf, and the idle sample when the scheduler waits with nothing runnable (key RT_SM_NONE, -2, since lane 403: no riverflow) */
    b->status = ST_WJOIN;
    rt_sm_tick(NULL, 1);
    CHECK(find_entry(RT_SK_WALL, 1, (int)rt_sm_syn(RT_SYN_JOIN, -1)) >= 0);
    rt_sample_switch_out();
    rt_sm_in_wait = 1;
    b->status = ST_WFD;
    rt_sm_tick(NULL, 1);
    CHECK(find_entry(RT_SK_WALL, RT_SM_NONE, (int)rt_sm_syn(RT_SYN_IDLE, -1)) >= 0);
    rt_sm_in_wait = 0;
}

static void dispatch_records_count_run_and_queue_wait(void) {
    rt_rf_rec* r;
    t_init();
    rt_sm_mode = 1;
    rt_sm_timing = 1;
    rt_sample_enqueue(0);
    rt_sample_switch_in(0);
    r = rt_sm_rec(0);
    CHECK(r->dispatches >= 1);
    CHECK(r->qw_n >= 1);
    rt_sample_switch_out();
    CHECK(r->run_total >= r->run_max);
    CHECK(strcmp(r->name, "main") == 0);
    /* without timing (CAIMAN_PROF_TIMING unset, no wall mode) a dispatch counts but reads no clock */
    {
        uint64_t run0 = r->run_total, qn0 = r->qw_n, d0 = r->dispatches;
        rt_sm_timing = 0;
        rt_sample_enqueue(0);
        rt_sample_switch_in(0);
        CHECK(r->dispatches == d0 + 1);
        CHECK(r->qw_n == qn0);
        rt_sample_switch_out();
        CHECK(r->run_total == run0);
    }
    rt_sm_timing = 0;
}

static void the_live_series_is_bounded_and_decimated(void) {
    int k;
    t_init();
    for (k = 0; k < 5000; k++) rt_sm_live_tick();
    CHECK(rt_sm_live_n <= RT_SM_LIVE);
    CHECK(rt_sm_live_stride > 1);
}

static void the_table_drops_what_does_not_fit_and_counts_it(void) {
    uint32_t id[1] = {0};
    uint64_t before, k;
    t_init();
    before = rt_sm_dropped;
    for (k = 0; k < RT_SM_HASH + 100; k++) rt_sm_add(RT_SK_CPU, id, 1, NULL, 0, (int)(100000 + k));
    CHECK(rt_sm_dropped > before);
    CHECK(rt_sm_nent[RT_SK_CPU] <= RT_SM_HASH);
}

static void the_writer_writes_one_json_object_to_the_file(void) {
    FILE* f;
    char buf[1 << 16];
    size_t n;
    t_init();
    rt_sm_mode = 3;
    rt_sm_path = "test_sample.prof.json";
    rt_sample_write();
    f = fopen(rt_sm_path, "r");
    CHECK(f != NULL);
    n = f ? fread(buf, 1, sizeof buf - 1, f) : 0;
    if (f) fclose(f);
    buf[n] = 0;
    CHECK(strstr(buf, "\"format\":\"caiman-prof\",\"version\":1") != NULL);
    CHECK(strstr(buf, "\"name\":\"t.spin\"") != NULL);
    CHECK(strstr(buf, "\"maxdepth_run\":40") != NULL);
    CHECK(strstr(buf, "\"maxdepth_seen\":40") != NULL);
    CHECK(strstr(buf, "(blocked: fd read)") != NULL);
    CHECK(strstr(buf, "\"live_tasks\":[") != NULL);
    CHECK(buf[n - 1] == '\n' && buf[n - 2] == '}');
}

/* Lane 474 (B-1663): a final write that finds a write running is deferred, not dropped (the interrupted write runs it after its rename; that
   half needs a signal and is tested by prototype/tests/profile_live.rs). Here: the request is recorded, nothing is written, a snapshot request
   does not set it, and the flag does not stay set after a write that was not busy. */
static void a_final_write_that_finds_a_write_running_is_deferred(void) {
    struct stat st;
    t_init();
    rt_sm_mode = 3;
    rt_sm_path = "test_sample_defer.prof.json";
    unlink(rt_sm_path);
    rt_sm_final_req = 0;
    rt_sm_busy = 1; /* what the interrupted snapshot write holds */
    rt_sample_write();
    CHECK(rt_sm_final_req == 1);
    CHECK(stat(rt_sm_path, &st) != 0); /* no file: the write is the interrupted one's to run */
    CHECK(rt_sm_busy == 1);            /* the interrupted write still owns the buffer */
    rt_sm_final_req = 0;
    rt_sample_snapshot();              /* a snapshot request while busy only becomes pending */
    CHECK(rt_sm_final_req == 0 && rt_sm_snap_pending == 1);
    rt_sm_snap_pending = 0;
    rt_sm_busy = 0;
    rt_sample_write();                 /* not busy: written at once, nothing deferred */
    CHECK(rt_sm_final_req == 0);
    CHECK(stat(rt_sm_path, &st) == 0);
    {   /* after the final write a snapshot request writes nothing: it must not put a non-final file over the final one (474v) */
        uint64_t n = rt_sm_snapshots;
        rt_sample_snapshot();
        CHECK(rt_sm_snapshots == n);
    }
    unlink(rt_sm_path);
    rt_sm_final_done = 0;
}

/* ----- the heap sampler (CAIMAN_PROF=heap, lane 024) ----- */
static void hp_reset(uint64_t rate) {
    t_init();
    memset(rt_hp_tab, 0, sizeof rt_hp_tab);
    rt_hp_nent = 0;
    rt_hp_nid = rt_hp_npc = 0;
    rt_hp_nsamples = 0;
    rt_hp_inuse = 0;
    rt_hp_disp = 0;
    rt_hp_gn = 0;
    rt_hp_gsince = 0;
    rt_hp_gstride = 1;
    rt_hp_rate = rate;
    rt_hp_rng = 0x9E3779B97F4A7C15ULL;
    rt_hp_left = rt_hp_expo();
    rt_hp_arena_pending = NULL;
    rt_hp_mode = 1;
    rt_stats_on = 1; /* the heap hooks sit in the stats branches (rt_sample_init sets both) */
}
/* The sums of the entries: objects and bytes of the allocations, and of what is still in use. */
static void hp_sums(double* ao, double* as, double* io, double* is) {
    uint32_t i;
    *ao = *as = *io = *is = 0;
    for (i = 0; i < RT_HP_HASH; i++) {
        if (!rt_hp_tab[i].used) continue;
        *ao += rt_hp_tab[i].ao;
        *as += rt_hp_tab[i].as;
        *io += rt_hp_tab[i].io;
        *is += rt_hp_tab[i].is;
    }
}
static void a_block_is_sampled_at_rate_one_and_counted_exactly(void) {
    void* p[100];
    double ao, as, io, is;
    int i;
    hp_reset(1);
    for (i = 0; i < 100; i++) p[i] = rt_alloc(10);
    hp_sums(&ao, &as, &io, &is);
    CHECK(ao == 100.0);
    CHECK(as == 1000.0);
    CHECK(io == 100.0);
    CHECK(is == 1000.0);
    CHECK_EQ(rt_hp_nsamples, 100);
    CHECK_EQ(rt_hp_nent, 1);      /* one call site, one stack: one entry */
    for (i = 0; i < 40; i++) rt_free_block(p[i]);
    hp_sums(&ao, &as, &io, &is);
    CHECK(ao == 100.0);
    CHECK(as == 1000.0);
    CHECK(io == 60.0);
    CHECK(is == 600.0);
    rt_hp_mode = 0;
    rt_stats_on = 0;
}
static void a_frame_is_sampled_and_its_free_decrements_the_entry(void) {
    void* f[5];
    double ao, as, io, is;
    int i;
    hp_reset(1);
    for (i = 0; i < 5; i++) f[i] = rt_frame_alloc(64, 0, 16);
    hp_sums(&ao, &as, &io, &is);
    CHECK(ao == 5.0);
    CHECK(as == 320.0);
    rt_frame_free((rt_fhdr*)f[0]);
    rt_frame_free((rt_fhdr*)f[1]);
    hp_sums(&ao, &as, &io, &is);
    CHECK(io == 3.0);
    CHECK(is == 192.0);
    rt_frame_free((rt_fhdr*)f[2]);
    rt_frame_free((rt_fhdr*)f[3]);
    rt_frame_free((rt_fhdr*)f[4]);
    hp_sums(&ao, &as, &io, &is);
    CHECK(io == 0.0 && is == 0.0);
    rt_hp_mode = 0;
    rt_stats_on = 0;
}
/* A profile build pools its frames (lane 024): a frame that was sampled and freed must come back from the pool without
   a mark, so freeing it later, unsampled, does not decrement the entry it was sampled into. */
static void a_pooled_frame_carries_no_stale_heap_mark(void) {
    void* f;
    void* g;
    double ao, as, io, is;
    hp_reset(1);
    f = rt_frame_alloc(64, 0, 16);
    CHECK((((size_t*)f)[-1] >> 32) != 0);
    rt_frame_free((rt_fhdr*)f);
    hp_sums(&ao, &as, &io, &is);
    CHECK(io == 0.0 && is == 0.0);
    rt_hp_mode = 0;
    rt_stats_on = 0;
    g = rt_frame_alloc(64, 0, 16);
    CHECK((((size_t*)g)[-1] >> 32) == 0);
    rt_frame_free((rt_fhdr*)g);
    hp_sums(&ao, &as, &io, &is);
    CHECK(io == 0.0 && is == 0.0);
}
static void an_arena_buffer_is_tagged_with_its_arena_and_freed_with_it(void) {
    int64_t h;
    rt_bytes b;
    uint32_t i;
    int tagged = 0;
    double ao, as, io, is;
    hp_reset(1);
    h = rt_arena_new(0, 0);
    b = rt_bytes_new_in(h, 100);
    (void)b;
    for (i = 0; i < RT_HP_HASH; i++)
        if (rt_hp_tab[i].used && rt_hp_tab[i].arena == 1 && rt_hp_tab[i].as == 100.0) tagged = 1;
    CHECK(tagged);
    hp_sums(&ao, &as, &io, &is);
    CHECK(io == 2.0);            /* the arena object and its buffer */
    rt_arena_free(h);
    hp_sums(&ao, &as, &io, &is);
    CHECK(io == 0.0 && is == 0.0);
    rt_hp_mode = 0;
    rt_stats_on = 0;
}
static void with_the_heap_mode_off_nothing_is_recorded(void) {
    uint32_t before;
    void* p;
    t_init();
    rt_hp_mode = 0;
    rt_stats_on = 0;
    before = rt_hp_nent;
    rt_hp_nsamples = 0;
    p = rt_alloc(64);
    rt_free_block(p);
    CHECK_EQ(rt_hp_nent, before);
    CHECK_EQ(rt_hp_nsamples, 0);
}
static void the_scaled_estimate_of_200k_random_allocations_is_within_ten_percent(void) {
    uint64_t x = 88172645463325252ULL, true_total = 0;
    double ao, as, io, is, est;
    int i;
    hp_reset(4096);
    for (i = 0; i < 200000; i++) {
        size_t n;
        void* p;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        n = 8 + (size_t)(x % 1993);     /* 8..2000 bytes */
        true_total += n;
        p = rt_alloc(n);
        rt_free_block(p);
    }
    hp_sums(&ao, &as, &io, &is);
    est = as;
    CHECK(rt_hp_nsamples > 1000);
    CHECK(est > 0.9 * (double)true_total && est < 1.1 * (double)true_total);
    CHECK(io < 1.0 && is < 1.0);  /* every block was freed: nothing in use */
    rt_hp_mode = 0;
    rt_stats_on = 0;
}
static void the_writer_writes_the_heap_samples_and_the_growth(void) {
    FILE* f;
    static char buf[1 << 19];   /* the file holds the function table and the CPU and wall tables too */
    size_t n;
    void* keep[8];
    int i;
    hp_reset(1);
    for (i = 0; i < 8; i++) keep[i] = rt_alloc(32);
    rt_hp_grow_tick();
    rt_sm_mode = RT_SM_HEAP_BIT;
    rt_sm_started = RT_SM_HEAP_BIT;
    rt_hp_disp = 1;
    rt_sm_path = "test_sample_heap.prof.json";
    rt_sample_write();
    f = fopen(rt_sm_path, "r");
    CHECK(f != NULL);
    n = f ? fread(buf, 1, sizeof buf - 1, f) : 0;
    if (f) fclose(f);
    buf[n] = 0;
    CHECK(strstr(buf, "\"modes\":[\"heap\"]") != NULL);
    CHECK(strstr(buf, "\"heap\":{\"rate\":1,\"samples\":[") != NULL);
    CHECK(strstr(buf, "\"alloc_space\":256") != NULL);
    CHECK(strstr(buf, "\"inuse_space\":256") != NULL);
    CHECK(strstr(buf, "\"growth\":[\n{\"dispatch\":0,\"inuse_space\":256}") != NULL);
    CHECK(strstr(buf, "\"arena\":\"\"") != NULL);
    CHECK(buf[n - 1] == '\n' && buf[n - 2] == '}');
    for (i = 0; i < 8; i++) rt_free_block(keep[i]);
    rt_sm_mode = 0;
    rt_hp_mode = 0;
    rt_stats_on = 0;
}

#ifndef T_OS_POSIX
static void check_walk_on_big_stack(void* arg) {
    uint64_t pcs[RT_SM_NATIVE];
    ucontext_t uc;
    uintptr_t sp;
    int* ok = (int*)arg;
    *ok = 0;
    if (rt_os_stack_lo == 0 || rt_os_stack_hi == 0) return;
    if (getcontext(&uc) != 0) return;
#if defined(__x86_64__)
    sp = (uintptr_t)uc.uc_mcontext.gregs[REG_RSP];
#elif defined(__aarch64__)
    sp = (uintptr_t)uc.uc_mcontext.sp;
#else
    sp = 0;
#endif
    if (sp < rt_os_stack_lo || sp >= rt_os_stack_hi) return;
    if (rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE) < 1) return;
    *ok = 1;
}

static void the_context_walk_is_bounded_and_refuses_a_bad_frame_pointer(void) {
    ucontext_t uc;
    uint64_t pcs[RT_SM_NATIVE];
    uintptr_t sp;
    int n, big_ok = 0;
    t_init();
    rt_os_stack_probe();
    CHECK(rt_os_stack_lo != 0 && rt_os_stack_hi != 0);
    getcontext(&uc);
    n = rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE);
    CHECK(n >= 1 && n <= RT_SM_NATIVE);
    CHECK(pcs[0] != 0);
#if defined(__x86_64__)
    sp = (uintptr_t)uc.uc_mcontext.gregs[REG_RSP];
    /* a frame pointer outside the stack is never read: only the pc comes back */
    uc.uc_mcontext.gregs[REG_RBP] = 0x10;
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
    /* a frame pointer near UINTPTR_MAX must not wrap on fp + 2 * sizeof(uintptr_t) */
    uc.uc_mcontext.gregs[REG_RBP] = (greg_t)(UINTPTR_MAX - 7);
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
    /* a frame pointer below the stack pointer is refused too */
    uc.uc_mcontext.gregs[REG_RBP] = (greg_t)(sp - 64);
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
    /* sp outside [lo, hi) returns only the pc */
    uc.uc_mcontext.gregs[REG_RSP] = (greg_t)(rt_os_stack_lo - 64);
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
#elif defined(__aarch64__)
    sp = (uintptr_t)uc.uc_mcontext.sp;
    uc.uc_mcontext.regs[29] = 0x10;
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
    uc.uc_mcontext.regs[29] = UINTPTR_MAX - 7;
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
    uc.uc_mcontext.regs[29] = sp - 64;
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
    uc.uc_mcontext.sp = rt_os_stack_lo - 64;
    CHECK_EQ(rt_os_ctx_walk(&uc, pcs, RT_SM_NATIVE), 1);
#endif
    /* RT2-01: after rt_os_stack_probe cached main's stack, rt_os_run_on_stack updates [lo, hi) to the active big stack */
    CHECK_EQ(rt_os_run_on_stack(1u << 20, check_walk_on_big_stack, &big_ok), 0);
    CHECK_EQ(big_ok, 1);
}

/* Lane 237: rt_os_arm refuses a rate of 0, a handler gets a context that gives a program counter, rt_os_disarm stops the
   handler calls. Counts of signals, not timing. */
static volatile uint64_t pc_seen = 0;
static volatile int ctx_calls = 0;
static void pc_handler(void* ctx) { ctx_calls++; pc_seen = rt_os_ctx_pc(ctx); }

static void the_profiling_timer_arms_reads_the_pc_and_disarms(void) {
    volatile uint64_t acc = 0;
    uint64_t t0;
    int after;
    struct itimerval cur;
    struct sigaction old;
    CHECK_EQ(rt_os_ctx_pc(NULL), 0);
    CHECK_EQ(rt_os_arm(SIGPROF, ITIMER_PROF, 0, pc_handler, rt_os_thunk_prof), 1);
    CHECK_EQ(rt_os_arm(SIGPROF, ITIMER_PROF, 1000, pc_handler, rt_os_thunk_prof), 0);
    t0 = rt_os_clock_ns();
    while (*(volatile int*)&ctx_calls < 3 && rt_os_clock_ns() - t0 < 5000000000ULL) acc = acc + 1;
    rt_os_disarm(SIGPROF, ITIMER_PROF);
    /* Lane 394 (B-945): the cleared handler pointer alone stops the counting below, so check what disarm did to the kernel
       state: the timer is stopped (setitimer) and the signal is ignored with a plain handler, not SA_SIGINFO (sigaction). */
    getitimer(ITIMER_PROF, &cur);
    CHECK_EQ((long)cur.it_value.tv_sec + (long)cur.it_value.tv_usec, 0);
    CHECK_EQ((long)cur.it_interval.tv_sec + (long)cur.it_interval.tv_usec, 0);
    sigaction(SIGPROF, NULL, &old);
    CHECK(old.sa_handler == SIG_IGN);
    CHECK((old.sa_flags & SA_SIGINFO) == 0);
    CHECK(ctx_calls >= 1);
#if defined(__x86_64__) || defined(__aarch64__)
    CHECK(pc_seen != 0);
#endif
    after = ctx_calls;
    t0 = rt_os_clock_ns();
    while (rt_os_clock_ns() - t0 < 50000000ULL) acc = acc + 1;
    CHECK_EQ(ctx_calls, after);
}
#else
static void the_context_walk_is_unavailable_on_portable(void) {
    uint64_t pcs[4];
    CHECK_EQ(rt_os_ctx_walk(NULL, pcs, 4), 0);
    CHECK_EQ(rt_os_ctx_pc(NULL), 0);
    CHECK_EQ(rt_os_prof_start(100, NULL), 1);
    CHECK_EQ(rt_os_wall_start(100, NULL), 1);
}
#endif

static void the_real_cpu_timer_samples_a_busy_riverflow(void) {
    volatile uint64_t acc = 0;
    uint64_t t0;
    t_init();
    setenv("CAIMAN_PROF", "cpu", 1);
    setenv("CAIMAN_PROF_HZ", "1000", 1);
    setenv("CAIMAN_PROF_OUT", "test_sample_timer.prof.json", 1);
    rt_sm_started = 0;
    rt_sample_init();
    CHECK_EQ(rt_sm_mode, 1);
#ifdef T_OS_POSIX
    CHECK_EQ(rt_sm_started, 0);
#else
    CHECK_EQ(rt_sm_started, 1);
    t0 = rt_os_clock_ns();
    /* read through a volatile: the handler changes the counter, and the loop must see it */
    while (*(volatile uint64_t*)&rt_sm_cpu_n < 5 && rt_os_clock_ns() - t0 < 5000000000ULL) acc = acc + 1;
    CHECK(rt_sm_cpu_n >= 5);
    rt_os_prof_stop();
    rt_sample_write();
    {
        FILE* f = fopen("test_sample_timer.prof.json", "r");
        char buf[256];
        CHECK(f != NULL);
        if (f) {
            size_t n = fread(buf, 1, sizeof buf - 1, f);
            buf[n] = 0;
            fclose(f);
            CHECK(strstr(buf, "\"modes\":[\"cpu\"]") != NULL);
        }
    }
#endif
    unsetenv("CAIMAN_PROF");
    (void)acc;
}

static void reclaim_and_table_growth_keep_rt_sm_tick_consistent(void) {
    int k, ids[16];
    t_init();
    rt_sm_mode = 3;
    for (k = 0; k < 16; k++) {
        int s = t_new_slot("churn");
        rt_task* tk = rt_tasks[s];
        int j;
        for (j = 0; j < 10; j++) {
            rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
            f->fn = 1;
            rt_push_frame(tk, f);
        }
        ids[k] = s;
        rt_sm_tick(NULL, 0);
        rt_sm_tick(NULL, 1);
    }
    for (k = 0; k < 16; k++) {
        rt_task* tk = rt_tasks[ids[k]];
        int prev_cur = rt_cur;
        rt_cur = ids[k];
        rt_begin_unwind();
        rt_cur = prev_cur;
        CHECK_EQ(tk->nframes, 0);
        rt_sm_tick(NULL, 0);
        rt_reclaim_all(ids[k]);
        CHECK(rt_tasks[ids[k]] == &rt_dead_task);
        rt_sm_tick(NULL, 1);
    }
    rt_sm_mode = 0;
}

int main(void) {
    RUN(a_synthetic_leaf_names_its_chan_and_is_reused);
    RUN(identical_stacks_are_aggregated_and_others_are_not);
    RUN(recursion_depth_is_exact_at_push_and_seen_at_samples);
    RUN(a_blocked_riverflow_gets_a_wall_sample_with_its_leaf);
    RUN(dispatch_records_count_run_and_queue_wait);
    RUN(the_live_series_is_bounded_and_decimated);
    RUN(the_writer_writes_one_json_object_to_the_file);
    RUN(a_final_write_that_finds_a_write_running_is_deferred);
#ifndef T_OS_POSIX
    RUN(the_context_walk_is_bounded_and_refuses_a_bad_frame_pointer);
    RUN(the_profiling_timer_arms_reads_the_pc_and_disarms);
#else
    RUN(the_context_walk_is_unavailable_on_portable);
#endif
    RUN(the_table_drops_what_does_not_fit_and_counts_it);
    RUN(a_block_is_sampled_at_rate_one_and_counted_exactly);
    RUN(a_frame_is_sampled_and_its_free_decrements_the_entry);
    RUN(a_pooled_frame_carries_no_stale_heap_mark);
    RUN(an_arena_buffer_is_tagged_with_its_arena_and_freed_with_it);
    RUN(with_the_heap_mode_off_nothing_is_recorded);
    RUN(the_scaled_estimate_of_200k_random_allocations_is_within_ten_percent);
    RUN(the_writer_writes_the_heap_samples_and_the_growth);
    RUN(the_real_cpu_timer_samples_a_busy_riverflow);
    RUN(reclaim_and_table_growth_keep_rt_sm_tick_consistent);
    T_DONE();
}
