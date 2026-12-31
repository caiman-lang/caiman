/* Areas stats/trace and text: the counters (counted in every build, lane 209), the one stats line and the stats record,
   trace lines (stdout, stderr, off), the step numbering that does not depend on the sink, run-time error messages,
   message buffers and the decode helpers. */
#include "harness.h"

/* Lane 209 S1: the counters move with CAIMAN_STATS off; rt_stats_on only decides whether the line prints. */
static void counters_move_in_every_build(void) {
    uint64_t a = rt_st_allocs, c = rt_st_bytes_copied, f = rt_st_frees, s = rt_st_sys[RT_SYS_READ], o = rt_st_sys[RT_SYS_OTHER];
    uint64_t site = rt_st_site[RT_SITE_BYTES], bn = rt_st_bytes_new, z = rt_st_bytes_zeroed;
    rt_stats_on = 0;
    rt_stat_alloc(100, 1, 1, RT_SITE_BYTES);
    CHECK_EQ(rt_st_allocs, a + 1);
    CHECK_EQ(rt_st_site[RT_SITE_BYTES], site + 1);
    CHECK_EQ(rt_st_bytes_new, bn + 1);
    CHECK_EQ(rt_st_bytes_zeroed, z + 100);
    rt_stat_copy(50);
    CHECK_EQ(rt_st_bytes_copied, c + 50);
    rt_stat_copy_user(8);
    CHECK_EQ(rt_st_bytes_copied, c + 58);               /* a user-space copy also counts as copied */
    rt_stat_free(100);
    CHECK_EQ(rt_st_frees, f + 1);
    RT_SYS(RT_SYS_READ);
    CHECK_EQ(rt_st_sys[RT_SYS_READ], s + 1);
    RT_SYS_ADD(RT_SYS_OTHER, 7);
    CHECK_EQ(rt_st_sys[RT_SYS_OTHER], o + 7);
    CHECK(rt_st_peak_bytes >= rt_st_live_bytes);
    rt_stats_on = 1;
    rt_stat_alloc(100, 1, 1, RT_SITE_BYTES);
    CHECK_EQ(rt_st_allocs, a + 2);
    rt_stat_free(100);
    rt_stats_on = 0;
}

/* The line's keys are the record's names, in the same order (`stats: ` then name=value pairs). */
static void the_line_keys_are_the_record_names(void) {
    uint64_t vals[RT_STATS_N];
    int fds[2], i, saved;
    char buf[2048], *p;
    ssize_t n;
    for (i = 0; i < RT_STATS_N; i++) vals[i] = (uint64_t)(1000 + i);
    CHECK(pipe(fds) == 0);
    saved = dup(2);
    dup2(fds[1], 2);
    rt_stats_line(vals);
    dup2(saved, 2);
    close(saved);
    close(fds[1]);
    n = read(fds[0], buf, sizeof buf - 1);
    close(fds[0]);
    CHECK(n > 0);
    buf[n] = 0;
    CHECK(strncmp(buf, "stats: ", 7) == 0);
    p = buf + 7;
    for (i = 0; i < RT_STATS_N; i++) {
        size_t kl = strlen(rt_stats_names[i]);
        char want[32];
        CHECK(strncmp(p, rt_stats_names[i], kl) == 0 && p[kl] == '=');
        snprintf(want, sizeof want, "%d", 1000 + i);
        CHECK(strncmp(p + kl + 1, want, strlen(want)) == 0);
        p += kl + 1 + strlen(want);
        CHECK(*p == (i + 1 < RT_STATS_N ? ' ' : '\n'));
        p++;
    }
}

/* Reads the record at path into buf (0 on success) and checks it is one object ending in a newline. */
static int t_read_record(const char* path, char* buf, size_t cap) {
    FILE* f = fopen(path, "r");
    size_t n;
    if (f == NULL) return 1;
    n = fread(buf, 1, cap - 1, f);
    fclose(f);
    buf[n] = 0;
    return (n > 2 && buf[0] == '{' && buf[n - 2] == '}' && buf[n - 1] == '\n') ? 0 : 1;
}

/* The value of "name": in a record, or -1. */
static long long t_record_value(const char* rec, const char* name) {
    char key[64];
    const char* p;
    snprintf(key, sizeof key, "\"%s\":", name);
    p = strstr(rec, key);
    return p == NULL ? -1 : strtoll(p + strlen(key), NULL, 10);
}

