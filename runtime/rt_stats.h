// area: stats: the runtime counters, the stats line (CAIMAN_STATS=1) and the stats record (CAIMAN_STATS_JSON=PATH)
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* Every counter below is counted in every C build (lane 209, DECISIONS 117.209): plain increments, no atomics (one
   scheduler thread). CAIMAN_STATS=1 (set in rt_init_process) only turns on the printing: one line on stderr at exit and
   on SIGTERM. CAIMAN_STATS_JSON=PATH writes the same values to PATH at the same two points as one caiman-stats/1 object
   (docs/spec/STATS_JSON.md). A profile build's sampler also sets rt_stats_on: its hooks sit behind it. */
static int rt_stats_on = 0;
#ifdef RT_PROFILER
static int rt_stats_print = 0; /* the stats line prints at exit only with CAIMAN_STATS=1 (the sampler sets rt_stats_on) */
#endif
static uint64_t rt_st_allocs = 0;
static uint64_t rt_st_frees = 0;
static uint64_t rt_st_bytes_new = 0;
static uint64_t rt_st_live = 0;
static uint64_t rt_st_live_bytes = 0;
static uint64_t rt_st_peak_bytes = 0;
/* bytes_copied (DECISIONS 52.3): bytes moved by bytes_copy, Bytes from a string, Str concatenation, host reads and
   writes (files and sockets) and the copy-outs they make. */
static uint64_t rt_st_bytes_copied = 0;
/* bytes_zeroed: the bytes every block and frame asks calloc to clear (a block of n is n bytes; rt_alloc's header is
   not counted). */
static uint64_t rt_st_bytes_zeroed = 0;

/* B4 counters (lane 003): system calls by kind (docs/spec/STATS_JSON.md maps each kind to system call names),
   dispatches, scheduler scan fallbacks, frames by origin, allocations by site, and the user-space share of bytes_copied
   (the runtime's own memcpy; the rest of bytes_copied is the kernel's copy in a read, pread, write or send). */
enum { RT_SYS_READ, RT_SYS_WRITE, RT_SYS_PREAD, RT_SYS_FSYNC, RT_SYS_POLL, RT_SYS_ACCEPT, RT_SYS_OPEN, RT_SYS_CLOSE, RT_SYS_OTHER, RT_SYS_N };
enum { RT_SITE_BLOCK, RT_SITE_BYTES, RT_SITE_BYTESCAP, RT_SITE_GROW, RT_SITE_FRAME, RT_SITE_N };
static uint64_t rt_st_sys[RT_SYS_N];
static uint64_t rt_st_site[RT_SITE_N];
static uint64_t rt_st_dispatches = 0;
static uint64_t rt_st_scan_fallbacks = 0;
static uint64_t rt_st_frames_spawn = 0;
static uint64_t rt_st_chans_freed = 0; /* local channels freed with their creator (lane 029c) */
static uint64_t rt_st_frames_call = 0;
static uint64_t rt_st_copy_user = 0;
/* Lane 285: the steps rt_run_task runs through rt_step_dispatch (a direct call of a callee's step is not one), and the
   frames rt_frame_alloc takes from its free list (frames_alloc is alloc_frame; frames_inline stays 0 until frames are
   inlined into the caller's, B5 of SQUEEZE_RUNTIME). */
static uint64_t rt_st_steps = 0;
static uint64_t rt_st_frames_pooled = 0;
#ifdef RT_ALLOC_PROFILE
static inline void rt_prof_copy(uint64_t n);
#endif
#define RT_SYS(k) do { rt_st_sys[k]++; } while (0)
/* n calls of one kind at once: the setup calls an rt_os operation makes besides the one its caller counts (the
   RT_OS_*_CALLS and RT_OS_*_EXTRA constants of the platform layer). */
#define RT_SYS_ADD(k, n) do { rt_st_sys[k] += (uint64_t)(n); } while (0)

// core: id=runtime.rt_stats.rt_stat_copy cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_stat_copy(uint64_t n) {
    rt_st_bytes_copied += n;
#ifdef RT_ALLOC_PROFILE
    rt_prof_copy(n);
#endif
}

/* A copy the runtime makes itself (counted in bytes_copied as well). A copy of no bytes counts nothing; the early return
   also keeps gcc 16 from a false -Wstringop-overread on a later bytes_eq at -O2 under ASan (lane 209: diff_c,
   bytes_3_ok_copy_and_eq, once the counters lost their rt_stats_on guard). */
// core: id=runtime.rt_stats.rt_stat_copy_user cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_stat_copy_user(uint64_t n) {
    if (n == 0) return;
    rt_st_bytes_copied += n;
    rt_st_copy_user += n;
#ifdef RT_ALLOC_PROFILE
    rt_prof_copy(n);
#endif
}

