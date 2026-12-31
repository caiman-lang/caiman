/* Area main: the stack budget, the program driver on a big stack, the bench region and the Vec swap error (lane 149: these
   pieces had no unit test). The driver ends the process (rt_exit), so it runs in a forked child. */
#include "harness.h"

/* The default is a macro the compiler may define ahead of the runtime (the `stack_mb` of the entry package's manifest, lane 393,
   B-478); the runtime keeps 128 when it does not. Whatever the value, it is a whole number of MiB in the manifest's range. */
_Static_assert(RT_STACK_MB_DEFAULT >= 1 && RT_STACK_MB_DEFAULT <= 1048576, "RT_STACK_MB_DEFAULT is from 1 to 1048576 MiB");

static void the_stack_budget_defaults_and_follows_the_environment(void) {
    unsetenv("CAIMAN_STACK_MB");
    CHECK_EQ(rt_stack_bytes(), (size_t)RT_STACK_MB_DEFAULT * 1024 * 1024);
    setenv("CAIMAN_STACK_MB", "3", 1);
    CHECK_EQ(rt_stack_bytes(), (size_t)3 * 1024 * 1024);
    setenv("CAIMAN_STACK_MB", "0", 1);
    CHECK_EQ(rt_stack_bytes(), (size_t)RT_STACK_MB_DEFAULT * 1024 * 1024);
    unsetenv("CAIMAN_STACK_MB");
}

static void the_driver_runs_a_finished_program_on_the_big_stack_and_exits_zero(void) {
    int st = 0;
    pid_t pid;
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        rt_fhdr* root = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
        rt_trace_mode = 0;
        setenv("CAIMAN_STACK_MB", "2", 1);
        (void)rt_main_big(root);
        _exit(77); /* rt_main ends the process */
    }
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
}

static void the_big_stack_entry_runs_the_program_on_the_current_stack(void) {
    int st = 0;
    pid_t pid;
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        rt_fhdr* root = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
        rt_trace_mode = 0;
        rt_big_run(root);
        _exit(77); /* rt_main ends the process */
    }
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
}

static void the_bench_region_prints_one_line_with_the_count(void) {
    int fds[2], st = 0;
    char buf[512];
    ssize_t n;
    pid_t pid;
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        setenv("CAIMAN_BENCH_NO_COUNTERS", "1", 1);
        rt_bench_start();
        rt_bench_stop(1234);
        _exit(0);
    }
    close(fds[1]);
    n = read(fds[0], buf, sizeof buf - 1);
    CHECK(n > 0);
    buf[n] = 0;
    close(fds[0]);
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    CHECK(strstr(buf, "@@BENCH n=1234 src=wall") != NULL);
}

static void a_vec_swap_miss_names_both_indexes(void) {
    rt_vec_swap_oob(3, 1, 9);
}

/* ---- Lane 528 (B-473): rt_chan_tables_release frees rt_chans, rt_cfree and rt_dead_tab at exit when no channel record is left.
   Each case runs in a forked child: a channel made after the release would need the tables again, and the release is one-way.
   A child's failed CHECK exits 1, which the parent sees. ---- */
static void t_in_child(t_fn f) {
    int st = 0;
    pid_t pid;
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        f();
        fflush(stdout);
        _exit(0);
    }
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
}

/* `n` local channels made by a riverflow other than main, each given a message, then freed by its finish (the creator-finish reclaim):
   every used slot is the dead sentinel, and the tombstone table exists. Returns the riverflow's slot. */
static int reclaimed_chans(int n) {
    int w = t_new_slot("w"), k;
    int64_t v = 7;
    rt_cur = w;
    for (k = 0; k < n; k++) {
        int ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 1, NULL);
        CHECK_EQ(rt_chan_send(ci, &v), 0);
    }
    rt_reclaim_chans(rt_tasks[w]);
    rt_cur = 0;
    return w;
}
static int freed_chans(int n) {
    int w = reclaimed_chans(n), k;
    for (k = 0; k < rt_nchans; k++) CHECK(rt_chans[k] == &rt_dead_chan);
    return w;
}