/* Lane 209 S3: the record holds the schema, shard 0, every value of the line under its name, and user_ns and sys_ns. */
static void the_record_has_every_value_of_the_line(void) {
    uint64_t vals[RT_STATS_N];
    char rec[4096];
    const char* path = "stats_record_test.json";
    int i;
    for (i = 0; i < RT_STATS_N; i++) vals[i] = (uint64_t)(7 * i + 3);
    vals[5] = UINT64_C(18446744073709551615);            /* the widest value fits */
    unlink(path);
    memcpy(rt_stats_json_path, path, strlen(path) + 1);
    rt_stats_json(vals);
    CHECK(t_read_record(path, rec, sizeof rec) == 0);
    CHECK(strncmp(rec, "{\"schema\":\"caiman-stats/1\",\"shard\":0,", 37) == 0);
    for (i = 0; i < RT_STATS_N; i++) if (i != 5) CHECK_EQ(t_record_value(rec, rt_stats_names[i]), (long long)vals[i]);
    CHECK(strstr(rec, "\"bytes_copied\":18446744073709551615,") != NULL);
    CHECK(t_record_value(rec, "user_ns") >= 0);
    CHECK(t_record_value(rec, "sys_ns") >= 0);
    rt_stats_json_path[0] = 0;
    unlink(path);
}

static void the_stats_line_has_every_key_in_order(void) {
    rt_stats_on = 1;
    rt_st_allocs = 5; rt_st_frees = 2; rt_st_live = 3; rt_st_bytes_new = 700;
    rt_exit(1);
}
static void stats_line_check(void) {
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, "stats: allocs=5 frees=2 live=3 bytes_new=700 peak_live_bytes="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " bytes_copied="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " bytes_zeroed="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " dispatches="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " alloc_block="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " sys_read="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " sys_other="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " chans_freed="));
    /* Lane 134: the capacities of the task table, the channel table and the tombstone table close the line. */
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " task_cap="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " chan_cap="));
    CHECK(t_expect_fail(the_stats_line_has_every_key_in_order, " dead_cap="));
}

static void trace_to_stderr(void) {
    rt_buf m;
    rt_trace_mode = 2;
    rt_step = 6;
    memset(&m, 0, sizeof m);
    rt_rf(&m, 0);
    rt_b_str(&m, "hello");
    rt_logbuf(&m);
    rt_trace_text("print");                             /* uses the scratch buffer */
    rt_exit(1);
}
static void trace_off(void) {
    rt_buf m;
    rt_trace_mode = 0;
    rt_step = 6;
    memset(&m, 0, sizeof m);
    rt_rf(&m, 0);
    rt_logbuf(&m);
    rt_untraced();
    rt_fail_s("after two steps");
}
static void trace_lines_are_numbered_and_the_number_does_not_depend_on_the_sink(void) {
    CHECK(t_expect_fail(trace_to_stderr, "step 7: riverflow 0 hello\n"));
    CHECK(t_expect_fail(trace_to_stderr, "step 8: riverflow 0 print: \n"));
    CHECK(t_expect_fail(trace_off, "error: runtime error in `main`: after two steps"));
    rt_trace_mode = 0;
    rt_step = 10;
    rt_untraced();
    CHECK_EQ(rt_step, 11);
    CHECK_EQ(rt_tracing(), 0);
    rt_trace_mode = 1;
    CHECK_EQ(rt_tracing(), 1);
    rt_trace_mode = 0;
}

static void a_failure_names_the_riverflow_and_ends_with_status_1(void) {
    rt_fail_s("boom");
}
static void failure_message(void) {
    CHECK(t_expect_fail(a_failure_names_the_riverflow_and_ends_with_status_1, "error: runtime error in `main`: boom"));
}

static void message_buffers_grow_and_format_numbers(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "n=");
    rt_b_int(&m, -42);
    rt_b_str(&m, " u=");
    rt_b_uint(&m, 18446744073709551615ULL);
    CHECK_EQ(m.n, strlen("n=-42 u=18446744073709551615"));
    CHECK(memcmp(m.p, "n=-42 u=18446744073709551615", m.n) == 0);
    for (int i = 0; i < 1000; i++) rt_b_str(&m, "0123456789");
    CHECK_EQ(m.n, 28 + 10000);
    CHECK(m.cap >= m.n && (m.cap & (m.cap - 1)) == 0);  /* doubles from 64 */
    rt_buf_free(&m);
    CHECK(m.p == NULL && m.n == 0 && m.cap == 0);
    rt_buf_free(&m);                                     /* freeing twice is harmless */
}

