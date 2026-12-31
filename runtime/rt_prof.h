// area: prof: allocation profile by site (lane 020; compiled only with RT_ALLOC_PROFILE)
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
#ifdef RT_ALLOC_PROFILE
/* The allocation profile (docs/spec/ALLOC_REPORT_SPEC.md section 4). A profile build (caiman-proto --emit-c --alloc-profile)
   defines RT_ALLOC_PROFILE, RT_NSITES, RT_PROF_PROGRAM (a string) and rt_site_tab[RT_NSITES] (id, kind, file, line, function, package of every
   site, in the order of the compiler's table) before this runtime. Slot 0 is the runtime bucket (blocks the runtime
   allocates outside any site); slot k is rt_site_tab[k - 1]. The generated code sets rt_site_cur = k just before a
   call that allocates or copies and 0 right after, so the hooks below find the site without any lookup. Nothing here
   allocates: the tables are static and the report is written with write(2) from a small buffer, so SIGUSR1 and
   SIGTERM may write it. The default build never sees any of this text (prototype/build.rs removes the blocks). */
/* Runtime zones: slots RT_NSITES+1 .. RT_NSITES+RT_PS_ZONES are the allocations the runtime makes for itself (the ready
   queue, the scheduler, channel buffers, message text, files), so the "runtime" part of a report says which part. A zone
   is entered only when no generated site is active (RT_ZONE). */
enum { RT_Z_QUEUE = 1, RT_Z_SCHED, RT_Z_CHAN, RT_Z_TEXT, RT_Z_FILE, RT_PS_ZONES = RT_Z_FILE };
#define RT_PS_N (RT_NSITES + 1 + RT_PS_ZONES)
#define RT_PROF_NCLS 8
#define RT_PROF_MAXSAMPLES 32
#define RT_PROF_MAXTASK 8192
typedef struct { uint64_t id; const char* kind; const char* file; int line; const char* func; const char* pkg; } rt_site_info;
typedef struct {
    uint64_t count, bytes, zeroed, copied, frees, live, live_bytes, peak_live, peak_live_bytes, short_lived;
    uint64_t hist[RT_PROF_NCLS + 1];
    uint64_t arena_bytes, arena_count, arena_budget, arena_peak;   /* an arena site: arenas made, bytes charged, budget, peak used */
    uint32_t arena;                                                /* a buffer made in an arena: the slot of the arena's site */
} rt_psite;
/* The block header words of a profile build (rt_blk has the same three) and the 32-byte header of a frame. */
typedef struct { size_t size; uint32_t site, disp, task, hs; size_t pad2; } rt_fhw; /* hs: the heap sample (lane 024, profile builds) */

/* Provided by the program (after the runtime), like the tables of unwinders. */
static const rt_site_info rt_site_tab[RT_NSITES];
static const uint64_t rt_prof_cls[RT_PROF_NCLS] = {16, 64, 256, 1024, 4096, 16384, 65536, 1048576};
static rt_psite rt_ps[RT_PS_N];
static uint32_t rt_site_cur = 0;
#define RT_AT(k) (rt_site_cur = (uint32_t)(k))
static inline void rt_zone_exit(int* entered) { if (*entered) rt_site_cur = 0; }
/* At the top of a runtime function that allocates for itself: charges its allocations to the zone unless a site is active. */
#define RT_ZONE(z) int rt_zone_ __attribute__((cleanup(rt_zone_exit))) = (rt_site_cur == 0 ? (rt_site_cur = (uint32_t)(RT_NSITES + (z)), 1) : 0)
static const char* const rt_zone_name[RT_PS_ZONES + 1] = {"runtime", "rt_queue", "rt_sched", "rt_chan", "rt_text", "rt_file"};
static uint64_t rt_pt_live[RT_PROF_MAXTASK];
static uint64_t rt_pt_peak[RT_PROF_MAXTASK];
#ifndef RT_PROFILER
static int rt_stats_print = 0;
#endif
static uint64_t rt_prof_every = 1000;
static uint64_t rt_prof_since = 0;
/* A second clock for programs that never dispatch (one riverflow): a sample every rt_prof_every_a allocations; 0 = off. */
static uint64_t rt_prof_every_a = 0;
static uint64_t rt_prof_since_a = 0;
static int rt_prof_ns = 0;
static uint64_t rt_prof_at[RT_PROF_MAXSAMPLES];
static uint64_t rt_prof_at_a[RT_PROF_MAXSAMPLES];
static uint64_t rt_prof_live[RT_PROF_MAXSAMPLES][RT_PS_N];
static const char* rt_prof_path = "alloc_report.json";
static int rt_prof_busy = 0;
/* Defined by the task area (later in the order); tentative declarations. */
static int rt_cur;
static int rt_ntasks;
static int64_t rt_nspawned;
/* Lane 134: the number of the running riverflow. The per-riverflow figures are kept per riverflow (its number), not per slot:
   a slot is reused by later riverflows. rt_dispatch sets it, rt_main sets 0. */
