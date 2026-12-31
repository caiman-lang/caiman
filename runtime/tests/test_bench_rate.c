/* Area bench rate: the open-loop rate code of a `--rate` bench build (lane 050, runtime/rt_bench_rate.h): the bucket table
   (the Rust side, benchrun.rs, checks the same table), the bucket midpoints (within 1/128 of any value in the bucket) and
   the schedule (every call of the schedule is counted once). */
#include "harness.h"
#include "../rt_bench_rate.h"

static void bucket_table(void) {
    static const struct { uint64_t v; int idx; } t[] = {
        {0, 0}, {1, 1}, {127, 127}, {128, 128}, {129, 128}, {130, 129}, {255, 191}, {256, 192}, {1000, 317},
        {123456789ULL, 1397}, {1099511627776ULL, 2240}, {18446744073709551615ULL, 3775},
    };
    for (size_t k = 0; k < sizeof t / sizeof t[0]; k++) CHECK_EQ(rt_bench_bucket(t[k].v), t[k].idx);
}

static void bucket_midpoint_error(void) {
    uint64_t v;
    for (v = 128; v <= 2000000; v = v < 70000 ? v + 1 : v + 997) {
        int i = rt_bench_bucket(v);
        uint64_t e = (uint64_t)(i - 128) / 64 + 7, m = 64 + (uint64_t)(i - 128) % 64, shift = e - 6;
        uint64_t mid = (m << shift) + ((1ULL << shift) >> 1), d = mid > v ? mid - v : v - mid;
        CHECK(d * 128 <= v);
    }
}

static void schedule_counts_every_call(void) {
    uint64_t total = 0, i;
    int b;
    setenv("CAIMAN_BENCH_RATE", "1000000", 1);
    rt_bench_rate_start();
    for (i = 0; i < 1000; i++) {
        rt_bench_rate_wait((int64_t)i);
        rt_bench_rate_done((int64_t)i);
    }
    for (b = 0; b < RT_RATE_NB; b++) total += rt_rate_hist[b];
    CHECK_EQ(total, 1000);
    CHECK(rt_rate_due >= rt_rate_t0 + 999000); /* call 999 was due 999 us after t0 at 1e6 calls per second */
}

/* rt_bench_rate_stop writes the one @@RATE line on fd 2, so fd 2 is a pipe for the call; the buckets of the line hold the
   1000 calls that schedule_counts_every_call counted (this test runs after it). */
static void stop_writes_one_line_with_every_call(void) {
    char buf[16384];                     /* stop flushes its 4096-byte buffer in pieces: a line with many buckets is longer */
    int saved, fds[2];
    ssize_t n = 0, r;
    char* p;
    unsigned long long total = 0, count;
    fflush(stderr);
    saved = dup(2);
    CHECK(saved >= 0);
    CHECK(pipe(fds) == 0);
    CHECK(dup2(fds[1], 2) == 2);
    rt_bench_rate_stop(1000);
    CHECK(dup2(saved, 2) == 2);
    close(saved);
    close(fds[1]);
    while ((r = read(fds[0], buf + n, sizeof buf - 1 - (size_t)n)) > 0) n += r;
    close(fds[0]);
    buf[n] = 0;
    CHECK(strncmp(buf, "@@RATE n=1000 rate=", strlen("@@RATE n=1000 rate=")) == 0);
    CHECK(strstr(buf, " wall_ns=") != NULL);
    CHECK(strstr(buf, " late=") != NULL);
    CHECK(strstr(buf, " max_ns=") != NULL);
    CHECK(strstr(buf, " buckets=") != NULL);
    CHECK(n > 0 && buf[n - 1] == '\n');
    CHECK(strchr(buf, '\n') == buf + n - 1);
    p = strstr(buf, " buckets=") + strlen(" buckets=");
    while (*p != '\n') { /* index:count pairs, each followed by a comma */
        char* end;
        CHECK(*p >= '0' && *p <= '9');
        (void)strtoull(p, &end, 10);
        CHECK(*end == ':' && end[1] >= '0' && end[1] <= '9');
        count = strtoull(end + 1, &end, 10);
        CHECK(*end == ',');
        total += count;
        p = end + 1;
    }
    CHECK_EQ(total, 1000);
}

int main(void) {
    t_init();
    RUN(bucket_table);
    RUN(bucket_midpoint_error);
    RUN(schedule_counts_every_call);
    RUN(stop_writes_one_line_with_every_call);
    T_DONE();
}