static void str_helpers(void) {
    rt_str a = {"foo", 3, NULL}, b = {"barbaz", 6, NULL};
    rt_str c = rt_str_cat(a, b);
    CHECK(rt_str_is(c, "foobarbaz"));
    CHECK(!rt_str_is(c, "foobarba"));
    CHECK(!rt_str_is(c, "foobarbaz!"));
    rt_str e = rt_str_cat((rt_str){"", 0, NULL}, (rt_str){"", 0, NULL});
    CHECK_EQ(e.n, 0);
    char out[24];
    CHECK_EQ(rt_fmt_u(out, 0), 1);
    CHECK(out[0] == '0');
    CHECK_EQ(rt_fmt_u(out, 1234567890123ULL), 13);
    CHECK(memcmp(out, "1234567890123", 13) == 0);
}

static void decode_finds_the_first_pair_and_checks_ranges(void) {
    rt_str raw = {"a=1;bad;b=22;a=3;c=", 19, NULL}, v;
    CHECK(rt_dec_find(raw, "a", 1, &v));
    CHECK(rt_str_is(v, "1"));                            /* the first one */
    CHECK(rt_dec_find(raw, "b", 1, &v));
    CHECK(rt_str_is(v, "22"));
    CHECK(rt_dec_find(raw, "c", 1, &v));
    CHECK_EQ(v.n, 0);                                    /* present, empty */
    CHECK(!rt_dec_find(raw, "bad", 3, &v));              /* a piece without = is skipped */
    CHECK(!rt_dec_find(raw, "z", 1, &v));
    CHECK(!rt_dec_find(raw, "", 0, &v));
    uint64_t out = 0;
    CHECK(rt_dec_int((rt_str){"127", 3, NULL}, 128, 127, &out) && out == 127);
    CHECK(rt_dec_int((rt_str){"-128", 4, NULL}, 128, 127, &out) && (int64_t)out == -128);
    CHECK(!rt_dec_int((rt_str){"128", 3, NULL}, 128, 127, &out));
    CHECK(!rt_dec_int((rt_str){"-129", 4, NULL}, 128, 127, &out));
    CHECK(!rt_dec_int((rt_str){"", 0, NULL}, 128, 127, &out));
    CHECK(!rt_dec_int((rt_str){"+", 1, NULL}, 128, 127, &out));
    CHECK(!rt_dec_int((rt_str){"1x", 2, NULL}, 128, 127, &out));
    CHECK(rt_dec_int((rt_str){"+5", 2, NULL}, 128, 127, &out) && out == 5);
    CHECK(!rt_dec_int((rt_str){"99999999999999999999999999999999999999999999999999", 50, NULL}, 128, 127, &out));   /* beyond 2^64: rejected */
    CHECK(rt_dec_int((rt_str){"18446744073709551615", 20, NULL}, 0, UINT64_MAX, &out) && out == UINT64_MAX);   /* UInt64 max */
    CHECK(!rt_dec_int((rt_str){"18446744073709551616", 20, NULL}, 0, UINT64_MAX, &out));                  /* one past it */
    CHECK(rt_dec_int((rt_str){"-9223372036854775808", 20, NULL}, UINT64_C(9223372036854775808), INT64_MAX, &out) && (int64_t)out == INT64_MIN);
    CHECK(!rt_dec_int((rt_str){"-9223372036854775809", 20, NULL}, UINT64_C(9223372036854775808), INT64_MAX, &out));
    CHECK(!rt_dec_int((rt_str){"9223372036854775808", 19, NULL}, UINT64_C(9223372036854775808), INT64_MAX, &out));
    CHECK(rt_dec_int((rt_str){"-0", 2, NULL}, 0, UINT64_MAX, &out) && out == 0);                           /* -0 in an unsigned width */
    CHECK(!rt_dec_int((rt_str){"-1", 2, NULL}, 0, UINT64_MAX, &out));
}

/* SIGTERM writes the record when CAIMAN_STATS_JSON named a path, with the same values as the line (lane 209 S3). */
static void sigterm_writes_the_record(void) {
    int fds[2], st = 0;
    char buf[2048], rec[4096];
    const char* path = "stats_record_sigterm.json";
    ssize_t n;
    pid_t pid;
    unlink(path);
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        rt_stats_on = 1;
        rt_st_allocs = 11;
        rt_st_sys[RT_SYS_CLOSE] = 4;
        memcpy(rt_stats_json_path, path, strlen(path) + 1);
        signal(SIGTERM, rt_on_sigterm);
        kill(getpid(), SIGTERM);
        RT_TERM_POINT(); /* an AddressSanitizer build leaves the process to the safe point; a plain one is gone already */
        pause();
        _exit(77);
    }
    close(fds[1]);
    n = read(fds[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    close(fds[0]);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, "stats: allocs=11 ") != NULL);
    CHECK(strstr(buf, " sys_close=4 ") != NULL);
    CHECK(t_read_record(path, rec, sizeof rec) == 0);
    CHECK_EQ(t_record_value(rec, "allocs"), 11);
    CHECK_EQ(t_record_value(rec, "sys_close"), 4);
    CHECK_EQ(t_record_value(rec, "shard"), 0);
    unlink(path);
}