static int64_t rt_prof_rf = 0;

static inline void rt_prof_sample(void);
#ifdef RT_DEBUG_HEAP
/* The debug-heap hooks (rt_dheap.h, later in the order): the record of a block or frame at its allocation, its arena, and its removal at the free. */
enum { RT_DH_BLOCK = 0, RT_DH_FRAME = 1 };
static inline void rt_dh_on_alloc(void* payload, size_t size, int kind);
static inline void rt_dh_on_arena(void* payload, void* arena);
static inline void rt_dh_on_free(void* payload);
#endif

// core: id=runtime.rt_prof.rt_prof_task cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint32_t rt_prof_task(void) {
    return rt_prof_rf < 0 ? 0 : (rt_prof_rf >= RT_PROF_MAXTASK ? (uint32_t)(RT_PROF_MAXTASK - 1) : (uint32_t)rt_prof_rf);
}

/* A block or frame of n bytes was allocated for the current site: counters, size class, and the three header words. */
// core: id=runtime.rt_prof.rt_prof_on_alloc_z cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_on_alloc_z(uint32_t* site, uint32_t* disp, uint32_t* task, size_t n, size_t zeroed) {
    uint32_t s = rt_site_cur;
    rt_psite* p;
    uint32_t t = rt_prof_task();
    int c = 0;
    if (s >= RT_PS_N) s = 0;
    p = &rt_ps[s];
    *site = s;
    *disp = (uint32_t)rt_st_dispatches;
    *task = t;
    p->count++;
    p->bytes += n;
    p->zeroed += zeroed;
    p->live++;
    p->live_bytes += n;
    if (p->live > p->peak_live) p->peak_live = p->live;
    if (p->live_bytes > p->peak_live_bytes) p->peak_live_bytes = p->live_bytes;
    while (c < RT_PROF_NCLS && (uint64_t)n > rt_prof_cls[c]) c++;
    p->hist[c]++;
    rt_pt_live[t] += n;
    if (rt_pt_live[t] > rt_pt_peak[t]) rt_pt_peak[t] = rt_pt_live[t];
    if (rt_prof_every_a != 0 && ++rt_prof_since_a >= rt_prof_every_a) {
        rt_prof_since_a = 0;
        rt_prof_sample();
    }
}

// core: id=runtime.rt_prof.rt_prof_on_alloc cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_on_alloc(uint32_t* site, uint32_t* disp, uint32_t* task, size_t n, int zeroed) {
    rt_prof_on_alloc_z(site, disp, task, n, zeroed ? n : 0);
}

// core: id=runtime.rt_prof.rt_prof_on_free cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_on_free(uint32_t site, uint32_t disp, uint32_t task, size_t n) {
    rt_psite* p = &rt_ps[site >= RT_PS_N ? 0 : site];
    p->frees++;
    p->live--;
    p->live_bytes -= n;
    if (disp == (uint32_t)rt_st_dispatches) p->short_lived++;
    if (task < RT_PROF_MAXTASK) rt_pt_live[task] -= n;
}

// core: id=runtime.rt_prof.rt_prof_alloc cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_alloc(rt_blk* b, size_t n, int zeroed) {
    rt_prof_on_alloc(&b->site, &b->disp, &b->task, n, zeroed);
