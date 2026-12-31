// area: sample: the profiler's sampler and profile writer (lane 024; compiled only with RT_PROFILER)
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
#ifdef RT_PROFILER
/* The profile of a profile build (docs/spec/PROFILING.md, format v1). A profile build (caiman-proto --emit-c --profile)
   defines RT_PROFILER, RT_NFN (the number of functions), RT_PROF_PROGRAM (a string) and rt_fn_tab[RT_NFN] (name, cname,
   file, line, package, state machine, frame size of every function, in index order), and provides rt_prof_anchor (a
   function whose address tells the tool where the binary is). CAIMAN_PROF=cpu,wall (or 1 / all) starts the timers.
   A handler only reads the scheduler's state and writes the static tables below: nothing here allocates or calls stdio.
   The file is written with write(2) from a small buffer, at exit, on SIGTERM and on SIGUSR1. Identical stacks are
   aggregated in a static table; what does not fit is counted in run.dropped. The default build never sees this text
   (prototype/build.rs removes the RT_PROFILER blocks). Heap sampling (CAIMAN_PROF=heap, below) samples allocations by
   bytes: the block header (rt_blk.hs, the size word of a frame, rt_fhw.hs) carries the sample so that the free decrements it.
   The block profile (CAIMAN_PROF=block, lane 398) records every wait of a riverflow, not a sample of it: a wait opens in
   rt_sample_switch_out (the status of the riverflow that just stopped is its wait status) and closes in rt_sample_enqueue
   (the riverflow is made runnable); it is charged to the logical stack, the kind and the channel number. */
typedef struct { const char* name; const char* cname; const char* file; int line; const char* pkg; int sm; size_t fsz; } rt_fn_info;
static const rt_fn_info rt_fn_tab[RT_NFN];
void rt_prof_anchor(void);

#define RT_SM_DEPTH 256       /* logical frames kept per sample: the innermost RT_SM_DEPTH */
#define RT_SM_NATIVE 24       /* native pcs per sample (the leaf first) */
#define RT_SM_HASH 4096       /* distinct stacks per table (one table for cpu, one for wall) */
#define RT_SM_IDPOOL (1u << 20)   /* stored logical ids, all tables */
#define RT_SM_PCPOOL (1u << 19)   /* stored pcs, all tables */
#define RT_SM_TASKS 8192      /* riverflow records; the rest share the id -1 row */
#define RT_SM_SYN 256         /* synthetic leaf frames (blocked on chan N, ...) */
#define RT_SM_LIVE 256        /* points of the live riverflow series (decimated) */
#define RT_SM_QW_NB 3776      /* buckets of the queue-wait histogram (lane 399): exact under 128 ns, then 64 per power of two, as rt_bench_bucket */
enum { RT_SK_CPU = 0, RT_SK_WALL = 1 };
#define RT_SM_NOINLINE __attribute__((noinline)) /* the hooks stay out of line: the call site's flag test is the only cost when off (lane 024) */
/* The step functions and the scheduler of a profile build keep no frame pointer (lane 198b, B-790): prof.py cuts the native
   pcs at the top logical frame's <cname>_step, so no frame at or below a step is shown, and every function a step calls keeps
   its frame pointer, so the walk still records the return into the step. GCC only (clang ignores the optimize attribute). */
#if defined(__GNUC__) && !defined(__clang__)
#define RT_SM_NOFP __attribute__((optimize("omit-frame-pointer")))
#else
#define RT_SM_NOFP
#endif
#define RT_SM_HEAP_BIT 4      /* CAIMAN_PROF=heap (bit 2 of rt_sm_mode is wall, bit 1 cpu) */
#define RT_SM_BLOCK_BIT 8     /* CAIMAN_PROF=block (lane 398): an explicit opt-in, not part of 1 or all */
#define RT_SM_TL_BIT 16       /* CAIMAN_PROF=timeline (lane 402): an explicit opt-in, not part of 1 or all */
#define RT_TL_N 65536         /* events of the timeline ring: the newest RT_TL_N are kept (a power of two) */
#define RT_BK_HASH 2048       /* distinct (stack, riverflow, kind, channel) block entries */
#define RT_BK_IDPOOL 131072   /* stored logical ids of the block entries */
#define RT_BK_PROBE 64        /* slots a block entry is searched in before it is dropped */
enum { RT_BK_RECV, RT_BK_SEND, RT_BK_JOIN, RT_BK_FDR, RT_BK_FDW };
static const char* const rt_bk_kind_name[] = {"\"recv\"", "\"send\"", "\"join\"", "\"fd_read\"", "\"fd_write\""};
enum { RT_SYN_READY, RT_SYN_SEND, RT_SYN_RECV, RT_SYN_JOIN, RT_SYN_FDR, RT_SYN_FDW, RT_SYN_IDLE };

typedef struct { uint64_t hash, count; uint32_t used, nids, npc, ido, pco; int32_t task; } rt_sm_ent;
typedef struct { const char* name; uint64_t dispatches, cpu_samples, blocked_ticks, run_total, run_max, qw_total, qw_max, qw_n, fb_peak, enq_ns, run_start; uint32_t nframes_max; uint64_t bk_start, bk_n, bk_ns; uint32_t bk_ent; } rt_rf_rec;
typedef struct { uint64_t hash, n, total, max; int64_t chan; uint32_t ido, nids; int32_t task; uint8_t kind, used; } rt_bk_ent;
typedef struct { uint64_t t; uint32_t live; } rt_sm_pt;
typedef struct { uint64_t t; int64_t task; int32_t chan; uint8_t code; } rt_tl_ev; /* 24 bytes; t is relative to rt_sm_t0 */
enum { RT_TL_DISPATCH, RT_TL_READY, RT_TL_WAKE, RT_TL_END, RT_TL_BRECV, RT_TL_BSEND, RT_TL_BJOIN, RT_TL_BFDR, RT_TL_BFDW };
typedef struct { int kind; int chan; char name[48]; } rt_syn_rec;

static uint32_t rt_sm_mode = 0;        /* requested modes: bit 0 cpu, bit 1 wall, bit 2 heap; 0 = the profiler is off */
static uint32_t rt_sm_started = 0;     /* the timers that started */
static uint32_t rt_sm_timing = 0;      /* 1 when the riverflow clock is read at each dispatch: wall mode or CAIMAN_PROF_TIMING=1 (lane 024) */
static uint32_t rt_sm_hz = 100;
static uint64_t rt_sm_t0 = 0;
static const char* rt_sm_path = "caiman.prof.json";
static volatile int rt_sm_busy = 0;
static volatile int rt_sm_in_tick = 0;      /* a tick is running (lane 403): a snapshot that arrives now waits for the end of the tick */
static volatile int rt_sm_snap_pending = 0; /* a snapshot was asked for while a tick or a write was running; the tick writes it on its way out */
static volatile int rt_sm_final_req = 0;   /* SIGTERM found a write running (lane 474, B-1663): the final write waits for the rename, then runs and ends the process */
static volatile int rt_sm_final_done = 0;  /* the final write has started (lane 474, 474v): a snapshot request after it writes nothing, so it cannot put a non-final file over the final one (an AddressSanitizer build lives on until its safe point) */
#if RT_ASAN
static volatile int rt_sm_deferred_run = 0; /* the deferred final write is running: ITIMER_REAL and SIGALRM are the exit guard the handler armed, so it must not stop them */
#endif
static uint64_t rt_sm_snapshots = 0;        /* snapshots written so far (run.snapshots) */
static uint64_t rt_sm_snap_lost = 0;        /* ticks that returned at once because a write was running (run.snapshot_lost_ticks) */
#define RT_SM_TMP_MAX 4000                  /* longest profile path that gets a temporary name; a longer one is written in place */
static char rt_sm_tmp[RT_SM_TMP_MAX + 8];   /* "<path>.tmp", filled once by rt_sample_init */
static int rt_sm_tmp_ok = 0;
static volatile int rt_sm_in_wait = 0; /* the scheduler waits on descriptors with nothing runnable */
static volatile int rt_sm_running = 0; /* rt_sm_open is running (between a dispatch and the next suspension or idle wait) */
static int rt_sm_open = -1;            /* the riverflow whose run is open */
static int rt_sm_open_key = -1;        /* its record key (RT_SM_KEY), kept because its slot may be reused before the run ends */
static rt_sm_ent rt_sm_tab[2][RT_SM_HASH];
static uint32_t rt_sm_nent[2];
static uint32_t rt_sm_id[RT_SM_IDPOOL];
static uint64_t rt_sm_pc[RT_SM_PCPOOL];
static uint32_t rt_sm_nid = 0, rt_sm_npc = 0;
static uint64_t rt_sm_dropped = 0, rt_sm_cpu_n = 0, rt_sm_wall_n = 0;
static rt_syn_rec rt_syn_tab[RT_SM_SYN];
static int rt_syn_n = 0;
static rt_tl_ev rt_tl_ring[RT_TL_N];   /* the timeline ring (1.5 MiB, static; used only with CAIMAN_PROF=timeline) */
static uint64_t rt_tl_total = 0;       /* events ever written; the newest min(total, RT_TL_N) are in the ring */
static uint32_t rt_tl_on = 0;          /* 1 when the timeline mode is on */
static int64_t rt_tl_pend[RT_SM_TASKS]; /* per slot: 1 + the number of the riverflow made runnable and not yet dispatched (0: none); the seeded pick re-enqueues such a riverflow */
static int64_t rt_tl_open_num = 0;     /* the number of the riverflow whose run is open (its slot may be reused before the run ends) */
static rt_bk_ent rt_bk_tab[RT_BK_HASH];
static uint32_t rt_bk_id[RT_BK_IDPOOL];
static uint32_t rt_bk_nid = 0;
static uint64_t rt_bk_events = 0;      /* waits that ended (open ones are added at the write) */
static uint64_t rt_bk_xn[RT_BK_HASH];  /* the open waits of one write, per entry: scratch, zeroed at each write */
static uint64_t rt_bk_xns[RT_BK_HASH];
static uint64_t rt_bk_xmax[RT_BK_HASH];
static rt_rf_rec rt_sm_rf[RT_SM_TASKS + 1];
static uint64_t rt_sm_qw_hist[RT_SM_QW_NB]; /* the queue waits of all riverflows by log bucket (lane 399); written as run.qw_hist */
static uint32_t rt_fn_run[RT_NFN + 1];
static uint32_t rt_fn_seen[RT_NFN + 1];
static uint32_t rt_fn_cnt[RT_NFN + 1];
static rt_sm_pt rt_sm_live[RT_SM_LIVE];
/* Defined by the file area (later in the order); tentative declarations. */
static int rt_argc;
static char** rt_argv;
static int rt_sm_live_n = 0;
static uint64_t rt_sm_live_stride = 1, rt_sm_live_since = 0;