/* SIGTERM ends the process with status 0 after one stats line (the broker's clean stop); only _exit and write(2). */
static void sigterm_prints_the_stats_line_and_exits_zero(void) {
    int fds[2], st = 0;
    char buf[2048];
    ssize_t n;
    pid_t pid;
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        rt_stats_on = 1;
        rt_st_allocs = 9;
        signal(SIGTERM, rt_on_sigterm);
        kill(getpid(), SIGTERM);
        RT_TERM_POINT(); /* an AddressSanitizer build leaves the process to the safe point; a plain one is gone already */
        pause();
        _exit(77);
    }
    close(fds[1]);
    n = read(fds[0], buf, sizeof buf - 1);
    buf[n > 0 ? n : 0] = 0;
    close(fds[0]);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, "stats: allocs=9 ") != NULL);
}

/* Lane 373 (B-1053): rt_stat_get(i) reads slot i of rt_stats_fill, the same 34 values the line and the record carry. */
static void stat_get_reads_the_counters(void) {
    uint64_t vals[RT_STATS_N], a = rt_st_allocs, w = rt_st_sys[RT_SYS_WRITE], o = rt_st_sys[RT_SYS_OPEN], z = rt_st_bytes_zeroed;
    int i;
    rt_stat_alloc(64, 1, 1, RT_SITE_BYTES);
    RT_SYS(RT_SYS_WRITE);
    RT_SYS(RT_SYS_WRITE);
    RT_SYS(RT_SYS_OPEN);
    CHECK_EQ(rt_stat_get(0), (int64_t)(a + 1));          /* allocs */
    CHECK_EQ(rt_stat_get(18), (int64_t)(w + 2));         /* sys_write */
    CHECK_EQ(rt_stat_get(23), (int64_t)(o + 1));         /* sys_open */
    CHECK_EQ(rt_stat_get(6), (int64_t)(z + 64));         /* bytes_zeroed */
    CHECK_EQ(rt_stat_get(33), 0);                        /* frames_inline is the zero slot */
    rt_stats_fill(vals);
    for (i = 0; i < RT_STATS_N; i++) CHECK_EQ(rt_stat_get(i), (int64_t)vals[i]);
    CHECK_EQ(rt_stat_get(-1), -1);
    CHECK_EQ(rt_stat_get(RT_STATS_N), -1);
    CHECK_EQ(rt_stat_get(100000), -1);
    CHECK_EQ(rt_stat_get(INT64_MIN), -1);
    CHECK_EQ(rt_stat_get(INT64_MAX), -1);
    rt_stat_free(64);
}

/* A counter above 2^63 - 1 is clamped to it (D1), and the fill leaves the counters alone. */
static void stat_get_clamps_a_counter_above_the_int_range(void) {
    uint64_t saved = rt_st_steps, before[RT_STATS_N], after[RT_STATS_N];
    rt_st_steps = UINT64_MAX;
    CHECK_EQ(rt_stat_get(30), INT64_MAX);
    rt_st_steps = UINT64_C(9223372036854775807);
    CHECK_EQ(rt_stat_get(30), INT64_MAX);
    rt_st_steps = UINT64_C(9223372036854775806);
    CHECK_EQ(rt_stat_get(30), INT64_MAX - 1);
    rt_st_steps = saved;
    rt_stats_fill(before);
    (void)rt_stat_get(0);
    rt_stats_fill(after);
    CHECK(memcmp(before, after, sizeof before) == 0);    /* reading moves no counter */
}

int main(void) {
    t_init();
    RUN(counters_move_in_every_build);
    RUN(the_line_keys_are_the_record_names);
    RUN(the_record_has_every_value_of_the_line);
    RUN(stat_get_reads_the_counters);
    RUN(stat_get_clamps_a_counter_above_the_int_range);
    RUN(stats_line_check);
    RUN(trace_lines_are_numbered_and_the_number_does_not_depend_on_the_sink);
    RUN(failure_message);
    RUN(sigterm_prints_the_stats_line_and_exits_zero);
    RUN(sigterm_writes_the_record);
    RUN(message_buffers_grow_and_format_numbers);
    RUN(str_helpers);
    RUN(decode_finds_the_first_pair_and_checks_ranges);
    T_DONE();
}