#ifdef RT_DEBUG_HEAP
    rt_dh_on_alloc((void*)(b + 1), n, RT_DH_BLOCK);
#endif
}

// core: id=runtime.rt_prof.rt_prof_free cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_free(rt_blk* b) {
    rt_prof_on_free(b->site, b->disp, b->task, b->size);
}

/* Bytes copied by the call of the current site (a copy, a push, a read or write of a host call, a text copied in). */
// core: id=runtime.rt_prof.rt_prof_copy cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_copy(uint64_t n) {
    rt_ps[rt_site_cur >= RT_PS_N ? 0 : rt_site_cur].copied += n;
}

/* An arena object was made (the rt_alloc block `a` carries its site). */
// core: id=runtime.rt_prof.rt_prof_arena_new cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_arena_new(rt_blk* a, int budgeted, uint64_t budget) {
    rt_psite* p = &rt_ps[a->site >= RT_PS_N ? 0 : a->site];
    p->arena_count++;
    if (budgeted) p->arena_budget += budget;
}

/* A buffer of n bytes was made in the arena whose object block is `a`: link the buffer's site to the arena's. */
// core: id=runtime.rt_prof.rt_prof_arena_bytes cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_arena_bytes(rt_blk* buf, rt_blk* a, uint64_t n) {
    rt_psite* p = &rt_ps[buf->site >= RT_PS_N ? 0 : buf->site];
    p->arena = a->site;
    rt_ps[a->site >= RT_PS_N ? 0 : a->site].arena_bytes += n;
#ifdef RT_DEBUG_HEAP
    rt_dh_on_arena((void*)(buf + 1), (void*)(a + 1));
#endif
}

/* The arena is ending: its peak use is a high-water mark of its site. */
// core: id=runtime.rt_prof.rt_prof_arena_end cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_arena_end(rt_blk* a, uint64_t used) {
    rt_psite* p = &rt_ps[a->site >= RT_PS_N ? 0 : a->site];
    if (used > p->arena_peak) p->arena_peak = used;
}

/* A frame (heap, bytes [zo, zo + zn) zeroed, 32-byte header) for the current site. */
// core: id=runtime.rt_prof.rt_frame_alloc cost=alloc alloc=yes syscalls=0 hot=none tune=profile build only; the default frame has an 8-byte size header
static inline void* rt_frame_alloc(size_t n, size_t zo, size_t zn) {
    rt_fhw* p = (rt_fhw*)malloc(sizeof(rt_fhw) + n);
    if (p == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    p->size = n;
    RT_POISON_TAIL(p + 1, n);
    memset((char*)(p + 1) + zo, 0, zn);
    rt_stat_alloc_z(n, zn, 0, RT_SITE_FRAME);
    rt_prof_on_alloc_z(&p->site, &p->disp, &p->task, n, zn);
#ifdef RT_DEBUG_HEAP
    rt_dh_on_alloc((void*)(p + 1), n, RT_DH_FRAME);
#endif
#ifdef RT_PROFILER
    p->hs = rt_hp_mode ? rt_hp_on_frame(n) : 0;
#endif
    return (void*)(p + 1);
}

// core: id=runtime.rt_prof.rt_frame_free cost=O1 alloc=no syscalls=0 hot=none tune=profile build only
static inline void rt_frame_free(rt_fhdr* f) {
    rt_fhw* p = (rt_fhw*)f - 1;
#ifdef RT_DEBUG_HEAP
    rt_dh_on_free((void*)f); /* before the header is read: a free of an address that is not live ends the run here */
#endif
    rt_stat_free(p->size);
    rt_prof_on_free(p->site, p->disp, p->task, p->size);
#ifdef RT_PROFILER
    if (p->hs != 0 && rt_hp_mode) rt_hp_on_free_ent(p->hs, p->size);
#endif
    free(p);
}

// core: id=runtime.rt_prof.rt_frame_free_n cost=O1 alloc=no syscalls=0 hot=none tune=profile build only: the generic free
static inline void rt_frame_free_n(rt_fhdr* f, size_t n) {
    (void)n;
    rt_frame_free(f);
}

/* ----- the growth sampler: live bytes of every site, every rt_prof_every dispatches ----- */
// core: id=runtime.rt_prof.rt_prof_sample cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_prof_sample(void) {
    int i, k;
    if (rt_prof_ns == RT_PROF_MAXSAMPLES) {
        /* Full: keep every second sample and sample half as often, so a long run still spans the whole run. */
        for (i = 0; i < RT_PROF_MAXSAMPLES / 2; i++) {
            rt_prof_at[i] = rt_prof_at[2 * i];
            rt_prof_at_a[i] = rt_prof_at_a[2 * i];
            memcpy(rt_prof_live[i], rt_prof_live[2 * i], sizeof rt_prof_live[i]);
        }
        rt_prof_ns = RT_PROF_MAXSAMPLES / 2;
        rt_prof_every *= 2;
        rt_prof_every_a *= 2;
    }
    k = rt_prof_ns++;
    rt_prof_at[k] = rt_st_dispatches;
    rt_prof_at_a[k] = rt_st_allocs;
    for (i = 0; i < RT_PS_N; i++) rt_prof_live[k][i] = rt_ps[i].live_bytes;
}