/* The record of the riverflow with number i (numbers past the table share the last row, which is written as id -1). */
static inline rt_rf_rec* rt_sm_rec(int i) { return &rt_sm_rf[(i >= 0 && i < RT_SM_TASKS) ? i : RT_SM_TASKS]; }
static inline uint64_t rt_sm_now(void) { return rt_os_clock_ns(); }
/* The key of the riverflow in slot `slot` of the task table: its number, as rt_prof.h keys it (B-823). The slot is reused
   (lane 134), so two riverflows that ran in one slot would share a record. -1 is the shared row of numbers past the table; a
   sample that no riverflow was running for has RT_SM_NONE (lane 403, B-1153), which is never a record. */
#define RT_SM_NONE (-2)
#define RT_SM_KEY(slot) \
    ((slot) >= 0 && (slot) < rt_ntasks && rt_tasks[(slot)] != NULL && rt_tasks[(slot)]->num >= 0 && rt_tasks[(slot)]->num < RT_SM_TASKS \
         ? (int)rt_tasks[(slot)]->num : -1)

/* The synthetic function id of a leaf (kind, chan): a fixed table, created on first use. RT_NFN + k; UINT32_MAX when full. */
// core: id=runtime.rt_sample.rt_sm_syn cost=O1 alloc=no syscalls=0 hot=none tune=profile build only
static RT_SM_COLD uint32_t rt_sm_syn(int kind, int chan) {
    int i, k;
    rt_syn_rec* r;
    static const char* const pre[] = {"(ready: queued)", "(blocked: send chan ", "(blocked: recv chan ", "(blocked: join)", "(blocked: fd read)", "(blocked: fd write)", "(idle: waiting for descriptors)"};
    for (i = 0; i < rt_syn_n; i++)
        if (rt_syn_tab[i].kind == kind && rt_syn_tab[i].chan == chan) return (uint32_t)(RT_NFN + i);
    if (rt_syn_n == RT_SM_SYN) return UINT32_MAX;
    r = &rt_syn_tab[rt_syn_n];
    r->kind = kind;
    r->chan = chan;
    {
        const char* s = pre[kind];
        size_t n = 0;
        while (s[n] != 0 && n < sizeof r->name - 1) { r->name[n] = s[n]; n++; }
        if (kind == RT_SYN_SEND || kind == RT_SYN_RECV) {
            char d[12];
            int m = 0;
            unsigned v = chan < 0 ? 0u : (unsigned)chan;
            do { d[m++] = (char)('0' + v % 10); v /= 10; } while (v > 0 && m < 11);
            while (m > 0 && n < sizeof r->name - 2) r->name[n++] = d[--m];
            r->name[n++] = ')';
        }
        r->name[n] = 0;
    }
    k = rt_syn_n++;
    return (uint32_t)(RT_NFN + k);
}

/* The logical stack of riverflow t, outer to inner, into ids (the innermost RT_SM_DEPTH). Returns its length. */
// core: id=runtime.rt_sample.rt_sm_logical cost=On alloc=no syscalls=0 hot=none tune=profile build only; reads the frame array a handler may see mid-push, so every id is range-checked
static inline uint32_t rt_sm_logical(const rt_task* t, uint32_t* ids) {
    int n = t->nframes, k, from = 0;
    uint32_t m = 0;
    if (t->frames == NULL || n <= 0) return 0;
    if (n > RT_SM_DEPTH) from = n - RT_SM_DEPTH;
    for (k = from; k < n; k++) {
        rt_fhdr* f = t->frames[k];
        if (f == NULL || f->fn < 0 || f->fn >= RT_NFN) continue;
        ids[m++] = (uint32_t)f->fn;
    }
    return m;
}

/* Counts each function on one stack for maxdepth_seen (the maximum over samples). */
// core: id=runtime.rt_sample.rt_sm_seen cost=On alloc=no syscalls=0 hot=none tune=profile build only: two passes over the sampled stack (maxdepth_seen)
static inline void rt_sm_seen(const uint32_t* ids, uint32_t n) {
    uint32_t i;
    for (i = 0; i < n; i++) {
        if (ids[i] >= RT_NFN) continue;
        rt_fn_cnt[ids[i]]++;
        if (rt_fn_cnt[ids[i]] > rt_fn_seen[ids[i]]) rt_fn_seen[ids[i]] = rt_fn_cnt[ids[i]];
    }
    for (i = 0; i < n; i++) if (ids[i] < RT_NFN) rt_fn_cnt[ids[i]] = 0;
}

/* Adds one sample to table kind: an identical stack (ids, pcs, task) counts again; a new one takes a slot, or is dropped. */
// core: id=runtime.rt_sample.rt_sm_add cost=O1 alloc=no syscalls=0 hot=none tune=open addressing with a bounded probe over a static table; FNV-1a of the stack
static RT_SM_COLD void rt_sm_add(int kind, const uint32_t* ids, uint32_t n, const uint64_t* pcs, uint32_t np, int task) {
    uint64_t h = 1469598103934665603ULL;
    uint32_t i;
    int p;
    rt_sm_ent* tab = rt_sm_tab[kind];
    for (i = 0; i < n; i++) h = (h ^ ids[i]) * 1099511628211ULL;
    for (i = 0; i < np; i++) h = (h ^ pcs[i]) * 1099511628211ULL;
    h = (h ^ (uint64_t)(uint32_t)task) * 1099511628211ULL;
    h ^= (uint64_t)kind << 60;
    for (p = 0; p < RT_SM_HASH; p++) {
        rt_sm_ent* e = &tab[(h + (uint64_t)p) & (RT_SM_HASH - 1)];
        if (!e->used) {
            if (rt_sm_nid + n > RT_SM_IDPOOL || rt_sm_npc + np > RT_SM_PCPOOL) { rt_sm_dropped++; return; }
            e->used = 1;
            e->hash = h;
            e->count = 1;
            e->nids = n;
            e->npc = np;
            e->ido = rt_sm_nid;
            e->pco = rt_sm_npc;
            e->task = task;
            for (i = 0; i < n; i++) rt_sm_id[rt_sm_nid + i] = ids[i];
            for (i = 0; i < np; i++) rt_sm_pc[rt_sm_npc + i] = pcs[i];
            rt_sm_nid += n;
            rt_sm_npc += np;
            rt_sm_nent[kind]++;
            return;
        }
        if (e->hash == h && e->task == task && e->nids == n && e->npc == np) {
            uint32_t j;
            int same = 1;
            for (j = 0; j < n && same; j++) same = rt_sm_id[e->ido + j] == ids[j];
            for (j = 0; j < np && same; j++) same = rt_sm_pc[e->pco + j] == pcs[j];
            if (same) { e->count++; return; }
        }
    }
    rt_sm_dropped++;
}

/* The live series: one point per tick, decimated (every second point, half as often) when full. */
// core: id=runtime.rt_sample.rt_sm_live_tick cost=On alloc=no syscalls=0 hot=none tune=profile build only: counts the live riverflows (linear in rt_ntasks) once per decimated tick, in the signal handler; halves the series when full
static inline void rt_sm_live_tick(void) {
    uint32_t live = 0;
    int i;
    uint64_t s = rt_sm_live_since++;
    if (s % rt_sm_live_stride != 0) return;
    for (i = 0; i < rt_ntasks; i++) if (rt_tasks[i]->status != ST_DONE) live++;
    if (rt_sm_live_n == RT_SM_LIVE) {
        int k;
        for (k = 0; k < RT_SM_LIVE / 2; k++) rt_sm_live[k] = rt_sm_live[2 * k];
        rt_sm_live_n = RT_SM_LIVE / 2;
        rt_sm_live_stride *= 2;
        if (s % rt_sm_live_stride != 0) return;
    }
    rt_sm_live[rt_sm_live_n].t = rt_sm_now() - rt_sm_t0;
    rt_sm_live[rt_sm_live_n].live = live;
    rt_sm_live_n++;
}

/* The leaf a riverflow that is not running shows: its status (and the chan it waits on). Returns 0 for a finished one. */
// core: id=runtime.rt_sample.rt_sm_leaf cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the synthetic leaf (status, chan) of a riverflow that is not running
static inline int rt_sm_leaf(const rt_task* t, int* kind, int* chan) {
    *chan = -1;
    switch (t->status) {
    case ST_READY: *kind = RT_SYN_READY; return 1;
    case ST_WSEND: *kind = RT_SYN_SEND; *chan = t->wait_arg; return 1;
    case ST_WRECV: *kind = RT_SYN_RECV; *chan = t->wait_arg; return 1;
    case ST_WJOIN: case ST_WRACE: case ST_WALL: *kind = RT_SYN_JOIN; return 1;
    case ST_WFD: *kind = t->wait_write ? RT_SYN_FDW : RT_SYN_FDR; return 1;
    default: return 0;
    }
}

/* One tick of either timer. The running riverflow gets its logical stack and the native pcs of the interrupted
   context. A wall tick also gives every riverflow that is not running one sample with a synthetic leaf, and the idle
   sample when the scheduler waits on descriptors. */
// core: id=runtime.rt_sample.rt_sm_tick cost=On alloc=no syscalls=1 hot=none tune=profile build only; runs in a signal handler: static tables only
static RT_SM_COLD void rt_sm_emit(int fin);
static RT_SM_COLD void rt_sm_tick(void* ctx, int wall) {
    uint32_t ids[RT_SM_DEPTH + 2];
    uint64_t pcs[RT_SM_NATIVE] = {0};
    uint32_t n = 0, np = 0;
    int run = -1, i;
    int kind = wall ? RT_SK_WALL : RT_SK_CPU;
    if (rt_sm_busy) { rt_sm_snap_lost++; return; }
    if (rt_sm_in_tick || rt_tasks == NULL) return; /* a tick of the other timer inside this one is dropped: it would see the tables half made */
    rt_sm_in_tick = 1;
    if (rt_sm_running && rt_cur >= 0 && rt_cur < rt_ntasks) run = rt_cur;
    np = (uint32_t)rt_os_ctx_walk(ctx, pcs, RT_SM_NATIVE);
    if (run >= 0) {
        n = rt_sm_logical(rt_tasks[run], ids);
        rt_sm_seen(ids, n);
        rt_sm_add(kind, ids, n, pcs, np, RT_SM_KEY(run));
        if (!wall) rt_sm_rec(RT_SM_KEY(run))->cpu_samples++;
    } else {
        rt_sm_add(kind, NULL, 0, pcs, np, RT_SM_NONE);
    }
    if (wall) {
        rt_sm_wall_n++;
        if (run < 0 && rt_sm_in_wait) {
            uint32_t syn = rt_sm_syn(RT_SYN_IDLE, -1);
            if (syn != UINT32_MAX) { ids[0] = syn; rt_sm_add(kind, ids, 1, NULL, 0, RT_SM_NONE); }
            else rt_sm_dropped++;
        }
        for (i = 0; i < rt_ntasks; i++) {
            rt_task* t = rt_tasks[i];
            int lk, chan;
            uint32_t m, syn;
            if (i == run || !rt_sm_leaf(t, &lk, &chan)) continue;
            m = rt_sm_logical(t, ids);
            syn = rt_sm_syn(lk, chan);
            if (syn == UINT32_MAX || m >= RT_SM_DEPTH + 2) { rt_sm_dropped++; continue; }
            ids[m++] = syn;
            rt_sm_seen(ids, m);
            rt_sm_add(kind, ids, m, NULL, 0, RT_SM_KEY(i));
            rt_sm_rec(RT_SM_KEY(i))->blocked_ticks++;
        }
    } else {
        rt_sm_cpu_n++;
    }
    rt_sm_live_tick();
    rt_sm_in_tick = 0;
    while (rt_sm_snap_pending) rt_sm_emit(0); /* a snapshot that came in during the tick (D4) or during the write above is written here, between ticks */
}