static void release_frees_the_three_tables_when_every_used_slot_is_dead(void) {
    uint64_t live0, frees0;
    int cap = 0, dcap = 0;
    freed_chans(3);
    CHECK(rt_chans != NULL && rt_cfree != NULL && rt_dead_tab != NULL);
    cap = rt_capchans;
    dcap = rt_dead_cap;
    live0 = rt_st_live;
    frees0 = rt_st_frees;
    rt_chan_tables_release();
    CHECK(rt_chans == NULL && rt_cfree == NULL && rt_dead_tab == NULL);
    CHECK_EQ(live0 - rt_st_live, 3);
    CHECK_EQ(rt_st_frees - frees0, 3);
    CHECK_EQ(rt_capchans, cap);      /* chan_cap and dead_cap print what they printed before the release */
    CHECK_EQ(rt_dead_cap, dcap);
    CHECK(cap > 0 && dcap > 0);
}

static void release_twice_frees_nothing_the_second_time(void) {
    uint64_t live0, frees0;
    freed_chans(2);
    rt_chan_tables_release();
    live0 = rt_st_live;
    frees0 = rt_st_frees;
    rt_chan_tables_release();        /* with the pointers left set this is a double free under AddressSanitizer */
    CHECK_EQ(rt_st_live, live0);
    CHECK_EQ(rt_st_frees, frees0);
    CHECK(rt_chans == NULL && rt_cfree == NULL && rt_dead_tab == NULL);
}

static void release_keeps_the_tables_when_one_channel_is_live(void) {
    uint64_t live0, frees0;
    int ci, k;
    freed_chans(2);
    ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 0, NULL);   /* not local: nobody frees it; it takes a fresh or a reused slot */
    CHECK(rt_chans[ci] != &rt_dead_chan);
    live0 = rt_st_live;
    frees0 = rt_st_frees;
    rt_chan_tables_release();
    CHECK(rt_chans != NULL && rt_cfree != NULL && rt_dead_tab != NULL);
    CHECK_EQ(rt_st_live, live0);
    CHECK_EQ(rt_st_frees, frees0);
    for (k = 0; k < rt_nchans; k++) CHECK(rt_chans[k] == &rt_dead_chan || k == ci);
}

static void release_keeps_the_tables_when_the_live_channel_is_not_the_last_slot(void) {
    /* The live channel is slot 0 and the last used slot is dead: a test of the last slot alone would free the tables under it (validator note). */
    uint64_t live0;
    int ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 0, NULL);
    CHECK_EQ(ci, 0);
    reclaimed_chans(3);
    CHECK_EQ(rt_nchans, 4);
    CHECK(rt_chans[0] != &rt_dead_chan && rt_chans[3] == &rt_dead_chan);
    live0 = rt_st_live;
    rt_chan_tables_release();
    CHECK(rt_chans != NULL && rt_cfree != NULL && rt_dead_tab != NULL);
    CHECK_EQ(rt_st_live, live0);
}

static void release_keeps_the_tables_when_a_receiver_still_waits(void) {
    uint64_t live0;
    int w = t_new_slot("w"), ci, r = t_new_slot("r");
    rt_cur = w;
    ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 1, NULL);
    rt_cur = 0;
    rt_tasks[r]->status = ST_WRECV;           /* a receiver waits: the creator's finish keeps the channel (rt_reclaim_chans) */
    rt_tasks[r]->wait_arg = ci;
    rt_wl_add(rt_chans[ci], 0, r);
    rt_reclaim_chans(rt_tasks[w]);
    CHECK(rt_chans[ci] != &rt_dead_chan);
    live0 = rt_st_live;
    rt_chan_tables_release();
    CHECK(rt_chans != NULL && rt_cfree != NULL);
    CHECK_EQ(rt_st_live, live0);
}

static void release_with_no_channel_ever_made_does_nothing(void) {
    uint64_t live0 = rt_st_live, frees0 = rt_st_frees;
    CHECK(rt_chans == NULL && rt_cfree == NULL && rt_dead_tab == NULL);
    rt_chan_tables_release();
    CHECK_EQ(rt_st_live, live0);
    CHECK_EQ(rt_st_frees, frees0);
}