/* ----- the report writer: write(2) and a static buffer only ----- */
static char rt_pw_buf[8192];
static size_t rt_pw_n = 0;
static int rt_pw_fd = -1;

// core: id=runtime.rt_prof.rt_pw_flush cost=syscall alloc=no syscalls=1 hot=none tune=none
static void rt_pw_flush(void) {
    size_t off = 0;
    while (off < rt_pw_n) {
        int64_t w = rt_os_write(rt_pw_fd, rt_pw_buf + off, rt_pw_n - off);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            break;
        }
        off += (size_t)w;
    }
    rt_pw_n = 0;
}
// core: id=runtime.rt_prof.rt_pw_raw cost=On alloc=no syscalls=0 hot=none tune=none
static void rt_pw_raw(const char* s, size_t n) {
    if (rt_pw_n + n > sizeof rt_pw_buf) rt_pw_flush();
    if (n > sizeof rt_pw_buf) {
        /* never for our own strings; a path or name longer than the buffer is cut */
        n = sizeof rt_pw_buf;
    }
    memcpy(rt_pw_buf + rt_pw_n, s, n);
    rt_pw_n += n;
}
// core: id=runtime.rt_prof.rt_pw_s cost=On alloc=no syscalls=0 hot=none tune=none
static void rt_pw_s(const char* s) {
    rt_pw_raw(s, strlen(s));
}
// core: id=runtime.rt_prof.rt_pw_u cost=O1 alloc=no syscalls=0 hot=none tune=none
static void rt_pw_u(uint64_t v) {
    char t[24];
    size_t k = rt_fmt_u(t, v);
    rt_pw_raw(t, k);
}
// core: id=runtime.rt_prof.rt_pw_hex cost=O1 alloc=no syscalls=0 hot=none tune=none
static void rt_pw_hex(uint64_t v) {
    char t[18];
    int i;
    t[0] = '"';
    for (i = 0; i < 16; i++) t[1 + i] = "0123456789abcdef"[(v >> (60 - 4 * i)) & 15];
    t[17] = '"';
    rt_pw_raw(t, 18);
}
/* A JSON string: quote, backslash and control characters escaped. */
// core: id=runtime.rt_prof.rt_pw_str cost=On alloc=no syscalls=0 hot=none tune=none
static void rt_pw_str(const char* s) {
    rt_pw_raw("\"", 1);
    for (; *s != 0; s++) {
        unsigned char c = (unsigned char)*s;
        if (c == '"' || c == '\\') { char e[2]; e[0] = '\\'; e[1] = (char)c; rt_pw_raw(e, 2); }
        else if (c < 32) rt_pw_raw("?", 1);
        else rt_pw_raw(s, 1);
    }
    rt_pw_raw("\"", 1);
}
/* "key":value pairs of the counters of one site. */
// core: id=runtime.rt_prof.rt_pw_kv cost=O1 alloc=no syscalls=0 hot=none tune=none
static void rt_pw_kv(const char* key, uint64_t v, int comma) {
    if (comma) rt_pw_raw(",", 1);
    rt_pw_str(key);
    rt_pw_raw(":", 1);
    rt_pw_u(v);
}

