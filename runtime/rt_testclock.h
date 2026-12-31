// area: test clock: the build-time override of the two clocks (lane 081, DECISIONS 103.76 AD3)
/* Not in rt.h: cgen adds this text only to a build made with `--test-clock` (or CAIMAN_TEST_CLOCK=1 when the C is emitted), in front of
   rt_wall_clock_ms, and makes that function and rt_monotonic_ms return rt_tc_read first. The C of every other program is unchanged and
   has no symbol of this file. Both clocks read their start plus rt_tc_off: the start the seed gives (rt_sim_wall0, rt_sim_mono0) in a
   seeded run, the start of seed 0 otherwise, as the interpreter does. They do not follow the scheduler ticks or the host: only
   rt_tc_advance moves them, both by the same amount, never backward. rt_tc_anchor is the one symbol a test-clock binary exports, so
   nm tells it apart from a default binary (static functions that are not used leave no symbol). */
#define RT_DL_VIRTUAL_CLOCK 1
static int64_t rt_tc_off = 0;
void rt_tc_anchor(void) {}
// core: id=runtime.rt_testclock.rt_tc_read cost=O1 alloc=no syscalls=0 hot=none tune=test-clock builds only
static inline int64_t rt_tc_read(int wall) {
    int64_t base = rt_seeded ? (wall ? rt_sim_wall0 : rt_sim_mono0) : rt_sim_clock_start(0, wall);
    return base + rt_tc_off;
}
static inline uint64_t rt_tc_clock_ns(void) {
    int64_t ms = rt_tc_read(0);
    uint64_t ns;
    if (ms <= 0) return 1;
    if (__builtin_mul_overflow((uint64_t)ms, 1000000ull, &ns)) return UINT64_MAX;
    return ns == 0 ? 1 : ns;
}
static inline uint64_t rt_dl_clock_ns_impl(void) {
    return rt_tc_clock_ns();
}
static inline void rt_dl_expire(void);
// core: id=runtime.rt_testclock.rt_tc_advance cost=O1 alloc=no syscalls=0 hot=none tune=test-clock builds only
static inline void rt_tc_advance(int64_t ms) {
    /* The total stays within 2^52 ms (about 142,000 years), so the sum with a start below 4e12 cannot overflow. */
    if (ms < 0 || ms > 4503599627370496ll - rt_tc_off) rt_fail_s("test_clock_advance: ms must be at least 0 and the total at most 4503599627370496");
    rt_tc_off += ms;
    rt_dl_expire();
}
