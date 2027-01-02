/* Area sim: the virtual deadline clock (rt_sim_dl_clock_ns), the nanosecond clock a seeded run (and a --test-clock build) reads
   instead of the host's CLOCK_MONOTONIC. It is the seeded monotonic clock in milliseconds (rt_sim_mono0 + rt_sim_tick, what the
   interpreter and MIR expose as monotonic_ms) times one million, so it never reads the wall clock and never moves between two
   reads at the same tick. Installing it as rt_dl_virt_clock is what makes a deadline wait deterministic. */
#include "harness.h"

static int saved_seeded;
static int64_t saved_mono0, saved_wall0;
static uint64_t saved_tick;

static void save(void) {
    saved_seeded = rt_seeded;
    saved_mono0 = rt_sim_mono0;
    saved_wall0 = rt_sim_wall0;
    saved_tick = rt_sim_tick;
}
static void restore(void) {
    rt_seeded = saved_seeded;
    rt_sim_mono0 = saved_mono0;
    rt_sim_wall0 = saved_wall0;
    rt_sim_tick = saved_tick;
}

static void the_virtual_clock_is_the_seeded_monotonic_clock_in_nanoseconds(void) {
    uint64_t prev, now;
    int tick;
    save();
    rt_seeded = 1;
    rt_sim_mono0 = 0;
    rt_sim_tick = 0;
    CHECK_EQ(rt_sim_dl_clock_ns(), 0); /* no start, no tick: zero */
    rt_sim_mono0 = 1234;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(1234000000));
    rt_sim_tick = 1;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(1235000000));
    rt_sim_tick = 7;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(1241000000));
    /* One tick is exactly one millisecond, so one million nanoseconds. */
    rt_sim_mono0 = 0;
    rt_sim_tick = 0;
    prev = rt_sim_dl_clock_ns();
    for (tick = 1; tick <= 1000; tick++) {
        rt_sim_tick = (uint64_t)tick;
        now = rt_sim_dl_clock_ns();
        CHECK_EQ(now - prev, UINT64_C(1000000));
        prev = now;
    }
    /* It is the seeded monotonic clock the interpreter exposes, in nanoseconds. */
    for (tick = 0; tick < 8; tick++) {
        rt_sim_tick = (uint64_t)tick;
        CHECK_EQ(rt_sim_dl_clock_ns(), (uint64_t)rt_monotonic_ms() * UINT64_C(1000000));
    }
    /* And it follows the monotonic start, not the wall-clock start. */
    rt_sim_mono0 = 5000;
    rt_sim_wall0 = 900000;
    rt_sim_tick = 3;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(5003000000));
    CHECK(rt_wall_clock_ms() == 900003);
    CHECK(rt_sim_dl_clock_ns() / UINT64_C(1000000) != (uint64_t)rt_wall_clock_ms());
    restore();
}

static void the_deadline_clock_reads_the_virtual_clock_once_it_is_installed(void) {
    uint64_t a, b;
    save();
    rt_seeded = 1;
    rt_sim_mono0 = 77;
    rt_sim_tick = 0;
    rt_dl_virt_clock = rt_sim_dl_clock_ns;
#ifdef RT_DL_VIRTUAL_CLOCK
    CHECK_EQ(rt_dl_has_virtual_clock(), 1); /* a --test-clock build always has one */
#else
    CHECK_EQ(rt_dl_has_virtual_clock(), 1);
#endif
    CHECK_EQ(rt_dl_clock_ns(), UINT64_C(77000000));
    a = rt_dl_clock_ns();
    b = rt_dl_clock_ns();
    CHECK_EQ(a, b); /* the same tick reads the same nanoseconds: no host time leaks in */
    rt_sim_tick = 5;
    CHECK_EQ(rt_dl_clock_ns(), UINT64_C(82000000));
    CHECK_EQ(rt_dl_clock_ns(), rt_sim_dl_clock_ns());
    /* Taken out again, the deadline clock is the host's monotonic clock. */
    rt_dl_virt_clock = NULL;
#ifndef RT_DL_VIRTUAL_CLOCK
    CHECK_EQ(rt_dl_has_virtual_clock(), 0);
#endif
    rt_seeded = 0;
    a = rt_os_clock_ns();
    b = rt_dl_clock_ns();
    CHECK(b >= a); /* real monotonic time, and it never goes back */
    restore();
}

static void the_largest_start_that_fits_keeps_exact_nanoseconds(void) {
    save();
    rt_seeded = 1;
    rt_sim_tick = 0;
    rt_sim_mono0 = 18000000000000;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(18000000000000000000));
    rt_sim_tick = 1;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(18000000000001000000)); /* one tick is one millisecond */
    CHECK_EQ(rt_sim_dl_clock_ns(), (uint64_t)rt_monotonic_ms() * UINT64_C(1000000));
    /* 18446744073709 ms is the largest whole-millisecond start whose nanoseconds still fit in 64 bits. */
    rt_sim_tick = 0;
    rt_sim_mono0 = 18446744073709;
    CHECK_EQ(rt_sim_dl_clock_ns(), UINT64_C(18446744073709000000));
    CHECK_EQ(rt_sim_dl_clock_ns() / UINT64_C(1000000), UINT64_C(18446744073709));
    CHECK_EQ(rt_sim_dl_clock_ns(), (uint64_t)rt_monotonic_ms() * UINT64_C(1000000));
    /* One tick more is one millisecond past the bound: the multiply wraps modulo 2^64, so the answer is below the one before it
       (a seeded run's start is never that large; this is the edge, stated). */
    rt_sim_tick = 1;
    CHECK(rt_sim_dl_clock_ns() < UINT64_C(18446744073709000000));
    restore();
}

int main(void) {
    t_init();
    RUN(the_virtual_clock_is_the_seeded_monotonic_clock_in_nanoseconds);
    RUN(the_deadline_clock_reads_the_virtual_clock_once_it_is_installed);
    RUN(the_largest_start_that_fits_keeps_exact_nanoseconds);
    T_DONE();
}
