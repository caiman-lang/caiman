// area: os/portable/counters: no hardware counters on the portable platform (a defined answer, never fatal)
// Part of the embedded C runtime (runtime/os/portable/index.h lists the order). Lines starting with // are not embedded.
enum { RT_OS_CTR_INSTR = 0, RT_OS_CTR_CYCLES = 1, RT_OS_CTR_BRANCH_MISS = 2, RT_OS_CTR_CACHE_MISS = 3, RT_OS_CTR_CACHE_REF = 4, RT_OS_CTR_N = 5 };
enum { RT_OS_CTRS_BASIC = 0, RT_OS_CTRS_FULL = 1, RT_OS_CTRS_NOHW = 2 };
enum { RT_OS_CTR_SRC_HW = 0, RT_OS_CTR_SRC_NONE = 1, RT_OS_CTR_SRC_CALLGRIND = 2 };
static inline int rt_os_counters_open(int set) { (void)set; return RT_OS_CTR_SRC_NONE; }
static inline void rt_os_counters_start(void) {}
static inline void rt_os_counters_stop(uint64_t* out) { int i; for (i = 0; i < RT_OS_CTR_N; i++) out[i] = 0; }
static inline void rt_os_counters_close(void) {}