// core: id=runtime.rt_prof.rt_prof_site_key cost=O1 alloc=no syscalls=0 hot=none tune=none
static uint64_t rt_prof_site_key(int slot) {
    if (slot > RT_NSITES) return (uint64_t)(slot - RT_NSITES);   /* a zone: ids 1 .. RT_PS_ZONES */
    return slot == 0 ? 0 : rt_site_tab[slot - 1].id;
}

/* Writes alloc_report.json (path: CAIMAN_ALLOC_REPORT) as caiman-alloc-report/1 (docs/spec/ALLOC_REPORT_SPEC.md section 4), with
   the extra keys `leaks`, `growth` and `riverflows` (lane 020). Safe to call from a signal handler. */
// core: id=runtime.rt_prof.rt_prof_write cost=syscall alloc=no syscalls=4 hot=none tune=runs at exit, on SIGUSR1 and SIGTERM; never in a steady-state request
static void rt_prof_write(void) {
    char tmp[1100];
    int i, j, first;
    uint64_t maxpeak = 0, nrf = 0;
    if (rt_prof_busy) return;
    rt_prof_busy = 1;
    if (strlen(rt_prof_path) + 5 > sizeof tmp) { rt_prof_busy = 0; return; }
    strcpy(tmp, rt_prof_path);
    strcat(tmp, ".tmp");
    rt_pw_fd = rt_os_open(tmp, RT_OS_OPEN_WRITE_TRUNC);
    if (rt_pw_fd < 0) { rt_prof_busy = 0; return; }
    rt_pw_n = 0;
    rt_prof_sample();
    rt_pw_s("{\"schema\":\"caiman-alloc-report/1\",\"provenance\":{\"program\":");
    rt_pw_str(RT_PROF_PROGRAM);
    rt_pw_s(",\"build\":\"alloc-profile\",\"sample_every_dispatches\":");
    rt_pw_u(rt_prof_every);
    rt_pw_s(",\"dispatches\":");
    rt_pw_u(rt_st_dispatches);
    {
        const char* w = getenv("CAIMAN_ALLOC_WORKLOAD");
        const char* r = getenv("CAIMAN_ALLOC_REQUESTS");
        if (w != NULL) { rt_pw_s(",\"workload\":"); rt_pw_str(w); }
        if (r != NULL) { rt_pw_s(",\"requests\":"); rt_pw_u((uint64_t)strtoull(r, NULL, 10)); }
    }
    rt_pw_s("},\"size_classes\":[");
    for (i = 0; i < RT_PROF_NCLS; i++) { if (i > 0) rt_pw_raw(",", 1); rt_pw_u(rt_prof_cls[i]); }
    rt_pw_s("],\"totals\":{");
    rt_pw_kv("allocs", rt_st_allocs, 0);
    rt_pw_kv("frees", rt_st_frees, 1);
    rt_pw_kv("live", rt_st_live, 1);
    rt_pw_kv("bytes_new", rt_st_bytes_new, 1);
    rt_pw_kv("peak_live_bytes", rt_st_peak_bytes, 1);
    rt_pw_kv("bytes_copied", rt_st_bytes_copied, 1);
    rt_pw_kv("bytes_zeroed", rt_st_bytes_zeroed, 1);
    rt_pw_s("},\"sites\":{");
    first = 1;
    for (i = 0; i < RT_PS_N; i++) {
        rt_psite* p = &rt_ps[i];
        if (p->count == 0 && p->copied == 0 && p->arena_count == 0) continue;
        if (!first) rt_pw_raw(",", 1);
        first = 0;
        rt_pw_hex(rt_prof_site_key(i));
        rt_pw_s(":{");
        if (i == 0 || i > RT_NSITES) {
            rt_pw_s("\"kind\":\"runtime\",\"file\":\"runtime\",\"line\":0,\"function\":");
            rt_pw_str(rt_zone_name[i == 0 ? 0 : i - RT_NSITES]);
            rt_pw_s(",\"package\":\"runtime\",");
        } else {
            const rt_site_info* si = &rt_site_tab[i - 1];
            rt_pw_s("\"kind\":"); rt_pw_str(si->kind);
            rt_pw_s(",\"file\":"); rt_pw_str(si->file);
            rt_pw_s(",\"line\":"); rt_pw_u((uint64_t)si->line);
            rt_pw_s(",\"function\":"); rt_pw_str(si->func);
            rt_pw_s(",\"package\":"); rt_pw_str(si->pkg);
            rt_pw_raw(",", 1);
        }
        rt_pw_kv("count", p->count, 0);
        rt_pw_kv("bytes", p->bytes, 1);
        rt_pw_kv("zeroed_bytes", p->zeroed, 1);
        rt_pw_kv("copied_bytes", p->copied, 1);
        rt_pw_kv("frees", p->frees, 1);
        rt_pw_kv("live", p->live, 1);
        rt_pw_kv("live_bytes", p->live_bytes, 1);
        rt_pw_kv("peak_live", p->peak_live, 1);
        rt_pw_kv("peak_live_bytes", p->peak_live_bytes, 1);
        rt_pw_kv("short_lived", p->short_lived, 1);
        rt_pw_s(",\"size_hist\":[");
        for (j = 0; j <= RT_PROF_NCLS; j++) { if (j > 0) rt_pw_raw(",", 1); rt_pw_u(p->hist[j]); }
        rt_pw_s("],\"arena\":");
        if (p->arena != 0) rt_pw_hex(rt_prof_site_key((int)p->arena)); else rt_pw_s("null");
        rt_pw_raw("}", 1);
    }
    rt_pw_s("},\"arenas\":{");
    first = 1;
    for (i = 1; i <= RT_NSITES; i++) {
        rt_psite* p = &rt_ps[i];
        if (p->arena_count == 0) continue;
        if (!first) rt_pw_raw(",", 1);
        first = 0;
        rt_pw_hex(rt_prof_site_key(i));
        rt_pw_s(":{");
        rt_pw_kv("count", p->arena_count, 0);
        rt_pw_kv("budget", p->arena_budget, 1);
        rt_pw_kv("peak_used", p->arena_peak, 1);
        rt_pw_kv("bytes", p->arena_bytes, 1);
        rt_pw_raw("}", 1);
    }
    /* Live blocks at this moment grouped by site: at exit these are the leaks (and what the runtime keeps by design
       until exit: arena objects, Cell boxes, int_str texts, channels). */
    rt_pw_s("},\"leaks\":[");
    first = 1;
    for (i = 0; i < RT_PS_N; i++) {
        rt_psite* p = &rt_ps[i];
        if (p->live == 0) continue;
        if (!first) rt_pw_raw(",", 1);
        first = 0;
        rt_pw_s("{\"site\":"); rt_pw_hex(rt_prof_site_key(i));
        rt_pw_kv("live", p->live, 1);
        rt_pw_kv("live_bytes", p->live_bytes, 1);
        rt_pw_raw("}", 1);
    }
    /* The growth view: live bytes of each site at every sample. */
    rt_pw_s("],\"growth\":{\"every_dispatches\":");
    rt_pw_u(rt_prof_every);
    rt_pw_s(",\"every_allocs\":");
    rt_pw_u(rt_prof_every_a);
    rt_pw_s(",\"at\":[");
    for (j = 0; j < rt_prof_ns; j++) { if (j > 0) rt_pw_raw(",", 1); rt_pw_u(rt_prof_at[j]); }
    rt_pw_s("],\"at_allocs\":[");
    for (j = 0; j < rt_prof_ns; j++) { if (j > 0) rt_pw_raw(",", 1); rt_pw_u(rt_prof_at_a[j]); }
    rt_pw_s("],\"sites\":{");
    first = 1;
    for (i = 0; i < RT_PS_N; i++) {
        int any = 0;
        for (j = 0; j < rt_prof_ns; j++) if (rt_prof_live[j][i] != 0) any = 1;
        if (!any) continue;
        if (!first) rt_pw_raw(",", 1);
        first = 0;
        rt_pw_hex(rt_prof_site_key(i));
        rt_pw_s(":[");
        for (j = 0; j < rt_prof_ns; j++) { if (j > 0) rt_pw_raw(",", 1); rt_pw_u(rt_prof_live[j][i]); }
        rt_pw_raw("]", 1);
    }
    /* High-water marks per riverflow (live bytes allocated while that riverflow ran): the count, the largest, the top 8. */
    nrf = (uint64_t)(rt_nspawned + 1 > RT_PROF_MAXTASK ? RT_PROF_MAXTASK : rt_nspawned + 1);
    for (i = 0; i < (int)nrf; i++) if (rt_pt_peak[i] > maxpeak) maxpeak = rt_pt_peak[i];
    rt_pw_s("}},\"riverflows\":{");
    rt_pw_kv("count", (uint64_t)(rt_nspawned + 1), 0);
    rt_pw_kv("peak_live_bytes_max", maxpeak, 1);
    rt_pw_s(",\"top\":[");
    {
        int k;
        uint64_t floor_ = ~(uint64_t)0;
        int last = -1;
        first = 1;
        for (k = 0; k < 8; k++) {
            int best = -1;
            uint64_t bv = 0;
            for (i = 0; i < (int)nrf; i++) {
                uint64_t v = rt_pt_peak[i];
                if (v == 0) continue;
                if (v > floor_ || (v == floor_ && i <= last)) continue;
                if (best < 0 || v > bv) { best = i; bv = v; }
            }
            if (best < 0) break;
            if (!first) rt_pw_raw(",", 1);
            first = 0;
            rt_pw_s("{\"riverflow\":"); rt_pw_u((uint64_t)best);
            rt_pw_kv("peak_live_bytes", bv, 1);
            rt_pw_raw("}", 1);
            floor_ = bv;
            last = best;
        }
    }
    rt_pw_s("]}}\n");
    rt_pw_flush();
    rt_os_close(rt_pw_fd);
    rt_pw_fd = -1;
    if (rt_os_rename(tmp, rt_prof_path) != 0) { /* leave the .tmp file */ }
    rt_prof_busy = 0;
}

