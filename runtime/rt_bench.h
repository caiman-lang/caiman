// area: bench: the measurement region of a `bench` row (lane 049, docs/design/BENCH_DESIGN.md sections 2.2 and 2.3)
/* The compiler lowers `bench f { rows }` to a function that calls __bench(0), runs a loop of N calls with __bench(2, x) after
   each call (an opaque sink: gcc may inline f but cannot hoist, fold or drop the call), and calls __bench(1, N). The region
   between start and stop is counted by rt_os_counters (user-space instructions, cycles; branch and cache misses with
   CAIMAN_BENCH_SET=full). Under callgrind the region is toggled by client requests. One line on stderr:
   @@BENCH n=<N> src=<counters|callgrind|wall> wall_ns=<ns> instr=<..> cycles=<..> branch_misses=<..> cache_misses=<..> cache_refs=<..> */
static int rt_bench_src = RT_OS_CTR_SRC_NONE;
static uint64_t rt_bench_t0 = 0;
#define RT_BENCH_KEEP(x) __asm__ volatile("" : : "r"(&(x)) : "memory")
// core: id=runtime.rt_bench.rt_bench_start cost=syscall alloc=no syscalls=1 hot=none tune=rt_os_counters_open (perf_event_open) once per run; benchmark build only
static inline void rt_bench_start(void) {
    const char* set = getenv("CAIMAN_BENCH_SET");
    const char* off = getenv("CAIMAN_BENCH_NO_COUNTERS");
    rt_bench_src = rt_os_counters_open((off && off[0] == '1') ? RT_OS_CTRS_NOHW : (set && set[0] == 'f') ? RT_OS_CTRS_FULL : RT_OS_CTRS_BASIC);
    rt_bench_t0 = rt_os_clock_ns();
    rt_os_counters_start();
}
// core: id=runtime.rt_bench.rt_bench_stop cost=syscall alloc=no syscalls=3 hot=none tune=rt_os_counters_stop, rt_os_counters_close and one write(2) of the @@BENCH line; benchmark build only
static inline void rt_bench_stop(int64_t n) {
    uint64_t c[RT_OS_CTR_N], t1;
    char buf[320];
    int len;
    rt_os_counters_stop(c);
    t1 = rt_os_clock_ns();
    rt_os_counters_close();
    len = snprintf(buf, sizeof buf, "@@BENCH n=%lld src=%s wall_ns=%llu instr=%llu cycles=%llu branch_misses=%llu cache_misses=%llu cache_refs=%llu\n",
                   (long long)n, rt_bench_src == RT_OS_CTR_SRC_HW ? "counters" : rt_bench_src == RT_OS_CTR_SRC_CALLGRIND ? "callgrind" : "wall",
                   (unsigned long long)(t1 - rt_bench_t0), (unsigned long long)c[RT_OS_CTR_INSTR], (unsigned long long)c[RT_OS_CTR_CYCLES],
                   (unsigned long long)c[RT_OS_CTR_BRANCH_MISS], (unsigned long long)c[RT_OS_CTR_CACHE_MISS], (unsigned long long)c[RT_OS_CTR_CACHE_REF]);
    if (len > 0 && rt_os_write(2, buf, (size_t)len) < 0) { /* nothing to report it to */ }
}