static RT_SM_COLD void rt_sm_on_cpu(void* ctx) { rt_sm_tick(ctx, 0); }
static RT_SM_COLD void rt_sm_on_wall(void* ctx) { rt_sm_tick(ctx, 1); }

/* ----- the heap sampler (lane 024, CAIMAN_PROF=heap) -----
   Every allocation (rt_alloc blocks, Bytes buffers, arena buffers, frames) passes rt_hp_take, which samples it with
   the probability 1-exp(-n/R) of a bytes counter with an exponential threshold of mean R (Go's MemProfileRate); a block
   of n >= R bytes is always sampled. A sampled block of n bytes weighs w = 1/(1-exp(-n/R)) objects and n*w bytes (Go's
   unbiased estimator; w = 1 when n >= R), so the sums estimate the true totals. The stack is the logical stack of the
   running riverflow plus the native pcs of the caller; the entry is keyed by (stack, task, site, arena). The block header
   keeps the entry + 1, and its free takes the same weight away from the inuse fields. No libm: ln and exp are series. */
#define RT_HP_HASH 4096       /* distinct (stack, site, arena) entries */
#define RT_HP_IDPOOL (1u << 18)
#define RT_HP_PCPOOL (1u << 17)
#define RT_HP_GROW 256        /* points of the growth series (decimated) */
typedef struct { uint64_t hash; uint32_t used, nids, npc, ido, pco; int32_t task; uint32_t site, arena; double ao, as, io, is; } rt_hp_ent;
typedef struct { uint64_t d; double v; } rt_hp_pt;
static uint64_t rt_hp_rate = 4096;      /* R: CAIMAN_PROF_HEAP_RATE, bytes */
static int64_t rt_hp_left = 0;          /* bytes until the next sample */
static uint64_t rt_hp_rng = 0x9E3779B97F4A7C15ULL;
static rt_hp_ent rt_hp_tab[RT_HP_HASH];
static uint32_t rt_hp_nent = 0;
static uint32_t rt_hp_id[RT_HP_IDPOOL];
static uint64_t rt_hp_pc[RT_HP_PCPOOL];
static uint32_t rt_hp_nid = 0, rt_hp_npc = 0;
static uint64_t rt_hp_nsamples = 0;    /* sampled allocations */
static double rt_hp_inuse = 0;          /* scaled inuse_space of every entry */
static uint64_t rt_hp_disp = 0;         /* dispatches seen by the sampler: the growth series' key */
static uint64_t rt_hp_gsince = 0, rt_hp_gstride = 1;
static rt_hp_pt rt_hp_grow[RT_HP_GROW];
static int rt_hp_gn = 0;

static inline uint64_t rt_hp_rand(void) {   /* xorshift64*: a fixed seed, so a run is reproducible */
    uint64_t x = rt_hp_rng;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    rt_hp_rng = x;
    return x * 2685821657736338717ULL;
}
/* ln(x) for x > 0: x = m * 2^e with m in [1, 2), ln m = 2 atanh((m - 1) / (m + 1)). */
// core: id=runtime.rt_sample.rt_hp_ln cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: ln by a fixed 40-term atanh series (no libm)
static RT_SM_COLD double rt_hp_ln(double x) {
    union { double d; uint64_t u; } v;
    double y, y2, t, s = 0;
    int e, k;
    v.d = x;
    e = (int)((v.u >> 52) & 0x7ff) - 1023;
    v.u = (v.u & ~(0x7ffULL << 52)) | (1023ULL << 52);
    y = (v.d - 1.0) / (v.d + 1.0);
    y2 = y * y;
    t = y;
    for (k = 1; k < 80; k += 2) { s += t / k; t *= y2; }
    return 2.0 * s + e * 0.693147180559945309417232121458;
}
/* 1 - exp(-x) for 0 < x < 1: the alternating series x - x^2/2! + x^3/3! - ... */
// core: id=runtime.rt_sample.rt_hp_p cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: 1 - exp(-x) by a fixed 30-term series (no libm)
static RT_SM_COLD double rt_hp_p(double x) {
    double t = x, s = 0;
    int k;
    for (k = 1; k <= 30; k++) { s += t; t *= -x / (k + 1); }
    return s;
}
/* The sample threshold: an exponential with mean R (at least 1). */
// core: id=runtime.rt_sample.rt_hp_expo cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: an exponential sample threshold with mean rt_hp_rate; fixed xorshift64* seed, so a run is reproducible
static RT_SM_COLD int64_t rt_hp_expo(void) {
    double u = (double)((rt_hp_rand() >> 11) + 1) * (1.0 / 9007199254740992.0); /* (0, 1] */
    double v = -rt_hp_ln(u) * (double)rt_hp_rate;
    if (!(v >= 1.0)) return 1;
    if (v > 9.0e18) return INT64_MAX / 2;
    return (int64_t)v;
}
/* The size a block counts for: a block of 0 bytes counts as 1 (it is still an object). */
static inline uint64_t rt_hp_size(size_t n) { return n == 0 ? 1 : (uint64_t)n; }
/* The weight of an n-byte sample in objects: 1 when n >= R, else 1/(1-exp(-n/R)). */
// core: id=runtime.rt_sample.rt_hp_weight cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the weight of an n-byte sample in objects, 1/(1-exp(-n/R)) below the rate
static RT_SM_COLD double rt_hp_weight(size_t n) {
    uint64_t sz = rt_hp_size(n);
    double x;
    if (sz >= rt_hp_rate) return 1.0;
    x = (double)sz / (double)rt_hp_rate;
    return 1.0 / rt_hp_p(x);
}
/* Counts an allocation of n bytes: 1 when it is sampled. The counter is decremented by every allocation. */
// core: id=runtime.rt_sample.rt_hp_take cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the byte countdown of every allocation with the heap mode on; 1 when sampled
static RT_SM_COLD int rt_hp_take(size_t n) {
    uint64_t sz = rt_hp_size(n);
    if (sz >= rt_hp_rate) { rt_hp_left = rt_hp_expo(); return 1; }
    rt_hp_left -= (int64_t)sz;
    if (rt_hp_left > 0) return 0;
    rt_hp_left = rt_hp_expo();
    return 1;
}
/* The site id of a site slot (lane 020's table; 0 for the runtime and the zones, and without --alloc-profile). */
// core: id=runtime.rt_sample.rt_hp_site_slot cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the lane 020 site slot with --alloc-profile, else 0
static RT_SM_COLD uint32_t rt_hp_site_slot(void) {
#ifdef RT_ALLOC_PROFILE
    return rt_site_cur <= RT_NSITES ? rt_site_cur : 0;
#else
    return 0;
#endif
}
/* The arena key of an arena buffer: 0 when the block is not an arena buffer, else 1 + the arena's site slot (lane 020),
   or 1 without --alloc-profile. */
// core: id=runtime.rt_sample.rt_hp_arena_key cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the arena key of a block (1 + the arena's site slot with --alloc-profile)
static RT_SM_COLD uint32_t rt_hp_arena_key(void* a) {
    if (a == NULL) return 0;
#ifdef RT_ALLOC_PROFILE
    return 1 + ((rt_blk*)a - 1)->site;
#else
    return 1;
#endif
}
/* The entry for one sampled allocation: the logical stack of the running riverflow, the native pcs of the caller, and
   the site and arena keys. Returns the entry + 1, or 0 when the table or the pools are full (counted in run.dropped). */
