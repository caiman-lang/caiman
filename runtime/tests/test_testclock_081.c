/* Area test clock: the build-time override of the two clocks (lane 081, runtime/rt_testclock.h). cgen splices the header in front of
   rt_wall_clock_ms and rt_monotonic_ms; here the header is included after the runtime and its two functions are called directly:
   the start (seed 0 unseeded, the seed's start seeded, as interp.rs `virtual_clock_start`), the advance (exact, the same for both
   clocks, zero allowed), the refusal of a negative advance and of a total above 2^52, and no movement from the scheduler ticks. */
#include "harness.h"
#include "../rt_testclock.h"

static int64_t ref_start(uint64_t seed, int wall) {
    uint64_t z = seed + (wall ? 0x9E3779B97F4A7C15ull : 0xD1B54A32D192ED03ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    z ^= z >> 31;
    return wall ? (int64_t)(1700000000000ull + z % 300000000000ull) : (int64_t)(z % 1000000000ull);
}

static void unseeded_start_is_seed_zero(void) {
    rt_tc_off = 0;
    CHECK_EQ(rt_tc_read(1), ref_start(0, 1));
    CHECK_EQ(rt_tc_read(0), ref_start(0, 0));
}

static void advance_moves_both_by_n(void) {
    static const int64_t steps[] = {1, 0, 1500, 86400000, 7, 0, 999999999999ll};
    size_t k;
    int64_t w = rt_tc_read(1), m = rt_tc_read(0);
    for (k = 0; k < sizeof steps / sizeof steps[0]; k++) {
        rt_tc_advance(steps[k]);
        CHECK_EQ(rt_tc_read(1) - w, steps[k]);
        CHECK_EQ(rt_tc_read(0) - m, steps[k]);
        w = rt_tc_read(1);
        m = rt_tc_read(0);
    }
}

static void seeded_start_and_no_tick(void) {
    rt_tc_off = 0;
    rt_seeded = 1;
    rt_sim_wall0 = ref_start(77, 1);
    rt_sim_mono0 = ref_start(77, 0);
    rt_sim_tick = 123;
    CHECK_EQ(rt_tc_read(1), ref_start(77, 1));
    CHECK_EQ(rt_tc_read(0), ref_start(77, 0));
    rt_sim_tick = 9000;
    CHECK_EQ(rt_tc_read(1), ref_start(77, 1));
    rt_tc_advance(40);
    CHECK_EQ(rt_tc_read(0), ref_start(77, 0) + 40);
    rt_seeded = 0;
    rt_sim_tick = 0;
}

static void neg(void) { rt_tc_advance(-1); }
static void big(void) { rt_tc_off = 0; rt_tc_advance(4503599627370497ll); }
static void total(void) { rt_tc_off = 4503599627370000ll; rt_tc_advance(497); }

static void refusals(void) {
    CHECK(t_expect_fail(neg, "test_clock_advance"));
    CHECK(t_expect_fail(big, "test_clock_advance"));
    CHECK(t_expect_fail(total, "test_clock_advance"));
    rt_tc_off = 4503599627370000ll;
    rt_tc_advance(496);                      /* exactly the limit is allowed */
    CHECK_EQ(rt_tc_off, 4503599627370496ll);
    rt_tc_off = 0;
}

static void virtual_clock_drives_dl_expire(void) {
    int t1 = t_new_slot("wfd");
    rt_tc_off = 0;
    rt_dl_virt_clock = rt_tc_clock_ns;
    rt_tasks[t1]->status = ST_WFD;
    rt_tasks[t1]->queued = 0;
    rt_tasks[t1]->timed_out = 0;
    rt_tasks[t1]->wait_deadline_ns = rt_dl_clock_ns() + 80000000ull;
    rt_ndl = 1;
    rt_dl_heap_push(t1);
    CHECK_EQ(rt_dl_wait_ms(), -1);
    rt_tc_advance(79);
    CHECK_EQ(rt_tasks[t1]->timed_out, 0);
    CHECK_EQ(rt_tasks[t1]->queued, 0);
    CHECK_EQ(rt_dl_wait_ms(), -1);
    rt_tc_advance(1);
    CHECK_EQ(rt_tasks[t1]->timed_out, 1);
    CHECK_EQ(rt_tasks[t1]->queued, 1);
    CHECK_EQ(rt_dl_heap_n, 0);
    CHECK_EQ(rt_dl_wait_ms(), -1);
    rt_dl_heap_remove(t1);
    rt_ndl = 0;
    rt_tasks[t1]->wait_deadline_ns = 0;
    rt_tasks[t1]->status = ST_READY;
    rt_tasks[t1]->timed_out = 0;
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_tc_off = 0;
    rt_dl_virt_clock = NULL;
}

int main(void) {
    t_init();
    RUN(unseeded_start_is_seed_zero);
    RUN(advance_moves_both_by_n);
    RUN(seeded_start_and_no_tick);
    RUN(refusals);
    RUN(virtual_clock_drives_dl_expire);
    T_DONE();
}
