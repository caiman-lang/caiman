// area: os/linux/counters: hardware counters around a region (perf_event_open), with a callgrind client-request fallback
// Part of the embedded C runtime (runtime/os/linux/index.h lists the order). Lines starting with // are not embedded.
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#if defined(__has_include)
#if __has_include(<valgrind/callgrind.h>)
#include <valgrind/callgrind.h>
#define RT_OS_HAVE_CALLGRIND 1
#endif
#endif
/* Counter slots of rt_os_counters_stop(out[RT_OS_CTR_N]); a slot that was not counted holds 0. */
enum { RT_OS_CTR_INSTR = 0, RT_OS_CTR_CYCLES = 1, RT_OS_CTR_BRANCH_MISS = 2, RT_OS_CTR_CACHE_MISS = 3, RT_OS_CTR_CACHE_REF = 4, RT_OS_CTR_N = 5 };
/* Sets: basic is instructions and cycles; full adds branch misses, cache misses and cache references (a member the PMU
   cannot add to the group is left out, never multiplexed). */
enum { RT_OS_CTRS_BASIC = 0, RT_OS_CTRS_FULL = 1, RT_OS_CTRS_NOHW = 2 };
/* Where the numbers come from (rt_os_counters_open returns it): 0 hardware counters in this process, 1 none here
   (wall time only), 2 callgrind (the process runs under valgrind --tool=callgrind --collect-atstart=no; the Ir total is
   read from its output by the runner, not by this process). */
enum { RT_OS_CTR_SRC_HW = 0, RT_OS_CTR_SRC_NONE = 1, RT_OS_CTR_SRC_CALLGRIND = 2 };
static int rt_os_ctr_fd[RT_OS_CTR_N] = {-1, -1, -1, -1, -1};
static int rt_os_ctr_src = RT_OS_CTR_SRC_NONE;
// core: id=runtime.counters.rt_os_ctr_one cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_os_ctr_one(uint32_t type, uint64_t config, int leader) {
    struct perf_event_attr a;
    memset(&a, 0, sizeof a);
    a.type = type; a.size = sizeof a; a.config = config;
    a.exclude_kernel = 1; a.exclude_hv = 1; a.read_format = PERF_FORMAT_GROUP;
    a.disabled = leader < 0;
    return (int)syscall(SYS_perf_event_open, &a, 0, -1, leader, 0);
}
/* Opens the set, disabled. Returns the source: RT_OS_CTR_SRC_HW, _CALLGRIND or _NONE (never fatal). Kernel instructions are
   never counted (DECISIONS 81.4). */
// core: id=runtime.counters.rt_os_counters_open cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_counters_open(int set) {
    static const uint64_t cfg[RT_OS_CTR_N] = {PERF_COUNT_HW_INSTRUCTIONS, PERF_COUNT_HW_CPU_CYCLES, PERF_COUNT_HW_BRANCH_MISSES,
                                              PERF_COUNT_HW_CACHE_MISSES, PERF_COUNT_HW_CACHE_REFERENCES};
    int n = set == RT_OS_CTRS_FULL ? RT_OS_CTR_N : 2, i;
    rt_os_ctr_src = RT_OS_CTR_SRC_NONE;
#ifdef RT_OS_HAVE_CALLGRIND
    /* under valgrind the PMU syscall is passed through and counts valgrind's own work: callgrind is the only source there */
    if (RUNNING_ON_VALGRIND) { rt_os_ctr_src = RT_OS_CTR_SRC_CALLGRIND; return rt_os_ctr_src; }
#endif
    /* NOHW: act as a host without a PMU (tests of the fallbacks; a container without CAP_PERFMON answers the same way) */
    rt_os_ctr_fd[0] = set == RT_OS_CTRS_NOHW ? -1 : rt_os_ctr_one(PERF_TYPE_HARDWARE, cfg[0], -1);
    if (rt_os_ctr_fd[0] >= 0) {
        for (i = 1; i < n; i++) rt_os_ctr_fd[i] = rt_os_ctr_one(PERF_TYPE_HARDWARE, cfg[i], rt_os_ctr_fd[0]);
        if (rt_os_ctr_fd[1] >= 0) {
            rt_os_ctr_src = RT_OS_CTR_SRC_HW;
            return rt_os_ctr_src;
        }
        for (i = 0; i < RT_OS_CTR_N; i++) { if (rt_os_ctr_fd[i] >= 0) close(rt_os_ctr_fd[i]); rt_os_ctr_fd[i] = -1; }
    }
    return rt_os_ctr_src;
}
// core: id=runtime.counters.rt_os_counters_start cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_os_counters_start(void) {
    if (rt_os_ctr_src == RT_OS_CTR_SRC_HW) {
        ioctl(rt_os_ctr_fd[0], PERF_EVENT_IOC_RESET, PERF_IOC_FLAG_GROUP);
        ioctl(rt_os_ctr_fd[0], PERF_EVENT_IOC_ENABLE, PERF_IOC_FLAG_GROUP);
    }
#ifdef RT_OS_HAVE_CALLGRIND
    else if (rt_os_ctr_src == RT_OS_CTR_SRC_CALLGRIND) { CALLGRIND_ZERO_STATS; CALLGRIND_TOGGLE_COLLECT; }
#endif
}
/* Stops and reads the group atomically into out[RT_OS_CTR_N]. */
// core: id=runtime.counters.rt_os_counters_stop cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_os_counters_stop(uint64_t* out) {
    int i, k = 0;
    uint64_t b[1 + RT_OS_CTR_N];
    for (i = 0; i < RT_OS_CTR_N; i++) out[i] = 0;
    if (rt_os_ctr_src == RT_OS_CTR_SRC_HW) {
        ioctl(rt_os_ctr_fd[0], PERF_EVENT_IOC_DISABLE, PERF_IOC_FLAG_GROUP);
        if (read(rt_os_ctr_fd[0], b, sizeof b) >= (ssize_t)sizeof(uint64_t)) {
            /* the group read lists the members that joined, in the order they were added */
            for (i = 0; i < RT_OS_CTR_N && k < (int)b[0]; i++) if (rt_os_ctr_fd[i] >= 0) out[i] = b[1 + k++];
        }
    }
#ifdef RT_OS_HAVE_CALLGRIND
    else if (rt_os_ctr_src == RT_OS_CTR_SRC_CALLGRIND) { CALLGRIND_TOGGLE_COLLECT; CALLGRIND_DUMP_STATS; }
#endif
}
// core: id=runtime.counters.rt_os_counters_close cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_os_counters_close(void) {
    int i;
    for (i = RT_OS_CTR_N - 1; i >= 0; i--) { if (rt_os_ctr_fd[i] >= 0) close(rt_os_ctr_fd[i]); rt_os_ctr_fd[i] = -1; }
    rt_os_ctr_src = RT_OS_CTR_SRC_NONE;
}