// core: id=runtime.rt_sample.rt_hp_record cost=On alloc=no syscalls=0 hot=none tune=profile build only: a stack walk per sampled allocation; static tables only
static RT_SM_COLD uint32_t rt_hp_record(size_t n, uint32_t site, uint32_t arena) {
    uint32_t ids[RT_SM_DEPTH] = {0}, pcs_n = 0;
    uint64_t pcs[RT_SM_NATIVE] = {0};
    uint32_t nid = 0, np, i;
    int task = RT_SM_NONE, p;
    uint64_t h = 1469598103934665603ULL;
    double w = rt_hp_weight(n), bytes = (double)rt_hp_size(n) * w;
    rt_hp_ent* e = NULL;
    uint32_t idx = 0;
    if (rt_sm_running && rt_cur >= 0 && rt_cur < rt_ntasks) {
        task = RT_SM_KEY(rt_cur);
        nid = rt_sm_logical(rt_tasks[rt_cur], ids);
        rt_sm_seen(ids, nid);
    }
    np = (uint32_t)rt_os_here_walk(pcs, RT_SM_NATIVE);
    pcs_n = np;
    /* The key is the logical stack, the task, the site and the arena. The native pcs are not in it: without frame pointers
       they vary from one call to the next, and would split one site into many entries; an entry keeps the pcs of its first
       sample. */
    for (i = 0; i < nid; i++) h = (h ^ ids[i]) * 1099511628211ULL;
    h = (h ^ (uint64_t)(uint32_t)task) * 1099511628211ULL;
    h = (h ^ site) * 1099511628211ULL;
    h = (h ^ arena) * 1099511628211ULL;
    for (p = 0; p < RT_HP_HASH && e == NULL; p++) {
        uint32_t k = (uint32_t)((h + (uint64_t)p) & (RT_HP_HASH - 1));
        rt_hp_ent* c = &rt_hp_tab[k];
        if (!c->used) {
            if (rt_hp_nent >= RT_HP_HASH || rt_hp_nid + nid > RT_HP_IDPOOL || rt_hp_npc + pcs_n > RT_HP_PCPOOL) {
                rt_sm_dropped++;
                return 0;
            }
            c->used = 1;
            c->hash = h;
            c->nids = nid;
            c->npc = pcs_n;
            c->ido = rt_hp_nid;
            c->pco = rt_hp_npc;
            c->task = task;
            c->site = site;
            c->arena = arena;
            for (i = 0; i < nid; i++) rt_hp_id[rt_hp_nid + i] = ids[i];
            for (i = 0; i < pcs_n; i++) rt_hp_pc[rt_hp_npc + i] = pcs[i];
            rt_hp_nid += nid;
            rt_hp_npc += pcs_n;
            rt_hp_nent++;
            e = c;
            idx = k;
        } else if (c->hash == h && c->task == task && c->nids == nid && c->site == site && c->arena == arena) {
            int same = 1;
            uint32_t j;
            for (j = 0; j < nid && same; j++) same = rt_hp_id[c->ido + j] == ids[j];
            if (same) { e = c; idx = k; }
        }
    }
    if (e == NULL) { rt_sm_dropped++; return 0; }
    e->ao += w;
    e->as += bytes;
    e->io += w;
    e->is += bytes;
    rt_hp_inuse += bytes;
    rt_hp_nsamples++;
    return idx + 1;
}
/* The growth series: inuse_space at a dispatch, one point per decimated dispatch (as the live series). */
// core: id=runtime.rt_sample.rt_hp_grow_tick cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: one growth point per decimated dispatch; halves the series when full (amortized O1)
static RT_SM_COLD void rt_hp_grow_tick(void) {
    uint64_t s = rt_hp_gsince++;
    if (s % rt_hp_gstride != 0) return;
    if (rt_hp_gn == RT_HP_GROW) {
        int k;
        for (k = 0; k < RT_HP_GROW / 2; k++) rt_hp_grow[k] = rt_hp_grow[2 * k];
        rt_hp_gn = RT_HP_GROW / 2;
        rt_hp_gstride *= 2;
        if (s % rt_hp_gstride != 0) return;
    }
    rt_hp_grow[rt_hp_gn].d = rt_hp_disp;
    rt_hp_grow[rt_hp_gn].v = rt_hp_inuse;
    rt_hp_gn++;
}
/* Hooks of the allocator (declared in rt_pool.h). Each is called only with the heap mode on. */
// core: id=runtime.rt_sample.rt_hp_on_block cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the allocator hook with the heap mode on; a sampled block records its stack (rt_hp_record)
static RT_SM_COLD uint32_t rt_hp_on_block(void* blk, size_t n) {
    void* a = rt_hp_arena_pending;
    (void)blk;
    rt_hp_arena_pending = NULL;
    if (!rt_hp_take(n)) return 0;
    return rt_hp_record(n, rt_hp_site_slot(), rt_hp_arena_key(a));
}
// core: id=runtime.rt_sample.rt_hp_on_frame cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the frame allocation hook with the heap mode on; a sampled frame records its stack (rt_hp_record)
static RT_SM_COLD uint32_t rt_hp_on_frame(size_t n) {
    if (!rt_hp_take(n)) return 0;
    return rt_hp_record(n, rt_hp_site_slot(), 0);
}
static RT_SM_COLD void rt_hp_frame_mark(size_t* p, size_t n) { if (rt_hp_mode) p[0] |= (uint64_t)rt_hp_on_frame(n) << 32; }
static RT_SM_COLD void rt_hp_frame_unmark(size_t* p) { rt_hp_on_free_ent((uint32_t)(p[0] >> 32), (uint32_t)p[0]); free(p); }
static RT_SM_COLD void rt_hp_blk_mark(rt_blk* b, size_t n) { if (rt_hp_mode) b->hs = rt_hp_on_block(b, n); }
static RT_SM_COLD void rt_hp_blk_unmark(rt_blk* b) { rt_hp_on_free_ent(b->hs, b->size); b->hs = 0; }
// core: id=runtime.rt_sample.rt_hp_on_free_ent cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: a free of a sampled block or frame takes its weight off the in-use totals
static RT_SM_COLD void rt_hp_on_free_ent(uint32_t hs, size_t n) {
    rt_hp_ent* e;
    double w, bytes;
    if (hs == 0 || hs > RT_HP_HASH) return;
    e = &rt_hp_tab[hs - 1];
    w = rt_hp_weight(n);
    bytes = (double)rt_hp_size(n) * w;
    e->io -= w;
    e->is -= bytes;
    rt_hp_inuse -= bytes;
}