/* The scheduler calls this once per dispatch: a growth sample every rt_prof_every dispatches. */
// core: id=runtime.rt_prof.rt_prof_tick cost=O1 alloc=no syscalls=0 hot=none tune=profile build only
static inline void rt_prof_tick(void) {
    if (++rt_prof_since >= rt_prof_every) {
        rt_prof_since = 0;
        rt_prof_sample();
    }
}

// core: id=runtime.rt_prof.rt_prof_on_usr1 cost=syscall alloc=no syscalls=4 hot=none tune=none
static void rt_prof_on_usr1(int sig) {
    (void)sig;
    rt_prof_write();
}

/* Process setup of a profile build (rt_init_process): the profile reads the stats counters (counted in every build since
   lane 209); their line prints only when CAIMAN_STATS=1 was set. rt_stats_on stays set as before (the sampler's hooks test it). */
// core: id=runtime.rt_prof.rt_prof_init cost=syscall alloc=no syscalls=1 hot=none tune=none
static void rt_prof_init(void) {
    const char* e;
    if (rt_stats_on) rt_stats_print = 1;
    rt_stats_on = 1;
    e = getenv("CAIMAN_ALLOC_REPORT");
    if (e != NULL && e[0] != 0) rt_prof_path = e;
    e = getenv("CAIMAN_ALLOC_SAMPLE");
    if (e != NULL && strtoull(e, NULL, 10) > 0) rt_prof_every = (uint64_t)strtoull(e, NULL, 10);
    e = getenv("CAIMAN_ALLOC_SAMPLE_ALLOCS");
    if (e != NULL) rt_prof_every_a = (uint64_t)strtoull(e, NULL, 10);
    rt_os_on_usr1(rt_prof_on_usr1);
}
#endif