// core: id=runtime.rt_stats.rt_st_zeroed_add cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_st_zeroed_add(size_t n) {
    rt_st_bytes_zeroed += (uint64_t)n;
}

// core: id=runtime.rt_stats.rt_stat_alloc_z cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_stat_alloc_z(size_t n, size_t zbytes, int is_bytes, int site) {
    rt_st_zeroed_add(zbytes);
    rt_st_site[site]++;
    rt_st_allocs++;
    rt_st_live++;
    rt_st_live_bytes += n;
    if (rt_st_live_bytes > rt_st_peak_bytes) rt_st_peak_bytes = rt_st_live_bytes;
    if (is_bytes) rt_st_bytes_new++;
}

// core: id=runtime.rt_stats.rt_stat_alloc cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_stat_alloc(size_t n, int is_bytes, int zeroed, int site) {
    rt_stat_alloc_z(n, zeroed ? n : 0, is_bytes, site);
}

// core: id=runtime.rt_stats.rt_stat_free cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_stat_free(size_t n) {
    rt_st_frees++;
    rt_st_live--;
    rt_st_live_bytes -= n;
}

// core: id=runtime.rt_stats.rt_fmt_u cost=On alloc=no syscalls=0 hot=none tune=none
static inline size_t rt_fmt_u(char* out, uint64_t v) {
    char t[24];
    size_t k = 0, j;
    do { t[k++] = (char)('0' + v % 10); v /= 10; } while (v != 0);
    for (j = 0; j < k; j++) out[j] = t[k - 1 - j];
    return k;
}

/* Defined by the task area (later in the order); tentative declarations (lane 134: the capacities of the task table, the
   channel table and the tombstone table, which stay flat when slots are reused). */
static int rt_captasks;
static int rt_capchans;
static int rt_dead_cap;

/* The values of the line and of the record, in this order and under these names (the line prints them as name=value
   after `stats: `). The first seven keep their old order (tests and the kernel bench parse them by name); the B4
   counters follow. A new key goes at the end of both. The table stays on one line: the split build (cgen.rs
   split_runtime) turns each one-line runtime global into an extern declaration. */
#define RT_STATS_N 34
static const char* const rt_stats_names[RT_STATS_N] = {"allocs", "frees", "live", "bytes_new", "peak_live_bytes", "bytes_copied", "bytes_zeroed", "bytes_copied_user", "dispatches", "scan_fallbacks", "frames_spawn", "frames_call", "alloc_block", "alloc_bytes", "alloc_bytescap", "alloc_grow", "alloc_frame", "sys_read", "sys_write", "sys_pread", "sys_fsync", "sys_poll", "sys_accept", "sys_open", "sys_close", "sys_other", "chans_freed", "task_cap", "chan_cap", "dead_cap", "steps", "frames_alloc", "frames_pooled", "frames_inline"};

/* The one stats line. write(2) only, so the SIGTERM handler may call it. */
// core: id=runtime.rt_stats.rt_stats_line cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_stats_line(const uint64_t* vals) {
    static const char* keys[] = {"stats: allocs=", " frees=", " live=", " bytes_new=", " peak_live_bytes=", " bytes_copied=", " bytes_zeroed=",
        " bytes_copied_user=", " dispatches=", " scan_fallbacks=", " frames_spawn=", " frames_call=",
        " alloc_block=", " alloc_bytes=", " alloc_bytescap=", " alloc_grow=", " alloc_frame=",
        " sys_read=", " sys_write=", " sys_pread=", " sys_fsync=", " sys_poll=", " sys_accept=", " sys_open=", " sys_close=", " sys_other=", " chans_freed=",
        " task_cap=", " chan_cap=", " dead_cap=", " steps=", " frames_alloc=", " frames_pooled=", " frames_inline="};
    char buf[2048];
    size_t n = 0, kl;
    int i;
    for (i = 0; i < RT_STATS_N; i++) {
        kl = strlen(keys[i]);
        memcpy(buf + n, keys[i], kl);
        n += kl;
        n += rt_fmt_u(buf + n, vals[i]);
    }
    buf[n++] = '\n';
    if (rt_os_write(2, buf, n) < 0) { /* nothing to report it to at exit */ }
}

/* The stats record (lane 209): the path of CAIMAN_STATS_JSON, copied by rt_init_process (empty: no record). */
static char rt_stats_json_path[4096];

// core: id=runtime.rt_stats.rt_json_key cost=On alloc=no syscalls=0 hot=none tune=none
static inline size_t rt_json_key(char* out, const char* name, uint64_t v) {
    size_t n = 0, kl = strlen(name);
    out[n++] = ',';
    out[n++] = '"';
    memcpy(out + n, name, kl);
    n += kl;
    out[n++] = '"';
    out[n++] = ':';
    return n + rt_fmt_u(out + n, v);
}