/* Hooks of the scheduler (rt_sched.h, rt_queue.h, rt_reactor.h). With the profiler off each costs one test. */
/* A frame that starts a run (a root, a spawn, an unwind): its run of its own function is 1. */
static inline rt_fhdr* rt_sm_root(rt_fhdr* f) { f->prun = 1; return f; }
// core: id=runtime.rt_sample.rt_sample_push cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only: the run of the same function on top of itself, exact (called by rt_push_child, before the push)
static RT_SM_COLD void rt_sample_push(rt_task* t, rt_fhdr* f) {
    int n;
    rt_fhdr* top;
    if (rt_sm_mode == 0) return;
    n = t->nframes;
    top = n >= 1 ? t->frames[n - 1] : NULL;
    f->prun = (top != NULL && top->fn == f->fn) ? top->prun + 1 : 1;
    if (f->fn >= 0 && f->fn < RT_NFN && (uint32_t)f->prun > rt_fn_run[f->fn]) rt_fn_run[f->fn] = (uint32_t)f->prun;
}
/* The number a channel prints as (rt_cnum in rt_queue.h, which comes after this file): from the record while it lives, from its tombstone after. */
static inline int64_t rt_bk_cnum(int ci) { return rt_chans[ci] == &rt_dead_chan ? rt_dead_tab[ci].num : rt_chans[ci]->num; }
/* The entry of (stack, riverflow, kind, channel): found, or made when there is room. Returns its index + 1, 0 when it does not fit. */
// core: id=runtime.rt_sample.rt_bk_entry cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: FNV-1a of the stack and a probe of at most RT_BK_PROBE slots of a static table, as rt_sm_add
static RT_SM_COLD uint32_t rt_bk_entry(const uint32_t* ids, uint32_t n, int task, int kind, int64_t chan) {
    uint64_t h = 1469598103934665603ULL;
    uint32_t i;
    int p;
    for (i = 0; i < n; i++) h = (h ^ ids[i]) * 1099511628211ULL;
    h = (h ^ (uint64_t)(uint32_t)task) * 1099511628211ULL;
    h = (h ^ (uint64_t)(unsigned)kind) * 1099511628211ULL;
    h = (h ^ (uint64_t)chan) * 1099511628211ULL;
    for (p = 0; p < RT_BK_PROBE; p++) {
        uint32_t k = (uint32_t)((h + (uint64_t)p) & (RT_BK_HASH - 1));
        rt_bk_ent* e = &rt_bk_tab[k];
        if (!e->used) {
            if (rt_bk_nid + n > RT_BK_IDPOOL) return 0;
            for (i = 0; i < n; i++) rt_bk_id[rt_bk_nid + i] = ids[i];
            e->hash = h;
            e->n = e->total = e->max = 0;
            e->chan = chan;
            e->ido = rt_bk_nid;
            e->nids = n;
            e->task = task;
            e->kind = (uint8_t)kind;
            rt_bk_nid += n;
            __asm__ volatile("" ::: "memory"); /* the entry is complete before a signal handler (the write) can see it used */
            e->used = 1;
            return k + 1;
        }
        if (e->hash == h && e->task == task && e->kind == kind && e->chan == chan && e->nids == n) {
            uint32_t j;
            int same = 1;
            for (j = 0; j < n && same; j++) same = rt_bk_id[e->ido + j] == ids[j];
            if (same) return k + 1;
        }
    }
    return 0;
}
/* The riverflow whose record is r was made runnable: its wait, if one is open, ends. */
// core: id=runtime.rt_sample.rt_bk_close cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only (CAIMAN_PROF=block): a few adds on the open entry and the record
static RT_SM_COLD void rt_bk_close(rt_rf_rec* r, uint64_t now) {
    uint64_t d = now >= r->bk_start ? now - r->bk_start : 0;
    r->bk_start = 0;
    r->bk_n++;
    r->bk_ns += d;
    rt_bk_events++;
    if (r->bk_ent != 0) {
        rt_bk_ent* e = &rt_bk_tab[r->bk_ent - 1];
        e->n++;
        e->total += d;
        if (d > e->max) e->max = d;
        r->bk_ent = 0;
    }
}
/* The riverflow t, which just stopped, opens a wait when its status is a wait status. r is its record, key its record key. */
// core: id=runtime.rt_sample.rt_bk_open cost=On alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only (CAIMAN_PROF=block): the logical stack (at most RT_SM_DEPTH ids) of the waiting riverflow, one entry lookup (rt_bk_entry), a few stores
static RT_SM_COLD void rt_bk_open(const rt_task* t, rt_rf_rec* r, int key, uint64_t now) {
    uint32_t ids[RT_SM_DEPTH];
    uint32_t n;
    int kind;
    int64_t chan = -1;
    switch (t->status) {
    case ST_WSEND: kind = RT_BK_SEND; chan = rt_bk_cnum(t->wait_arg); break;
    case ST_WRECV: kind = RT_BK_RECV; chan = rt_bk_cnum(t->wait_arg); break;
    case ST_WJOIN: case ST_WRACE: case ST_WALL: kind = RT_BK_JOIN; break;
    case ST_WFD: kind = t->wait_write ? RT_BK_FDW : RT_BK_FDR; break;
    default: return;
    }
    if (r->bk_start != 0) rt_bk_close(r, now); /* a wait that no enqueue closed (not seen on the default scheduler) ends here */
    if (key < 0) { rt_sm_dropped++; return; } /* riverflows past the table share a record: one open wait cannot be kept for each */
    n = rt_sm_logical(t, ids);
    r->bk_ent = rt_bk_entry(ids, n, key, kind, chan);
    if (r->bk_ent == 0) rt_sm_dropped++; /* the totals of the riverflow stay exact */
    __asm__ volatile("" ::: "memory");
    r->bk_start = now;
}
/* One event of the timeline (lane 402): the oldest is overwritten when the ring is full. */
// core: id=runtime.rt_sample.rt_tl_put cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only (CAIMAN_PROF=timeline): one 24-byte store into a static ring and a counter
static RT_SM_COLD void rt_tl_put(uint64_t now, int64_t task, int code, int chan) {
    rt_tl_ev* e = &rt_tl_ring[rt_tl_total & (RT_TL_N - 1)];
    e->t = now >= rt_sm_t0 ? now - rt_sm_t0 : 0;
    e->task = task;
    e->chan = chan;
    e->code = (uint8_t)code;
    __asm__ volatile("" ::: "memory"); /* the event is complete before a signal handler (the write) can count it */
    rt_tl_total++;
}
/* The code of the block event for the wait status of t (and the channel number for a recv or send), -1 when t is not waiting. */
// core: id=runtime.rt_sample.rt_tl_wait_code cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only (CAIMAN_PROF=timeline): a switch on the status of the riverflow, as rt_bk_open classifies a wait
static RT_SM_COLD int rt_tl_wait_code(const rt_task* t, int* chan) {
    *chan = -1;
    switch (t->status) {
    case ST_WSEND: *chan = (int)rt_bk_cnum(t->wait_arg); return RT_TL_BSEND;
    case ST_WRECV: *chan = (int)rt_bk_cnum(t->wait_arg); return RT_TL_BRECV;
    case ST_WJOIN: case ST_WRACE: case ST_WALL: return RT_TL_BJOIN;
    case ST_WFD: return t->wait_write ? RT_TL_BFDW : RT_TL_BFDR;
    default: return -1;
    }
}
/* The riverflow in slot i was made runnable: a wake when its status is still a wait status, else a ready (a spawn or a yield). */
// core: id=runtime.rt_sample.rt_tl_enq cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only (CAIMAN_PROF=timeline): the status test and one rt_tl_put (two for the seeded wake of a riverflow that just stopped)
static RT_SM_COLD void rt_tl_enq(int i, uint64_t now) {
    rt_task* t = rt_tasks[i];
    int ch, c;
    if (i < RT_SM_TASKS) {
        if (rt_tl_pend[i] == t->num + 1) return; /* the seeded pick enqueues again a riverflow that already has its ready or wake */
        rt_tl_pend[i] = t->num + 1;
    }
    c = rt_tl_wait_code(t, &ch);
    if (c < 0) { rt_tl_put(now, t->num, RT_TL_READY, -1); return; }
    /* The seeded scheduler (rt_sim_pick) makes the riverflow that just stopped runnable before rt_sample_switch_out could write its block: block, then wake. */
    if (rt_sm_running && i == rt_sm_open) rt_tl_put(now, rt_tl_open_num, c, ch);
    rt_tl_put(now, t->num, RT_TL_WAKE, -1);
}
/* The run of the riverflow t ends at now: a wait status writes a block, ST_DONE an end, ST_READY (a yield) nothing. */
// core: id=runtime.rt_sample.rt_tl_out cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only (CAIMAN_PROF=timeline): the status test and one rt_tl_put
static RT_SM_COLD void rt_tl_out(const rt_task* t, uint64_t now) {
    int ch, c = rt_tl_wait_code(t, &ch);
    if (c < 0) {
        if (t->status != ST_DONE) return;
        c = RT_TL_END;
    }
    rt_tl_put(now, rt_tl_open_num, c, ch);
}
// core: id=runtime.rt_sample.rt_sample_enqueue cost=O1 alloc=no syscalls=1 hot=cg-produce,cg-fetch tune=profile build only (called only when CAIMAN_PROF_TIMING is on)
static RT_SM_COLD void rt_sample_enqueue(int i) {
    rt_rf_rec* r = rt_sm_rec(RT_SM_KEY(i));
    uint64_t now = rt_sm_now();
    r->enq_ns = now;
    if (rt_tl_on) rt_tl_enq(i, now);
    if (r->bk_start != 0) { rt_bk_close(r, now); return; }
    /* The riverflow that just blocked is made runnable before rt_sample_switch_out could open its wait (the seeded scheduler
       picks it again at once, rt_sim_pick): the wait is empty, but it happened and the trace has its line. */
    if ((rt_sm_mode & RT_SM_BLOCK_BIT) && rt_sm_running && i == rt_sm_open && i >= 0 && i < rt_ntasks && rt_tasks[i]->status >= ST_WSEND && rt_tasks[i]->status <= ST_WFD) {
        rt_bk_open(rt_tasks[i], r, RT_SM_KEY(i), now);
        if (r->bk_start != 0) rt_bk_close(r, now);
    }
}
// core: id=runtime.rt_sample.rt_sample_switch_out cost=O1 alloc=no syscalls=1 hot=none tune=profile build only: run time and frame bytes of the open riverflow run, which ends here (dispatch of the next one, idle wait, write)
static RT_SM_COLD void rt_sample_switch_out(void) {
    rt_rf_rec* r;
    rt_task* t;
    uint64_t now, d, fb = 0;
    int k, i = rt_sm_open;
    if (rt_sm_mode == 0 || !rt_sm_running) return;
    rt_sm_running = 0;
    if (i < 0 || i >= rt_ntasks) return;
    t = rt_tasks[i];
    r = rt_sm_rec(rt_sm_open_key);
    if (rt_sm_timing != 0) {
        now = rt_sm_now();
        d = now >= r->run_start ? now - r->run_start : 0;
        r->run_total += d;
        if (d > r->run_max) r->run_max = d;
        if (rt_sm_mode & RT_SM_BLOCK_BIT) rt_bk_open(t, r, rt_sm_open_key, now); /* the riverflow stopped: a wait status opens a wait */
        if (rt_tl_on) rt_tl_out(t, now);
    }
    for (k = 0; k < t->nframes; k++) {
        rt_fhdr* f = t->frames[k];
        if (f != NULL && f->fn >= 0 && f->fn < RT_NFN) fb += rt_fn_tab[f->fn].fsz;
    }
    if (fb > r->fb_peak) r->fb_peak = fb;
    if ((uint32_t)t->nframes > r->nframes_max) r->nframes_max = (uint32_t)t->nframes;
}
// core: id=runtime.rt_sample.rt_sample_switch_in cost=O1 alloc=no syscalls=1 hot=cg-produce,cg-fetch tune=profile build only: dispatches and queue wait (called inside the stats branch of rt_dispatch)
static RT_SM_COLD void rt_sample_switch_in(int i) {
    rt_rf_rec* r;
    uint64_t now;
    if (rt_sm_mode == 0) return;
    rt_sample_switch_out(); /* the run of the riverflow that was running ends where the next one starts */
    if (rt_hp_mode) { rt_hp_disp++; rt_hp_grow_tick(); }
    r = rt_sm_rec(RT_SM_KEY(i));
    r->dispatches++;
    if (rt_sm_timing != 0) {
        now = rt_sm_now();
        if (r->enq_ns != 0 && now >= r->enq_ns) {
            uint64_t w = now - r->enq_ns;
            uint32_t b;
            r->qw_total += w;
            if (w > r->qw_max) r->qw_max = w;
            r->qw_n++;
            if (w < 128) b = (uint32_t)w; /* the bucket of rt_bench_bucket (rt_bench_rate.h is not in a profile build) */
            else { int e = 63 - __builtin_clzll(w); b = 128 + (uint32_t)(e - 7) * 64 + (uint32_t)((w >> (e - 6)) - 64); }
            rt_sm_qw_hist[b]++;
        }
        r->run_start = now;
        if (rt_tl_on) {
            rt_tl_open_num = rt_tasks[i]->num;
            if (i < RT_SM_TASKS) rt_tl_pend[i] = 0;
            rt_tl_put(now, rt_tl_open_num, RT_TL_DISPATCH, -1);
        }
    }
    r->enq_ns = 0;
    r->name = rt_tasks[i]->name; /* kept: the record of a finished riverflow is freed */
    rt_sm_open = i;
    rt_sm_open_key = RT_SM_KEY(i);
    rt_sm_running = 1;
}
// core: id=runtime.rt_sample.rt_sample_wait cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: marks the scheduler's descriptor wait for the idle sample
static inline void rt_sample_wait(int on) {
    if (__builtin_expect(rt_sm_mode != 0, 0)) {
        rt_sm_in_wait = on;
        if (on) rt_sample_switch_out(); /* the scheduler goes idle: the run that was open ends */
    }
}

/* ----- the profile writer: write(2) and a small static buffer only ----- */
static char rt_sm_buf[8192];
static size_t rt_sm_bn = 0;
static int rt_sm_fd = -1;

// core: id=runtime.rt_sample.rt_sm_flush cost=syscall alloc=no syscalls=1 hot=none tune=profile build only: write(2) of the 8 KiB static buffer; loops over partial writes and EINTR
static RT_SM_COLD void rt_sm_flush(void) {
    size_t off = 0;
    if (rt_sm_fd < 0) { rt_sm_bn = 0; return; }
    while (off < rt_sm_bn) {
        int64_t w = rt_os_write(rt_sm_fd, rt_sm_buf + off, rt_sm_bn - off);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            rt_sm_fd = -1;
            break;
        }
        off += (size_t)w;
    }
    rt_sm_bn = 0;
}
// core: id=runtime.rt_sample.rt_sm_raw cost=On alloc=no syscalls=0 hot=none tune=profile build only: appends n bytes to the 8 KiB static buffer; rt_sm_flush (write(2)) when it is full
static RT_SM_COLD void rt_sm_raw(const char* s, size_t n) {
    size_t i;
    if (rt_sm_bn + n > sizeof rt_sm_buf) rt_sm_flush();
    if (n > sizeof rt_sm_buf) {
        for (i = 0; i < n; i++) { rt_sm_buf[0] = s[i]; rt_sm_bn = 1; rt_sm_flush(); }
        return;
    }
    memcpy(rt_sm_buf + rt_sm_bn, s, n);
    rt_sm_bn += n;
}
static RT_SM_COLD void rt_sm_s(const char* s) { rt_sm_raw(s, strlen(s)); }
// core: id=runtime.rt_sample.rt_sm_u cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: decimal digits into the profile buffer
static RT_SM_COLD void rt_sm_u(uint64_t v) {
    char d[24];
    int m = 0;
    do { d[m++] = (char)('0' + v % 10); v /= 10; } while (v > 0);
    while (m > 0) rt_sm_raw(&d[--m], 1);
}
// core: id=runtime.rt_sample.rt_sm_i cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: a signed decimal into the profile buffer
static RT_SM_COLD void rt_sm_i(int64_t v) {
    if (v < 0) { rt_sm_raw("-", 1); rt_sm_u((uint64_t)(-(v + 1)) + 1); }
    else rt_sm_u((uint64_t)v);
}
// core: id=runtime.rt_sample.rt_sm_hex cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: 0x and 16 hex digits into the profile buffer
static RT_SM_COLD void rt_sm_hex(uint64_t v) {
    static const char hx[] = "0123456789abcdef";
    char d[18];
    int k;
    d[0] = '0';
    d[1] = 'x';
    for (k = 0; k < 16; k++) d[17 - k] = hx[(v >> (4 * k)) & 15];
    rt_sm_raw(d, sizeof d);
}
// core: id=runtime.rt_sample.rt_sm_esc cost=On alloc=no syscalls=0 hot=none tune=profile build only: JSON escape of a C string into the profile buffer
static RT_SM_COLD void rt_sm_esc(const char* s) {
    if (s == NULL) s = "";
    for (; *s != 0; s++) {
        unsigned char c = (unsigned char)*s;
        if (c == '"' || c == '\\') { rt_sm_raw("\\", 1); rt_sm_raw((const char*)&c, 1); }
        else if (c < 0x20) { rt_sm_s("\\u00"); rt_sm_raw(&"0123456789abcdef"[c >> 4], 1); rt_sm_raw(&"0123456789abcdef"[c & 15], 1); }
        else rt_sm_raw((const char*)&c, 1);
    }
}
// core: id=runtime.rt_sample.rt_sm_str cost=On alloc=no syscalls=0 hot=none tune=profile build only: a quoted JSON string into the profile buffer
static RT_SM_COLD void rt_sm_str(const char* s) {
    rt_sm_raw("\"", 1);
    rt_sm_esc(s);
    rt_sm_raw("\"", 1);
}
// core: id=runtime.rt_sample.rt_sm_ids cost=On alloc=no syscalls=0 hot=none tune=profile build only: a JSON array of function ids into the profile buffer
static RT_SM_COLD void rt_sm_ids(const uint32_t* ids, uint32_t n) {
    uint32_t i;
    rt_sm_raw("[", 1);
    for (i = 0; i < n; i++) { if (i > 0) rt_sm_raw(",", 1); rt_sm_u(ids[i]); }
    rt_sm_raw("]", 1);
}
// core: id=runtime.rt_sample.rt_sm_pcs cost=On alloc=no syscalls=0 hot=none tune=profile build only: a JSON array of hex pcs into the profile buffer
static RT_SM_COLD void rt_sm_pcs(const uint64_t* pcs, uint32_t n) {
    uint32_t i;
    rt_sm_raw("[", 1);
    for (i = 0; i < n; i++) { if (i > 0) rt_sm_raw(",", 1); rt_sm_raw("\"", 1); rt_sm_hex(pcs[i]); rt_sm_raw("\"", 1); }
    rt_sm_raw("]", 1);
}
/* A value of the heap: the scaled estimate, rounded to an integer (0 for a negative or NaN residue of a free). */
// core: id=runtime.rt_sample.rt_sm_val cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: a heap estimate rounded to an integer (0 for a negative or NaN residue)
static RT_SM_COLD void rt_sm_val(double v) {
    uint64_t u;
    if (!(v > 0)) u = 0;
    else if (v >= 1.8e19) u = UINT64_MAX;
    else u = (uint64_t)(v + 0.5);
    rt_sm_u(u);
}
/* The arena of a heap sample: "" for a block that is not an arena buffer; else the arena's site ("func file:line") with
   --alloc-profile, "(arena)" without it. */