static void release_frees_the_two_tables_when_nothing_was_reclaimed_with_a_tombstone(void) {
    /* A freed channel whose slot is the dead sentinel without a tombstone (a counted free of lane 492's kind): rt_dead_tab is NULL. */
    uint64_t live0, frees0;
    int ci = rt_chan_new(2, POL_BLOCK, sizeof(int64_t), 0, NULL);
    rt_chan* c = rt_chans[ci];
    rt_chans[ci] = &rt_dead_chan;
    if (c->buf != NULL) rt_free_block(c->buf);
    rt_free_block(c);
    CHECK(rt_dead_tab == NULL);
    live0 = rt_st_live;
    frees0 = rt_st_frees;
    rt_chan_tables_release();
    CHECK(rt_chans == NULL && rt_cfree == NULL && rt_dead_tab == NULL);
    CHECK_EQ(live0 - rt_st_live, 2);
    CHECK_EQ(rt_st_frees - frees0, 2);
}

static void the_release_runs_in_rt_exit_before_the_stats_line_and_after_the_final_write(void) {
    /* rt_exit with every channel freed: the stats line (CAIMAN_STATS=1) counts the tables as freed. The child runs rt_exit(0) itself. */
    int fds[2], st = 0;
    char buf[4096];
    ssize_t n;
    pid_t pid;
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        freed_chans(2);
        rt_stats_on = 1;
        fprintf(stderr, "expect live=%llu\n", (unsigned long long)(rt_st_live - 3));   /* the two tables and the tombstone table go first */
        rt_exit(0);
    }
    close(fds[1]);
    {
        size_t got = 0;
        while ((n = read(fds[0], buf + got, sizeof buf - 1 - got)) > 0) got += (size_t)n;
        CHECK(got > 0);
        buf[got] = 0;
    }
    close(fds[0]);
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st) && WEXITSTATUS(st) == 0);
    CHECK(strstr(buf, "stats:") != NULL);
    {
        char want[48];
        unsigned long long lv = 0;
        const char* e = strstr(buf, "expect live=");
        CHECK(e != NULL && sscanf(e, "expect live=%llu", &lv) == 1);
        snprintf(want, sizeof want, " live=%llu ", lv);
        CHECK(strstr(strstr(buf, "stats:"), want) != NULL);   /* the stats line counts the tables as freed */
    }
    CHECK(strstr(buf, " chan_cap=8 ") != NULL);     /* the capacity keys keep their values */
    CHECK(strstr(buf, " dead_cap=16 ") != NULL);
}

static void each_release_case_in_a_child(void) {
    t_in_child(release_frees_the_three_tables_when_every_used_slot_is_dead);
    t_in_child(release_twice_frees_nothing_the_second_time);
    t_in_child(release_keeps_the_tables_when_one_channel_is_live);
    t_in_child(release_keeps_the_tables_when_the_live_channel_is_not_the_last_slot);
    t_in_child(release_keeps_the_tables_when_a_receiver_still_waits);
    t_in_child(release_with_no_channel_ever_made_does_nothing);
    t_in_child(release_frees_the_two_tables_when_nothing_was_reclaimed_with_a_tombstone);
    t_in_child(the_release_runs_in_rt_exit_before_the_stats_line_and_after_the_final_write);
}

int main(void) {
    t_init();
    RUN(the_stack_budget_defaults_and_follows_the_environment);
    RUN(the_driver_runs_a_finished_program_on_the_big_stack_and_exits_zero);
    RUN(the_big_stack_entry_runs_the_program_on_the_current_stack);
    RUN(the_bench_region_prints_one_line_with_the_count);
    CHECK(t_expect_fail(a_vec_swap_miss_names_both_indexes, "index out of range: `vec_swap` on a Vec of 3 element(s)"));
    RUN(each_release_case_in_a_child);
    T_DONE();
}