/* One caiman-stats/1 object and a newline, written to the record's path (created or emptied): the line's values under
   the same names, the shard (0: one scheduler) and the process's user and system time so far. Formatted on the stack;
   open, getrusage, write and close only, so the SIGTERM handler may call it. A path that cannot be opened gives no
   record (there is nothing to report it to at exit). */
// core: id=runtime.rt_stats.rt_stats_json cost=syscall alloc=no syscalls=4 hot=none tune=none
static inline void rt_stats_json(const uint64_t* vals) {
    static const char head[] = "{\"schema\":\"caiman-stats/1\",\"shard\":0"; /* an unchecked build adds "unchecked" (cgen.rs) */
    char buf[4096];
    size_t n = sizeof head - 1, off = 0;
    uint64_t user_ns = 0, sys_ns = 0;
    int i, fd;
    memcpy(buf, head, n);
    for (i = 0; i < RT_STATS_N; i++) n += rt_json_key(buf + n, rt_stats_names[i], vals[i]);
    rt_os_cpu_ns(&user_ns, &sys_ns);
    n += rt_json_key(buf + n, "user_ns", user_ns);
    n += rt_json_key(buf + n, "sys_ns", sys_ns);
    buf[n++] = '}';
    buf[n++] = '\n';
    fd = rt_os_open(rt_stats_json_path, RT_OS_OPEN_WRITE_TRUNC);
    if (fd < 0) return;
    while (off < n) {
        int64_t w = rt_os_write(fd, buf + off, n - off);
        if (w < 0 && rt_os_err() == RT_OS_E_INTR) continue;
        if (w <= 0) break;
        off += (size_t)w;
    }
    rt_os_close(fd);
}

/* The 34 counters of the line and the record, in the order of rt_stats_names (lane 373: one place for the record and for
   rt_stat_get). Plain loads; nothing is counted here. A macro and not a call: rt_stats_report expands it in place, so the
   exit path compiles to the instructions it had before the split (a call changed gcc's scheduling there, lane 373 C3). */
#define RT_STATS_FILL(vals) do { \
    int fi_; \
    (vals)[0] = rt_st_allocs; (vals)[1] = rt_st_frees; (vals)[2] = rt_st_live; \
    (vals)[3] = rt_st_bytes_new; (vals)[4] = rt_st_peak_bytes; (vals)[5] = rt_st_bytes_copied; (vals)[6] = rt_st_bytes_zeroed; \
    (vals)[7] = rt_st_copy_user; (vals)[8] = rt_st_dispatches; (vals)[9] = rt_st_scan_fallbacks; \
    (vals)[10] = rt_st_frames_spawn; (vals)[11] = rt_st_frames_call; \
    for (fi_ = 0; fi_ < RT_SITE_N; fi_++) (vals)[12 + fi_] = rt_st_site[fi_]; \
    for (fi_ = 0; fi_ < RT_SYS_N; fi_++) (vals)[17 + fi_] = rt_st_sys[fi_]; \
    (vals)[26] = rt_st_chans_freed; \
    (vals)[27] = (uint64_t)rt_captasks; (vals)[28] = (uint64_t)rt_capchans; (vals)[29] = (uint64_t)rt_dead_cap; \
    (vals)[30] = rt_st_steps; (vals)[31] = rt_st_site[RT_SITE_FRAME]; (vals)[32] = rt_st_frames_pooled; (vals)[33] = 0; \
} while (0)

// core: id=runtime.rt_stats.rt_stats_fill cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_stats_fill(uint64_t* vals) {
    RT_STATS_FILL(vals);
}

/* The in-program read (lane 373, B-1053): counter number i of the record as it stands now, clamped to the Int range, or
   -1 when i is outside 0 to RT_STATS_N - 1. user_ns and sys_ns are not readable (a getrusage system call). */
// core: id=runtime.rt_stats.rt_stat_get cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_stat_get(int64_t i) {
    uint64_t vals[RT_STATS_N];
    if (i < 0 || i >= RT_STATS_N) return -1;
    rt_stats_fill(vals);
    return vals[i] > (uint64_t)INT64_MAX ? INT64_MAX : (int64_t)vals[i];
}

/* At exit and on SIGTERM: the values are read once, then printed as the line when `line` is set (CAIMAN_STATS=1) and
   written as the record when CAIMAN_STATS_JSON named a path, so the two carry the same numbers. */
// core: id=runtime.rt_stats.rt_stats_report cost=syscall alloc=no syscalls=5 hot=none tune=none
static inline void rt_stats_report(int line) {
    uint64_t vals[RT_STATS_N];
    RT_STATS_FILL(vals);
    if (line) rt_stats_line(vals);
    if (rt_stats_json_path[0] != 0) rt_stats_json(vals);
}