// core: id=runtime.rt_sample.rt_sm_arena_name cost=On alloc=no syscalls=0 hot=none tune=profile build only: the arena of a heap sample as a JSON string (its site with --alloc-profile)
static RT_SM_COLD void rt_sm_arena_name(uint32_t a) {
    if (a == 0) { rt_sm_s("\"\""); return; }
    rt_sm_raw("\"", 1);
#ifdef RT_ALLOC_PROFILE
    if (a >= 2 && a - 1 <= RT_NSITES) {
        const rt_site_info* si = &rt_site_tab[a - 2];
        rt_sm_esc(si->func);
        rt_sm_s(" ");
        rt_sm_esc(si->file);
        rt_sm_s(":");
        rt_sm_i(si->line);
    } else
#endif
    rt_sm_esc("(arena)");
    rt_sm_raw("\"", 1);
}
/* The site id of a heap sample (lane 020's id of the site; 0 for none). */
// core: id=runtime.rt_sample.rt_sm_site_id cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the lane 020 site id of a heap sample (0 for none)
static RT_SM_COLD uint64_t rt_sm_site_id(uint32_t slot) {
#ifdef RT_ALLOC_PROFILE
    return (slot >= 1 && slot <= RT_NSITES) ? rt_site_tab[slot - 1].id : 0;
#else
    (void)slot;
    return 0;
#endif
}
// core: id=runtime.rt_sample.rt_sm_hp_table cost=On alloc=no syscalls=0 hot=none tune=profile build only: the heap table as JSON, linear in RT_HP_HASH slots; rt_sm_flush writes each full 8 KiB
static RT_SM_COLD void rt_sm_hp_table(void) {
    uint32_t i, first = 1;
    for (i = 0; i < RT_HP_HASH; i++) {
        const rt_hp_ent* e = &rt_hp_tab[i];
        if (!e->used) continue;
        if (!first) rt_sm_raw(",", 1);
        first = 0;
        rt_sm_s("\n{\"s\":");
        rt_sm_ids(&rt_hp_id[e->ido], e->nids);
        rt_sm_s(",\"pc\":");
        rt_sm_pcs(&rt_hp_pc[e->pco], e->npc);
        rt_sm_s(",\"site\":");
        rt_sm_u(rt_sm_site_id(e->site));
        rt_sm_s(",\"arena\":");
        rt_sm_arena_name(e->arena);
        rt_sm_s(",\"t\":");
        rt_sm_i(e->task);
        rt_sm_s(",\"alloc_objects\":");
        rt_sm_val(e->ao);
        rt_sm_s(",\"alloc_space\":");
        rt_sm_val(e->as);
        rt_sm_s(",\"inuse_objects\":");
        rt_sm_val(e->io);
        rt_sm_s(",\"inuse_space\":");
        rt_sm_val(e->is);
        rt_sm_s("}");
    }
}
/* The growth series, with the final point (the total at the write) when the last point is an earlier dispatch. */
// core: id=runtime.rt_sample.rt_sm_hp_growth cost=On alloc=no syscalls=0 hot=none tune=profile build only: the growth series as JSON, plus the final point at the write
static RT_SM_COLD void rt_sm_hp_growth(void) {
    int i, first = 1;
    for (i = 0; i < rt_hp_gn; i++) {
        if (!first) rt_sm_raw(",", 1);
        first = 0;
        rt_sm_s("\n{\"dispatch\":");
        rt_sm_u(rt_hp_grow[i].d);
        rt_sm_s(",\"inuse_space\":");
        rt_sm_val(rt_hp_grow[i].v);
        rt_sm_s("}");
    }
    if (rt_hp_mode && (rt_hp_gn == 0 || rt_hp_grow[rt_hp_gn - 1].d != rt_hp_disp)) {
        if (!first) rt_sm_raw(",", 1);
        rt_sm_s("\n{\"dispatch\":");
        rt_sm_u(rt_hp_disp);
        rt_sm_s(",\"inuse_space\":");
        rt_sm_val(rt_hp_inuse);
        rt_sm_s("}");
    }
}
/* The waits still open at the write, charged up to `end` into rt_bk_xn, rt_bk_xns and rt_bk_xmax (per entry); nothing else is
   changed, so a write from SIGUSR1 leaves the waits open and the run goes on. Returns how many waits are open. */
// core: id=runtime.rt_sample.rt_bk_pending cost=On alloc=no syscalls=0 hot=none tune=profile build only: one pass over the riverflow records and the entry table at a write
static RT_SM_COLD uint64_t rt_bk_pending(uint64_t end) {
    uint64_t open = 0;
    int i;
    memset(rt_bk_xn, 0, sizeof rt_bk_xn);
    memset(rt_bk_xns, 0, sizeof rt_bk_xns);
    memset(rt_bk_xmax, 0, sizeof rt_bk_xmax);
    for (i = -1; i < RT_SM_TASKS; i++) {
        const rt_rf_rec* r = rt_sm_rec(i);
        uint64_t d;
        if (r->bk_start == 0) continue;
        d = end >= r->bk_start ? end - r->bk_start : 0;
        open++;
        if (r->bk_ent != 0) {
            uint32_t k = r->bk_ent - 1;
            rt_bk_xn[k]++;
            rt_bk_xns[k] += d;
            if (d > rt_bk_xmax[k]) rt_bk_xmax[k] = d;
        }
    }
    return open;
}
// core: id=runtime.rt_sample.rt_sm_bk_table cost=On alloc=no syscalls=0 hot=none tune=profile build only: the block table as JSON, linear in RT_BK_HASH slots (rt_bk_pending ran first); rt_sm_flush writes each full 8 KiB
static RT_SM_COLD void rt_sm_bk_table(void) {
    uint32_t i, first = 1;
    for (i = 0; i < RT_BK_HASH; i++) {
        const rt_bk_ent* e = &rt_bk_tab[i];
        uint64_t n = e->n + rt_bk_xn[i], max = e->max > rt_bk_xmax[i] ? e->max : rt_bk_xmax[i];
        if (!e->used || n == 0) continue;
        if (!first) rt_sm_raw(",", 1);
        first = 0;
        rt_sm_s("\n{\"s\":");
        rt_sm_ids(&rt_bk_id[e->ido], e->nids);
        rt_sm_s(",\"kind\":");
        rt_sm_s(rt_bk_kind_name[e->kind]);
        rt_sm_s(",\"chan\":");
        rt_sm_i(e->chan);
        rt_sm_s(",\"n\":");
        rt_sm_u(n);
        rt_sm_s(",\"ns\":");
        rt_sm_u(e->total + rt_bk_xns[i]);
        rt_sm_s(",\"max_ns\":");
        rt_sm_u(max);
        rt_sm_s(",\"t\":");
        rt_sm_i(e->task);
        rt_sm_s("}");
    }
}
// core: id=runtime.rt_sample.rt_sm_table cost=On alloc=no syscalls=0 hot=none tune=profile build only: one stack table (cpu or wall) as JSON, linear in RT_SM_HASH slots; rt_sm_flush writes each full 8 KiB
static RT_SM_COLD void rt_sm_table(int kind) {
    uint32_t i, first = 1;
    for (i = 0; i < RT_SM_HASH; i++) {
        const rt_sm_ent* e = &rt_sm_tab[kind][i];
        if (!e->used) continue;
        if (!first) rt_sm_raw(",", 1);
        first = 0;
        rt_sm_s("\n{\"s\":");
        rt_sm_ids(&rt_sm_id[e->ido], e->nids);
        rt_sm_s(",\"pc\":");
        rt_sm_pcs(&rt_sm_pc[e->pco], e->npc);
        rt_sm_s(",\"n\":");
        rt_sm_u(e->count);
        rt_sm_s(",\"t\":");
        rt_sm_i(e->task);
        rt_sm_s("}");
    }
}

