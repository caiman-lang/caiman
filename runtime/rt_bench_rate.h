// area: bench rate: the open-loop schedule of a `caiman-proto bench --rate` run (lane 050, docs/design/BENCH_DESIGN.md section 3)
/* Not in rt.h: cgen adds this text only to a rate build (emit_for_bench_rate), so the C of every other program is unchanged.
   Call i of a row has the intended start t0 + i * period (period = 1e9 / CAIMAN_BENCH_RATE ns). rt_bench_rate_wait spins on
   the monotonic clock until then (no sleep: a wake-up would add its own latency), the call runs, and rt_bench_rate_done
   counts completion minus intended start in a log-bucket histogram: values under 128 ns have a bucket each, above that a
   power of two is cut into 64 buckets, so a bucket's midpoint is within 1/128 of any value in it. No call is skipped and
   none is backfilled (no coordinated omission); a call that starts more than one period after its intended start is late.
   One line on stderr: @@RATE n=<calls> rate=<per s> wall_ns=<ns> late=<calls> max_ns=<ns> buckets=<index>:<count>,... */
#define RT_RATE_NB (128 + 57 * 64)
static uint64_t rt_rate_hist[RT_RATE_NB];
static uint64_t rt_rate_t0 = 0, rt_rate_due = 0, rt_rate_late = 0, rt_rate_max = 0;
static double rt_rate_period = 0.0;
// core: id=runtime.rt_bench_rate.rt_bench_bucket cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_bench_bucket(uint64_t v) {
    int e;
    if (v < 128) return (int)v;
    e = 63 - __builtin_clzll(v);
    return 128 + (e - 7) * 64 + (int)((v >> (e - 6)) - 64);
}
// core: id=runtime.rt_bench_rate.rt_bench_rate_start cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bench_rate_start(void) {
    const char* r = getenv("CAIMAN_BENCH_RATE");
    double rate = r ? strtod(r, NULL) : 0.0;
    rt_rate_period = rate > 0.0 ? 1e9 / rate : 0.0;
    rt_rate_t0 = rt_os_clock_ns();
}
// core: id=runtime.rt_bench_rate.rt_bench_rate_wait cost=O1 alloc=no syscalls=0 hot=none tune=spins until the intended start
static inline void rt_bench_rate_wait(int64_t i) {
    uint64_t now;
    rt_rate_due = rt_rate_t0 + (uint64_t)((double)i * rt_rate_period);
    do {
        now = rt_os_clock_ns();
    } while (now < rt_rate_due);
    if ((double)(now - rt_rate_due) > rt_rate_period) rt_rate_late++;
}
// core: id=runtime.rt_bench_rate.rt_bench_rate_done cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bench_rate_done(int64_t i) {
    uint64_t lat = rt_os_clock_ns() - rt_rate_due;
    (void)i;
    rt_rate_hist[rt_bench_bucket(lat)]++;
    if (lat > rt_rate_max) rt_rate_max = lat;
}
// core: id=runtime.rt_bench_rate.rt_bench_rate_stop cost=On alloc=no syscalls=1 hot=none tune=one write of the bucket list
static void rt_bench_rate_stop(int64_t n) {
    char buf[4096];
    int len, i;
    uint64_t wall = rt_os_clock_ns() - rt_rate_t0;
    len = snprintf(buf, sizeof buf, "@@RATE n=%lld rate=%.3f wall_ns=%llu late=%llu max_ns=%llu buckets=", (long long)n,
                   rt_rate_period > 0.0 ? 1e9 / rt_rate_period : 0.0, (unsigned long long)wall, (unsigned long long)rt_rate_late,
                   (unsigned long long)rt_rate_max);
    for (i = 0; i < RT_RATE_NB; i++) {
        if (!rt_rate_hist[i]) continue;
        if (len > (int)sizeof buf - 64) {
            if (rt_os_write(2, buf, (size_t)len) < 0) { /* nothing to report it to */ }
            len = 0;
        }
        len += snprintf(buf + len, sizeof buf - (size_t)len, "%d:%llu,", i, (unsigned long long)rt_rate_hist[i]);
    }
    buf[len++] = '\n';
    if (rt_os_write(2, buf, (size_t)len) < 0) { /* nothing to report it to */ }
}