/* Appends the decimal digits of v at p; returns the end. Two digits a step (the write of a full ring is most of the cost of the mode). */
// core: id=runtime.rt_sample.rt_tl_dec cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: up to 20 digits into the caller's buffer, two digits a division, no call per digit
static RT_SM_COLD char* rt_tl_dec(char* p, uint64_t v) {
    static const char two[] = "00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";
    char d[24], *q = d + 24, *e = d + 24;
    while (v >= 100) {
        unsigned r = (unsigned)(v % 100);
        v /= 100;
        q -= 2;
        q[0] = two[2 * r];
        q[1] = two[2 * r + 1];
    }
    if (v >= 10) { q -= 2; q[0] = two[2 * v]; q[1] = two[2 * v + 1]; }
    else *--q = (char)('0' + v);
    while (q < e) *p++ = *q++;
    return p;
}
/* The timeline as the value of the key `timeline` (lane 402): the newest events in time order, oldest first. */
// core: id=runtime.rt_sample.rt_tl_table cost=On alloc=no syscalls=1 hot=none tune=profile build only: linear in the kept events (at most RT_TL_N); one line of at most 80 bytes per event, rt_sm_flush writes each full 8 KiB
static RT_SM_COLD void rt_tl_table(void) {
    uint64_t total = rt_tl_total, kept = total < RT_TL_N ? total : RT_TL_N, k;
    rt_sm_s(",\"timeline\":{\"capacity\":");
    rt_sm_u(RT_TL_N);
    rt_sm_s(",\"total\":");
    rt_sm_u(total);
    rt_sm_s(",\"kept\":");
    rt_sm_u(kept);
    rt_sm_s(",\"dropped\":");
    rt_sm_u(total - kept);
    rt_sm_s(",\"events\":[");
    for (k = total - kept; k < total; k++) {
        const rt_tl_ev* e = &rt_tl_ring[k & (RT_TL_N - 1)];
        char* p;
        if (sizeof rt_sm_buf - rt_sm_bn < 96) rt_sm_flush(); /* a line is at most 80 bytes: it is built in place in the profile buffer */
        p = rt_sm_buf + rt_sm_bn;
        if (k > total - kept) *p++ = ',';
        *p++ = '\n';
        *p++ = '[';
        p = rt_tl_dec(p, e->t);
        *p++ = ',';
        p = rt_tl_dec(p, (uint64_t)e->task); /* a riverflow number is never negative */
        *p++ = ',';
        p = rt_tl_dec(p, e->code);
        *p++ = ',';
        if (e->chan < 0) { *p++ = '-'; *p++ = '1'; }
        else p = rt_tl_dec(p, (uint64_t)e->chan);
        *p++ = ']';
        rt_sm_bn = (size_t)(p - rt_sm_buf);
    }
    rt_sm_s("]}");
}
/* Writes the profile file (format v1) with write(2): the final write (fin: exit and SIGTERM) stops both timers, closes the open run and
   writes the path in place; a snapshot (lane 403, SIGUSR1) only reads the profiler's state, writes `<path>.tmp` whole and renames it over
   the path, so a reader sees the previous snapshot or this one and never a part. The open run's elapsed time is added to what is printed
   for its riverflow, not to the record.
   Each function here (rt_sm_emit_run, rt_sm_emit, rt_sample_write, rt_sample_snapshot) has its own `// core:` line and a row in
   bench/core_baselines.json (lane 909 added the three that lane 403 could not). */
// core: id=runtime.rt_sample.rt_sm_emit_run cost=syscall alloc=no syscalls=4 hot=none tune=profile build only: the profile write (write(2) only, from the static tables)
static RT_SM_COLD void rt_sm_emit_run(int fin) {
    int i, atomic, wfd;
    uint64_t end, nopen = 0, ext = 0;
    int ext_key = -3; /* the record that gets `ext` added to its printed run time: the open run of a snapshot (-3: none) */
    if (!fin) rt_sm_snap_pending = 0; /* this write answers every request made before it started */
    if (rt_sm_mode == 0) return;
    if (!fin && rt_sm_final_done) return;
    if (rt_sm_busy) { /* a write is running and this call interrupted it (a signal handler): the final write is deferred, not dropped */
        if (fin) rt_sm_final_req = 1;
        return;
    }
    rt_sm_busy = 1;
    if (fin) {
        rt_sm_final_done = 1;
        rt_os_prof_stop();
#if RT_ASAN
        if (!rt_sm_deferred_run) /* after a deferred SIGTERM the real-time timer is the exit guard, not the wall sampler */
#endif
        rt_os_wall_stop();
        rt_sample_switch_out(); /* closes the run of the riverflow that is running now (its run time and frame bytes) */
    }
    atomic = !fin && rt_sm_tmp_ok;
    rt_sm_fd = rt_os_open(atomic ? rt_sm_tmp : rt_sm_path, RT_OS_OPEN_WRITE_TRUNC);
    if (rt_sm_fd < 0 && atomic) { /* no temporary file (a directory that takes only the one name, a special file): write in place */
        atomic = 0;
        rt_sm_fd = rt_os_open(rt_sm_path, RT_OS_OPEN_WRITE_TRUNC);
    }
    if (rt_sm_fd < 0) {
        static const char lost[] = "caiman: final_lost: the profile path cannot be opened\n";
        if (fin && rt_os_write(2, lost, sizeof lost - 1) < 0) { /* nothing to report it to */ }
        rt_sm_busy = 0;
        return;
    }
#ifdef RT_SM_TEST_WRITE_DELAY_MS
    /* Test only (lane 474, prototype/tests/profile_live.rs): holds a snapshot write open between the open of the temporary file and the
       rename, so a SIGTERM can land inside it without host load. Set by -D on the gcc command line of that test; no other build has it. */
    if (!fin) { /* a wait on the monotonic clock (not a sleep: a signal handler that returns does not cut it short, and the platform names stay in runtime/os/) */
        uint64_t until = rt_sm_now() + (uint64_t)RT_SM_TEST_WRITE_DELAY_MS * 1000000ull;
        while (rt_sm_now() < until) { }
    }
#endif
#ifdef RT_ALLOC_TEST_FINAL_WRITE_DELAY_MS
    if (fin) RT_ALLOC_TEST_FINAL_WRITE_DELAY();
#endif
    wfd = rt_sm_fd; /* kept: a write error in the middle of the file clears rt_sm_fd, and the descriptor must still be closed */
    if (!fin) rt_sm_snapshots++;
    rt_sm_bn = 0;
    end = rt_sm_now();
    if (!fin && rt_sm_running && rt_sm_timing != 0 && rt_sm_open >= 0 && rt_sm_open < rt_ntasks) {
        const rt_rf_rec* o = rt_sm_rec(rt_sm_open_key);
        ext_key = rt_sm_open_key;
        ext = end >= o->run_start ? end - o->run_start : 0;
    }
    if (rt_sm_mode & RT_SM_BLOCK_BIT) nopen = rt_bk_pending(end);
    rt_sm_s("{\"format\":\"caiman-prof\",\"version\":1,\"program\":");
    rt_sm_str(RT_PROF_PROGRAM);
    rt_sm_s(",\"build\":{\"profile\":\"profile\",\"alloc_sites\":");
#ifdef RT_ALLOC_PROFILE
    rt_sm_s("true");
#else
    rt_sm_s("false");
#endif
    rt_sm_s("},\"run\":{\"modes\":[");
    {
        int first = 1;
        if (rt_sm_started & 1) { rt_sm_s("\"cpu\""); first = 0; }
        if (rt_sm_started & 2) { if (!first) rt_sm_raw(",", 1); rt_sm_s("\"wall\""); first = 0; }
        if (rt_sm_started & RT_SM_HEAP_BIT) { if (!first) rt_sm_raw(",", 1); rt_sm_s("\"heap\""); first = 0; }
        if (rt_sm_started & RT_SM_BLOCK_BIT) { if (!first) rt_sm_raw(",", 1); rt_sm_s("\"block\""); first = 0; }
        if (rt_sm_started & RT_SM_TL_BIT) { if (!first) rt_sm_raw(",", 1); rt_sm_s("\"timeline\""); }
    }
    rt_sm_s("],\"unavailable\":[");
    {
        int first = 1;
        if ((rt_sm_mode & 1) && !(rt_sm_started & 1)) { rt_sm_s("\"cpu\""); first = 0; }
        if ((rt_sm_mode & 2) && !(rt_sm_started & 2)) { if (!first) rt_sm_raw(",", 1); rt_sm_s("\"wall\""); }
    }
    rt_sm_s("],\"hz\":");
    rt_sm_u(rt_sm_hz);
    rt_sm_s(",\"heap_rate\":");
    rt_sm_u(rt_hp_mode ? rt_hp_rate : 0);
    rt_sm_s(",\"timing\":");
    rt_sm_s(rt_sm_timing != 0 ? "true" : "false");
    rt_sm_s(",\"start_ns\":0,\"duration_ns\":");
    rt_sm_u(end - rt_sm_t0);
    rt_sm_s(",\"dropped\":");
    rt_sm_u(rt_sm_dropped);
    rt_sm_s(",\"cpu_samples\":");
    rt_sm_u(rt_sm_cpu_n);
    rt_sm_s(",\"wall_ticks\":");
    rt_sm_u(rt_sm_wall_n);
    if (rt_sm_mode & RT_SM_BLOCK_BIT) {
        rt_sm_s(",\"block_events\":");
        rt_sm_u(rt_bk_events + nopen);
        rt_sm_s(",\"block_open\":");
        rt_sm_u(nopen);
    }
    rt_sm_s(",\"qw_hist\":["); /* lane 399: [bucket, count] pairs of the queue waits, nonzero buckets only */
    {
        int first = 1;
        for (i = 0; i < RT_SM_QW_NB; i++) {
            if (rt_sm_qw_hist[i] == 0) continue;
            if (!first) rt_sm_raw(",", 1);
            first = 0;
            rt_sm_s("[");
            rt_sm_u((uint64_t)i);
            rt_sm_s(",");
            rt_sm_u(rt_sm_qw_hist[i]);
            rt_sm_s("]");
        }
    }
    rt_sm_s("]");
    rt_sm_s(",\"snapshots\":"); /* lane 403: which snapshot this is (this one included), whether it is the last write, and how it was written */
    rt_sm_u(rt_sm_snapshots);
    rt_sm_s(fin ? ",\"final\":true" : ",\"final\":false");
    rt_sm_s(atomic ? ",\"atomic\":true" : ",\"atomic\":false");
    rt_sm_s(",\"snapshot_lost_ticks\":");
    rt_sm_u(rt_sm_snap_lost);
    rt_sm_s("},\"binary\":{\"path\":");
    rt_sm_str(rt_argc > 0 && rt_argv != NULL ? rt_argv[0] : "");
    rt_sm_s(",\"anchor\":\"");
    rt_sm_hex((uint64_t)(uintptr_t)rt_prof_anchor);
    rt_sm_s("\"},\"functions\":[");
    for (i = 0; i < RT_NFN; i++) {
        if (i > 0) rt_sm_raw(",", 1);
        rt_sm_s("\n{\"id\":");
        rt_sm_u((uint64_t)i);
        rt_sm_s(",\"name\":");
        rt_sm_str(rt_fn_tab[i].name);
        rt_sm_s(",\"cname\":");
        rt_sm_str(rt_fn_tab[i].cname);
        rt_sm_s(",\"file\":");
        rt_sm_str(rt_fn_tab[i].file);
        rt_sm_s(",\"line\":");
        rt_sm_i(rt_fn_tab[i].line);
        rt_sm_s(",\"pkg\":");
        rt_sm_str(rt_fn_tab[i].pkg);
        rt_sm_s(",\"kind\":\"caiman\",\"maxdepth_run\":");
        rt_sm_u(rt_fn_run[i]);
        rt_sm_s(",\"maxdepth_seen\":");
        rt_sm_u(rt_fn_seen[i]);
        rt_sm_s("}");
    }
    for (i = 0; i < rt_syn_n; i++) {
        rt_sm_raw(",", 1);
        rt_sm_s("\n{\"id\":");
        rt_sm_u((uint64_t)(RT_NFN + i));
        rt_sm_s(",\"name\":");
        rt_sm_str(rt_syn_tab[i].name);
        rt_sm_s(",\"cname\":\"\",\"file\":\"\",\"line\":0,\"pkg\":\"\",\"kind\":\"synthetic\",\"maxdepth_run\":0,\"maxdepth_seen\":0}");
    }
    rt_sm_s("],\"cpu\":[");
    rt_sm_table(RT_SK_CPU);
    rt_sm_s("],\"wall\":[");
    rt_sm_table(RT_SK_WALL);
    rt_sm_s("],\"heap\":{\"rate\":");
    rt_sm_u(rt_hp_mode ? rt_hp_rate : 0);
    rt_sm_s(",\"samples\":[");
    if (rt_hp_mode) rt_sm_hp_table();
    rt_sm_s("],\"growth\":[");
    if (rt_hp_mode) rt_sm_hp_growth();
    rt_sm_s("]}");
    if (rt_sm_mode & RT_SM_BLOCK_BIT) {
        rt_sm_s(",\"block\":[");
        rt_sm_bk_table();
        rt_sm_s("]");
    }
    if (rt_tl_on) rt_tl_table();
    rt_sm_s(",\"riverflows\":[");
    {
        int first = 1;
        for (i = -1; i < RT_SM_TASKS; i++) {
            const rt_rf_rec* r = rt_sm_rec(i);
            if (!(r->dispatches || r->blocked_ticks || r->cpu_samples || r->qw_n || r->bk_n || r->bk_start)) continue;
            if (!first) rt_sm_raw(",", 1);
            first = 0;
            rt_sm_s("\n{\"id\":");
            rt_sm_i(i);
            rt_sm_s(",\"name\":");
            rt_sm_str(r->name != NULL ? r->name : (i < 0 ? "(many)" : ""));
            rt_sm_s(",\"dispatches\":");
            rt_sm_u(r->dispatches);
            rt_sm_s(",\"cpu_samples\":");
            rt_sm_u(r->cpu_samples);
            rt_sm_s(",\"blocked_ticks\":");
            rt_sm_u(r->blocked_ticks);
            rt_sm_s(",\"run_ns_total\":");
            rt_sm_u(r->run_total + (i == ext_key ? ext : 0));
            rt_sm_s(",\"run_ns_max\":");
            rt_sm_u(i == ext_key && ext > r->run_max ? ext : r->run_max);
            rt_sm_s(",\"queue_wait_ns_total\":");
            rt_sm_u(r->qw_total);
            rt_sm_s(",\"queue_wait_ns_max\":");
            rt_sm_u(r->qw_max);
            rt_sm_s(",\"queue_wait_n\":");
            rt_sm_u(r->qw_n);
            rt_sm_s(",\"frame_bytes_peak\":");
            rt_sm_u(r->fb_peak);
            rt_sm_s(",\"nframes_max\":");
            rt_sm_u(r->nframes_max);
            if (rt_sm_mode & RT_SM_BLOCK_BIT) {
                uint64_t open = r->bk_start != 0, d = open && end >= r->bk_start ? end - r->bk_start : 0;
                rt_sm_s(",\"blocked_n\":");
                rt_sm_u(r->bk_n + open);
                rt_sm_s(",\"blocked_ns_total\":");
                rt_sm_u(r->bk_ns + d);
            }
            rt_sm_s("}");
        }
    }
    rt_sm_s("],\"live_tasks\":[");
    for (i = 0; i < rt_sm_live_n; i++) {
        if (i > 0) rt_sm_raw(",", 1);
        rt_sm_s("{\"t_ns\":");
        rt_sm_u(rt_sm_live[i].t);
        rt_sm_s(",\"live\":");
        rt_sm_u(rt_sm_live[i].live);
        rt_sm_s("}");
    }
    rt_sm_s("]}\n");
    {
        rt_sm_flush();
        rt_os_close(wfd);
        /* A write error clears rt_sm_fd (rt_sm_flush): the temporary file is partial then and stays unrenamed, so the previous snapshot stays. */
        if (atomic && rt_sm_fd >= 0) rt_os_rename(rt_sm_tmp, rt_sm_path);
    }
    rt_sm_fd = -1;
    rt_sm_busy = 0;
}
/* Lane 474 (B-1663): SIGTERM (rt_on_sigterm) that lands while a snapshot write runs (SIGUSR1 handler, or the tick that writes a pending
   snapshot) finds rt_sm_busy; its rt_sample_write sets rt_sm_final_req and the handler returns instead of ending the process. The write it
   interrupted finishes its rename here, then this runs the final write, and the process ends as the handler would have ended it (an
   AddressSanitizer build leaves that to the safe point and keeps the exit guard the handler armed, so its final write does not stop the real-time timer). A final write that was the one interrupted
   needs nothing: the exit path that called it goes on. */
// core: id=runtime.rt_sample.rt_sm_emit cost=syscall alloc=no syscalls=4 hot=none tune=profile build only: a write from the tick, or the final write at exit
static RT_SM_COLD void rt_sm_emit(int fin) {
    rt_sm_emit_run(fin);
    if (!fin && rt_sm_final_req && !rt_sm_busy) {
        rt_sm_final_req = 0;
#if RT_ASAN
        rt_sm_deferred_run = 1;
        rt_sm_emit_run(1);
        rt_sm_deferred_run = 0;
#else
        rt_sm_emit_run(1);
        rt_os_exit_now(0);
#endif
    }
}
/* The final write: exit (rt_exit) and SIGTERM (rt_on_sigterm). Stops the timers; the file says "final":true. */
// core: id=runtime.rt_sample.rt_sample_write cost=syscall alloc=no syscalls=4 hot=none tune=profile build only: write(2) only, safe from a signal handler
static RT_SM_COLD void rt_sample_write(void) {
    rt_sm_emit(1);
}
/* A snapshot (SIGUSR1, lane 403): the timers keep running and the open run stays open. A request that comes while a tick or another
   write is running only sets rt_sm_snap_pending; the tick writes it between ticks (rt_sm_tick). */
// core: id=runtime.rt_sample.rt_sample_snapshot cost=syscall alloc=no syscalls=4 hot=none tune=profile build only: a snapshot (SIGUSR1) writes at once or waits for the tick
static RT_SM_COLD void rt_sample_snapshot(void) {
    if (rt_sm_mode == 0) return;
    if (rt_sm_busy || rt_sm_in_tick) { rt_sm_snap_pending = 1; return; }
    rt_sm_emit(0);
}

/* Process setup of a profile build (rt_init_process): reads CAIMAN_PROF (cpu, wall, heap, block, timeline, or 1 / all for cpu, wall and heap), CAIMAN_PROF_HZ and CAIMAN_PROF_OUT and starts
   the timers. Nothing is started and no file is written unless CAIMAN_PROF names a mode. */
// core: id=runtime.rt_sample.rt_sample_init cost=syscall alloc=no syscalls=3 hot=none tune=none
static RT_SM_COLD void rt_sample_init(void) {
    const char* e = getenv("CAIMAN_PROF");
    const char* p;
    uint32_t mode = 0;
    if (e == NULL || e[0] == 0) return;
    for (p = e; *p != 0; ) {
        const char* q = p;
        size_t len;
        while (*q != 0 && *q != ',') q++;
        len = (size_t)(q - p);
        if ((len == 1 && p[0] == '1') || (len == 3 && memcmp(p, "all", 3) == 0)) mode |= 3 | RT_SM_HEAP_BIT;
        else if (len == 3 && memcmp(p, "cpu", 3) == 0) mode |= 1;
        else if (len == 4 && memcmp(p, "wall", 4) == 0) mode |= 2;
        else if (len == 4 && memcmp(p, "heap", 4) == 0) mode |= RT_SM_HEAP_BIT;
        else if (len == 5 && memcmp(p, "block", 5) == 0) mode |= RT_SM_BLOCK_BIT;
        else if (len == 8 && memcmp(p, "timeline", 8) == 0) mode |= RT_SM_TL_BIT;
        p = *q == ',' ? q + 1 : q;
    }
    if (mode == 0) return;
    rt_sm_mode = mode;
    rt_stats_on = 1; /* the sampler's hooks sit behind rt_stats_on (rt_dispatch, rt_push_child, the heap hooks) */
    e = getenv("CAIMAN_PROF_TIMING");
    if ((mode & (2 | RT_SM_BLOCK_BIT | RT_SM_TL_BIT)) || (e != NULL && e[0] == '1' && e[1] == 0)) rt_sm_timing = 1; /* a wait needs the clock at both ends */
    e = getenv("CAIMAN_PROF_HZ");
    if (e != NULL && strtoul(e, NULL, 10) > 0) rt_sm_hz = (uint32_t)strtoul(e, NULL, 10);
    e = getenv("CAIMAN_PROF_OUT");
    if (e != NULL && e[0] != 0) rt_sm_path = e;
    {
        size_t n = strlen(rt_sm_path);
        if (n <= RT_SM_TMP_MAX) { memcpy(rt_sm_tmp, rt_sm_path, n); memcpy(rt_sm_tmp + n, ".tmp", 5); rt_sm_tmp_ok = 1; }
    }
    rt_sm_t0 = rt_sm_now();
    rt_sm_live_stride = 1;
    if (mode & RT_SM_HEAP_BIT) {
        e = getenv("CAIMAN_PROF_HEAP_RATE");
        if (e != NULL && strtoull(e, NULL, 10) > 0) rt_hp_rate = strtoull(e, NULL, 10);
        rt_hp_left = rt_hp_expo();
        rt_hp_mode = 1;
        rt_sm_started |= RT_SM_HEAP_BIT;
    }
    if (mode & RT_SM_BLOCK_BIT) rt_sm_started |= RT_SM_BLOCK_BIT; /* no timer: the hooks of the scheduler do the work */
    if (mode & RT_SM_TL_BIT) { rt_tl_on = 1; rt_sm_started |= RT_SM_TL_BIT; } /* no timer either */
    if ((mode & 1) && rt_os_prof_start(rt_sm_hz, rt_sm_on_cpu) == 0) rt_sm_started |= 1;
    if ((mode & 2) && rt_os_wall_start(rt_sm_hz, rt_sm_on_wall) == 0) rt_sm_started |= 2;
}
#endif
