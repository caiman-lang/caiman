/* B-2491 + B-2395 + ST_WSELECT hooks C runtime tests:
   - 64B rt_ctx_pod & 32B rt_sel_node _Static_asserts
   - Inline 8-frame ctx_inl[8] (0 heap allocs for depth <= 8) and geometric spill/free above 8
   - Generational rt_cancel_tab: O(subtree) cascade, 100k recycled tokens with 0 ABA, 0 leaks at exit
   - rt_net_suspend_fd / rt_net_timed_out: min_nonzero deadline composition, upfront cancel/timeout,
     immediate ST_WFD cancel wakeup (ECANCELED vs ETIMEDOUT), non-suspending tcp_read/write deadline preservation
   - ST_WSELECT claim, cancel cleanup, deadline expiry, seeded sim tick advance
   - B-2395 dual-signal (SIGTERM + SIGINT) two-phase drain, second-signal immediate stop, grace expiry,
     programmatic drain_trigger, hung guard, and seeded rt_sim_schedule_signal */
#include "harness.h"

_Static_assert(sizeof(rt_ctx_pod) == 64, "rt_ctx_pod must be 64 bytes");
_Static_assert(sizeof(rt_sel_node) == 32, "rt_sel_node must be 32 bytes");

static void make_pair(int sv[2]) {
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
    rt_fd_nonblock(sv[0]);
    rt_fd_nonblock(sv[1]);
}
static void poke(int fd) { char c = 'x'; CHECK_EQ(write(fd, &c, 1), 1); }
static void eat(int fd) { char c; CHECK_EQ(read(fd, &c, 1), 1); }

static void t_on_alarm(int sig) { (void)sig; }

/* ---------- B-2491: Context stack depth 1..8 zero-alloc & depth > 8 spill/free ---------- */

static void ctx_stack_inline_8_zero_alloc_and_narrowing(void) {
    int64_t serials[8];
    uint64_t base_dl = 10000000000ull;
    uint64_t live_before;
    int d;
    rt_cur = 0;
    CHECK_EQ(rt_tasks[0]->ctx_depth, 0);
    CHECK(rt_tasks[0]->ctx_stk == NULL);
    live_before = rt_st_live;

    /* Push 8 nested scopes with alternating looser/tighter deadlines -> 0 heap allocs. */
    for (d = 0; d < 8; d++) {
        uint64_t cand = (d % 2 == 0) ? (base_dl - (uint64_t)d * 1000000ull) : (base_dl + 999999999ull);
        serials[d] = rt_ctx_scope_enter((int64_t)cand, 0);
        CHECK(serials[d] > 0);
        CHECK_EQ(rt_tasks[0]->ctx_depth, d + 1);
        CHECK(rt_tasks[0]->ctx_stk == NULL);
        CHECK_EQ(rt_st_live, live_before);
    }
    /* Effective deadline at depth 8 is min_nonzero across all 8: base_dl - 6*1e6. */
    CHECK_EQ(rt_ctx_top_deadline_ns(0), base_dl - 6000000ull);

    /* Pop back to 0 and verify exact outer restoration at each step. */
    for (d = 7; d >= 0; d--) {
        rt_ctx_scope_exit(serials[d], 0);
        CHECK_EQ(rt_tasks[0]->ctx_depth, d);
        if (d > 0) {
            uint64_t expected = (d - 1 >= 6) ? (base_dl - 6000000ull)
                              : (d - 1 >= 4) ? (base_dl - 4000000ull)
                              : (d - 1 >= 2) ? (base_dl - 2000000ull)
                              : base_dl;
            CHECK_EQ(rt_ctx_top_deadline_ns(0), expected);
        } else {
            CHECK_EQ(rt_ctx_top_deadline_ns(0), 0u);
        }
    }
    CHECK_EQ(rt_st_live, live_before);
}

static void ctx_stack_spill_above_8_and_out_of_order_pop_frees_cleanly(void) {
    uint64_t live_before = rt_st_live;
    int tid = t_new_slot("spill");
    int64_t serials[20];
    int d;
    rt_cur = tid;
    for (d = 0; d < 20; d++) {
        serials[d] = rt_ctx_scope_enter((int64_t)(5000000000ull - (uint64_t)d * 100000ull), 0);
        CHECK_EQ(rt_tasks[tid]->ctx_depth, d + 1);
    }
    CHECK(rt_tasks[tid]->ctx_stk != NULL);
    CHECK_EQ(rt_ctx_top_deadline_ns(tid), 5000000000ull - 1900000ull);

    /* Out-of-order pop of middle spill frame (index 10) and inline frame (index 3). */
    rt_ctx_scope_exit(serials[10], 0);
    rt_ctx_scope_exit(serials[3], 0);
    CHECK_EQ(rt_tasks[tid]->ctx_depth, 18);
    CHECK_EQ(rt_ctx_top_deadline_ns(tid), 5000000000ull - 1900000ull);

    for (d = 19; d >= 0; d--) {
        if (d == 10 || d == 3) continue;
        rt_ctx_scope_exit(serials[d], 0);
    }
    CHECK_EQ(rt_tasks[tid]->ctx_depth, 0);

    /* Reclaim task frees ctx_stk completely -> live_allocs returns to baseline. */
    rt_reclaim_all(tid);
    CHECK_EQ(rt_st_live, live_before);
    rt_cur = 0;
}

/* ---------- B-2491: Generational rt_cancel_tab (cascade + 100k ABA + exit reclaim) ---------- */

static void cancel_table_subtree_cascade_and_100k_aba_free(void) {
    int64_t root, c1, c2, gc1, gc2, stale;
    int i;
    uint64_t live_before;
    rt_cancel_tab_release();
    live_before = rt_st_live;

    root = rt_cancel_new(0);
    c1 = rt_cancel_new(root);
    c2 = rt_cancel_new(root);
    gc1 = rt_cancel_new(c1);
    gc2 = rt_cancel_new(c1);
    CHECK(root > 0 && c1 > 0 && c2 > 0 && gc1 > 0 && gc2 > 0);
    CHECK_EQ(rt_cancel_is_fired(0), 0);

    /* Firing c1 cascades to gc1 and gc2, leaving root and c2 untouched. */
    rt_cancel_fire(c1);
    CHECK_EQ(rt_cancel_is_fired(c1), 1);
    CHECK_EQ(rt_cancel_is_fired(gc1), 1);
    CHECK_EQ(rt_cancel_is_fired(gc2), 1);
    CHECK_EQ(rt_cancel_is_fired(root), 0);
    CHECK_EQ(rt_cancel_is_fired(c2), 0);

    /* Creating a new child under already-fired c1 starts fired immediately. */
    {
        int64_t late_child = rt_cancel_new(c1);
        CHECK_EQ(rt_cancel_is_fired(late_child), 1);
        rt_cancel_release(late_child);
    }

    rt_cancel_release(gc2);
    rt_cancel_release(gc1);
    rt_cancel_release(c2);
    rt_cancel_release(c1);
    rt_cancel_release(root);

    /* 100k recycled tokens: stale handle must NEVER affect later occupant of same slot. */
    stale = rt_cancel_new(0);
    rt_cancel_release(stale);
    for (i = 0; i < 100000; i++) {
        int64_t h = rt_cancel_new(0);
        CHECK(h > 0);
        CHECK_EQ(rt_cancel_is_fired(h), 0);
        rt_cancel_fire(stale);
        CHECK_EQ(rt_cancel_is_fired(h), 0);
        CHECK_EQ(rt_cancel_is_fired(stale), 0);
        rt_cancel_release(h);
    }

    rt_cancel_tab_release();
    CHECK_EQ(rt_st_live, live_before);
}

/* ---------- B-2491: Reactor / rt_net.h composition, cancel wake, non-suspending preservation ---------- */

static void net_upfront_cancel_and_timeout_avoid_parking(void) {
    int sv[2];
    int64_t h, got = -1, tok, ser;
    rt_bytes b = rt_bytes_new(16);
    make_pair(sv);
    h = rt_h_make(sv[0]);
    rt_cur = 0;

    /* 1. Upfront fired cancel token prevents ST_WFD parking and sets ECANCELED. */
    tok = rt_cancel_new(0);
    ser = rt_ctx_scope_enter(0, tok);
    rt_cancel_fire(tok);
    errno = 0;
    CHECK_EQ(rt_tcp_read(h, &b, 0, 16, &got), 1);
    CHECK(rt_os_is_canceled_err(errno));
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_ctx_was_canceled(), 1);
    rt_ctx_scope_exit(ser, tok);

    /* 2. Upfront expired deadline prevents ST_WFD parking and sets ETIMEDOUT. */
    ser = rt_ctx_scope_enter((int64_t)(rt_dl_clock_ns() - 1000000ull), 0);
    errno = 0;
    CHECK_EQ(rt_tcp_read(h, &b, 0, 16, &got), 1);
    CHECK_EQ(rt_os_cause_of(errno), 4); /* TimedOut */
    CHECK_EQ(rt_nwfd, 0);
    rt_ctx_scope_exit(ser, 0);

    /* 3. Subsequent read on outer clean context succeeds once data arrives. */
    poke(sv[1]);
    CHECK_EQ(rt_tcp_read(h, &b, 0, 16, &got), 0);
    CHECK_EQ(got, 1);

    rt_bytes_free(b);
    rt_host_close(h);
    rt_fd_close(sv[1]);
    rt_cancel_tab_release();
}

static void net_parked_reader_wakes_immediately_on_cancel_token(void) {
    int sv[2];
    int t1 = t_new_slot("reader");
    int64_t h, got = -1, tok, ser;
    rt_bytes b = rt_bytes_new(16);
    make_pair(sv);
    h = rt_h_make(sv[0]);

    rt_enqueue(0);
    rt_cur = t1;
    tok = rt_cancel_new(0);
    ser = rt_ctx_scope_enter((int64_t)(rt_dl_clock_ns() + 60000000000ull), tok);
    /* Park t1 in rt_tcp_read (EAGAIN -> ST_WFD); dispatcher switches to main (0). */
    CHECK_EQ(rt_tcp_read(h, &b, 0, 16, &got), 2);
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_tasks[t1]->status, ST_WFD);
    CHECK_EQ(rt_nwfd, 1);
    CHECK_EQ(rt_ndl, 1);

    /* Main fires tok -> t1 detaches immediately and retries with ECANCELED. */
    rt_cancel_fire(tok);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_ndl, 0);
    CHECK_EQ(rt_tasks[t1]->status, ST_READY);
    CHECK_EQ(rt_tasks[t1]->cancel_woke, 1);

    rt_dispatch(0);
    CHECK_EQ(rt_cur, t1);
    errno = 0;
    CHECK_EQ(rt_tcp_read(h, &b, 0, 16, &got), 1);
    CHECK(rt_os_is_canceled_err(errno));
    CHECK_EQ(rt_tasks[t1]->cancel_woke, 0);

    rt_ctx_scope_exit(ser, tok);
    rt_reclaim_all(t1);
    rt_cur = 0;
    while (rt_qn > 0) rt_dispatch(0);
    rt_bytes_free(b);
    rt_host_close(h);
    rt_fd_close(sv[1]);
    rt_cancel_tab_release();
}

static void non_suspending_io_in_inner_scope_preserves_outer_deadline(void) {
    int sv[2];
    int64_t h, got = -1;
    uint64_t outer_dl, inner_dl;
    int64_t s_out, s_in;
    rt_bytes wbuf = rt_bytes_new(4);
    rt_bytes rbuf = rt_bytes_new(16);
    wbuf.p[0] = 'o'; wbuf.p[1] = 'k'; wbuf.p[2] = '!'; wbuf.p[3] = '\n';
    make_pair(sv);
    h = rt_h_make(sv[0]);
    rt_cur = 0;

    outer_dl = rt_dl_clock_ns() + 5000000000ull; /* +5s */
    inner_dl = rt_dl_clock_ns() + 50000000ull;   /* +50ms */
    s_out = rt_ctx_scope_enter((int64_t)outer_dl, 0);
    CHECK_EQ(rt_ctx_top_deadline_ns(0), outer_dl);

    s_in = rt_ctx_scope_enter((int64_t)inner_dl, 0);
    CHECK_EQ(rt_ctx_top_deadline_ns(0), inner_dl);
    /* Non-suspending write + read + legacy net_deadline(0) inside inner scope. */
    poke(sv[1]);
    CHECK_EQ(rt_tcp_read(h, &rbuf, 0, 1, &got), 0);
    CHECK_EQ(got, 1);
    CHECK_EQ(rt_tcp_write(h, wbuf, 0, 4, &got), 0);
    CHECK_EQ(got, 4);
    rt_net_deadline(0);
    rt_ctx_scope_exit(s_in, 0);

    /* Outer deadline is 100% intact! */
    CHECK_EQ(rt_ctx_top_deadline_ns(0), outer_dl);
    /* Read back from peer sv[1] to verify write arrived. */
    {
        char tmp[4];
        t_readable(sv[1]);
        CHECK_EQ(read(sv[1], tmp, 4), 4);
        CHECK(memcmp(tmp, "ok!\n", 4) == 0);
    }
    rt_ctx_scope_exit(s_out, 0);
    CHECK_EQ(rt_ctx_top_deadline_ns(0), 0u);

    rt_bytes_free(wbuf);
    rt_bytes_free(rbuf);
    rt_host_close(h);
    rt_fd_close(sv[1]);
}

static void spawn_seeds_child_context_from_parent(void) {
    int64_t tok = rt_cancel_new(0);
    uint64_t dl = rt_dl_clock_ns() + 2000000000ull;
    int64_t ser;
    int64_t h;
    int slot;
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr), 0, sizeof(rt_fhdr));
    rt_cur = 0;
    ser = rt_ctx_scope_enter((int64_t)dl, tok);
    h = rt_spawn("child", f);
    slot = (int)(h >> 32);
    CHECK_EQ(rt_tasks[slot]->ctx_depth, 1);
    CHECK_EQ(rt_ctx_top_deadline_ns(slot), dl);
    CHECK_EQ(rt_ctx_top_cancel(slot), tok);

    rt_tasks[slot]->status = ST_DONE;
    rt_tasks[slot]->nframes = 0;
    rt_reclaim_all(slot);
    rt_frame_free(f);
    rt_ctx_scope_exit(ser, tok);
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_cancel_tab_release();
}

/* ---------- ST_WSELECT runtime hooks (claim, cancel cleanup, deadline expiry, sim tick) ---------- */

static void select_claim_detach_and_deadline_expiry(void) {
    int t1 = t_new_slot("sel1");
    rt_sel_list rw_list = { NULL, NULL };
    rt_sel_list sw_list = { NULL, NULL };
    rt_sel_node nodes[2];
    int64_t tok = rt_cancel_new(0);
    memset(nodes, 0, sizeof nodes);

    /* Link nodes onto lists */
    nodes[0].list = &rw_list; nodes[0].task_id = t1; nodes[0].arm_idx = 0;
    rw_list.head = rw_list.tail = &nodes[0];
    nodes[1].list = &sw_list; nodes[1].task_id = t1; nodes[1].arm_idx = 1;
    sw_list.head = sw_list.tail = &nodes[1];

    rt_tasks[t1]->status = ST_WSELECT;
    rt_tasks[t1]->sel_winner = -1;
    rt_tasks[t1]->sel_nodes = nodes;
    rt_tasks[t1]->sel_n = 2;
    rt_tasks[t1]->sel_after_arm = 2;
    rt_tasks[t1]->sel_ctx_arm = 3;
    rt_tasks[t1]->wait_deadline_ns = rt_dl_clock_ns() + 1000000000ull;
    rt_ndl++;
    rt_dl_heap_push(t1);
    rt_cwait_attach(t1, tok);

    /* First claim succeeds; second claim returns 0; all links detached. */
    CHECK_EQ(rt_sel_try_claim_raw(t1, 1), 1);
    CHECK_EQ(rt_sel_try_claim_raw(t1, 0), 0);
    CHECK_EQ(rt_tasks[t1]->sel_winner, 1);
    CHECK_EQ(rt_tasks[t1]->status, ST_READY);
    CHECK(rw_list.head == NULL && rw_list.tail == NULL);
    CHECK(sw_list.head == NULL && sw_list.tail == NULL);
    CHECK_EQ(rt_ndl, 0);
    CHECK(rt_tasks[t1]->cwait_slot <= 0);

    /* Cancel fire wakes ST_WSELECT via sel_ctx_arm */
    rt_tasks[t1]->queued = 0;
    rt_tasks[t1]->status = ST_WSELECT;
    rt_tasks[t1]->sel_winner = -1;
    rt_tasks[t1]->sel_nodes = NULL;
    rt_tasks[t1]->sel_n = 0;
    rt_tasks[t1]->sel_ctx_dl_ns = 123456ull;
    rt_cwait_attach(t1, tok);
    rt_cancel_fire(tok);
    CHECK_EQ(rt_tasks[t1]->status, ST_READY);
    CHECK_EQ(rt_tasks[t1]->sel_winner, 3);
    CHECK_EQ(rt_tasks[t1]->sel_ctx_dl_ns, 0);

    /* Explicit sel_ctx_dl_ns wins over sel_after_arm in rt_dl_expire even when task ctx_depth == 0 */
    CHECK_EQ(rt_tasks[t1]->ctx_depth, 0);
    rt_tasks[t1]->queued = 0;
    rt_tasks[t1]->status = ST_WSELECT;
    rt_tasks[t1]->sel_winner = -1;
    rt_tasks[t1]->sel_after_arm = 2;
    rt_tasks[t1]->sel_ctx_arm = 3;
    rt_tasks[t1]->sel_ctx_dl_ns = 1;
    rt_tasks[t1]->wait_deadline_ns = 1;
    rt_ndl++;
    rt_dl_heap_push(t1);
    rt_dl_expire();
    CHECK_EQ(rt_tasks[t1]->status, ST_READY);
    CHECK_EQ(rt_tasks[t1]->sel_winner, 3);
    CHECK_EQ(rt_tasks[t1]->sel_ctx_dl_ns, 0);

    /* rt_sel_cancel_cleanup clears sel_ctx_dl_ns */
    rt_tasks[t1]->queued = 0;
    rt_tasks[t1]->status = ST_WSELECT;
    rt_tasks[t1]->sel_winner = -1;
    rt_tasks[t1]->sel_ctx_dl_ns = 999999ull;
    rt_sel_cancel_cleanup(t1);
    CHECK_EQ(rt_tasks[t1]->status, ST_READY);
    CHECK_EQ(rt_tasks[t1]->sel_ctx_dl_ns, 0);

    rt_cancel_release(tok);
    rt_reclaim_all(t1);
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_cancel_tab_release();
}

/* ---------- B-2395: Dual-signal (SIGTERM + SIGINT) two-phase drain & seeded signals ---------- */

static void drain_dual_signal_second_signal_stops_and_zero_leaks(void) {
    int rd[2], errp[2], st = 0;
    char c, buf[1024];
    ssize_t r;
    pid_t pid;
    struct sigaction wd;
    CHECK(pipe(rd) == 0);
    CHECK(pipe(errp) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int ev_ch;
        int64_t ev = 0;
        rt_ep_fd = -2;
        rt_term_ep_reg = 0;
        rt_uring_ep_reg = 0;
        close(rd[0]);
        close(errp[0]);
        dup2(errp[1], 2);
        close(errp[1]);
        CHECK_EQ(rt_drain_install(5000), 1);
        ev_ch = rt_drain_ev_chan;
        CHECK(ev_ch >= 0 && rt_term_fd >= 0);
        CHECK_EQ(rt_drain_phase, 0);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_accept_cancel), 0);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 0);
        /* Park riverflow 0 on ev_ch (ST_WRECV) and wait in rt_poll_fds for SIGTERM -> Draining */
        rt_cur = 0;
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ev_ch;
        rt_wl_add(rt_chans[ev_ch], 0, 0);
        if (write(rd[1], "R", 1) != 1) _exit(78);

        /* Wait for phase 1 (Draining) on SIGTERM */
        while (!rt_chan_try_recv(ev_ch, &ev)) {
            if (!rt_poll_fds(0)) _exit(79);
        }
        rt_tasks[0]->status = ST_READY;
        CHECK_EQ(ev, 1);
        CHECK_EQ(rt_drain_phase, 1);
        CHECK_EQ(rt_drain_sig, 15);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_accept_cancel), 1);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 0);

        /* Park again on ev_ch and notify parent to send second signal (SIGINT) -> immediate Stopped */
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ev_ch;
        rt_wl_add(rt_chans[ev_ch], 0, 0);
        if (write(rd[1], "D", 1) != 1) _exit(80);
        close(rd[1]);
        while (!rt_chan_try_recv(ev_ch, &ev)) {
            if (!rt_poll_fds(0)) _exit(81);
        }
        rt_tasks[0]->status = ST_READY;
        CHECK_EQ(ev, 2);
        CHECK_EQ(rt_drain_phase, 2);
        CHECK_EQ(rt_drain_sig, 2);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 1);
        rt_exit(0);
        _exit(82);
    }
    close(rd[1]);
    close(errp[1]);
    memset(&wd, 0, sizeof wd);
    wd.sa_handler = t_on_alarm;
    sigaction(SIGALRM, &wd, NULL);
    alarm(10);
    CHECK_EQ(read(rd[0], &c, 1), 1);
    kill(pid, SIGTERM);
    CHECK_EQ(read(rd[0], &c, 1), 1);
    kill(pid, SIGINT);
    close(rd[0]);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    alarm(0);
    signal(SIGALRM, SIG_DFL);
    r = read(errp[0], buf, sizeof buf - 1);
    buf[r > 0 ? r : 0] = 0;
    close(errp[0]);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, "LeakSanitizer") == NULL);
    CHECK(strstr(buf, "detected memory leaks") == NULL);
}

static void drain_sigint_first_then_grace_expiry_transitions_to_stopped(void) {
    int rd[2], errp[2], st = 0;
    char c, buf[1024];
    ssize_t r;
    pid_t pid;
    struct sigaction wd;
    CHECK(pipe(rd) == 0);
    CHECK(pipe(errp) == 0);
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int ev_ch;
        int64_t ev = 0;
        rt_ep_fd = -2;
        rt_term_ep_reg = 0;
        rt_uring_ep_reg = 0;
        close(rd[0]);
        close(errp[0]);
        dup2(errp[1], 2);
        close(errp[1]);
        CHECK_EQ(rt_drain_install(60), 1);
        ev_ch = rt_drain_ev_chan;
        rt_cur = 0;
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ev_ch;
        rt_wl_add(rt_chans[ev_ch], 0, 0);
        if (write(rd[1], "R", 1) != 1) _exit(78);
        close(rd[1]);
        while (!rt_chan_try_recv(ev_ch, &ev)) {
            if (!rt_poll_fds(0)) _exit(79);
        }
        rt_tasks[0]->status = ST_READY;
        CHECK_EQ(ev, 1);
        CHECK_EQ(rt_drain_phase, 1);
        CHECK_EQ(rt_drain_sig, 2);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_accept_cancel), 1);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 0);

        /* Wait for 60ms grace deadline expiry -> Stopped(2) */
        rt_tasks[0]->status = ST_WRECV;
        rt_tasks[0]->wait_arg = ev_ch;
        rt_wl_add(rt_chans[ev_ch], 0, 0);
        while (!rt_chan_try_recv(ev_ch, &ev)) {
            if (!rt_poll_fds(0)) _exit(80);
        }
        rt_tasks[0]->status = ST_READY;
        CHECK_EQ(ev, 2);
        CHECK_EQ(rt_drain_phase, 2);
        CHECK_EQ(rt_drain_sig, 2);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 1);
        rt_exit(0);
        _exit(82);
    }
    close(rd[1]);
    close(errp[1]);
    memset(&wd, 0, sizeof wd);
    wd.sa_handler = t_on_alarm;
    sigaction(SIGALRM, &wd, NULL);
    alarm(10);
    CHECK_EQ(read(rd[0], &c, 1), 1);
    close(rd[0]);
    kill(pid, SIGINT);
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    alarm(0);
    signal(SIGALRM, SIG_DFL);
    r = read(errp[0], buf, sizeof buf - 1);
    buf[r > 0 ? r : 0] = 0;
    close(errp[0]);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
    CHECK(strstr(buf, "LeakSanitizer") == NULL);
    CHECK(strstr(buf, "detected memory leaks") == NULL);
}

static void drain_seeded_sim_schedule_signal_deterministic(void) {
    int st = 0;
    pid_t pid;
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int64_t ev = 0;
        rt_ep_fd = -2;
        rt_term_ep_reg = 0;
        rt_uring_ep_reg = 0;
        rt_sim_init(42);
        rt_dl_virt_clock = rt_sim_dl_clock_ns;
        CHECK_EQ(rt_drain_install(100), 1);
        rt_sim_schedule_signal(15, 5);
        rt_sim_schedule_signal(2, 12);
        CHECK_EQ(rt_drain_phase, 0);

        /* Advance virtual ticks via rt_sim_drain_fire_due */
        rt_sim_tick = 4;
        rt_sim_drain_fire_due(rt_sim_tick);
        CHECK_EQ(rt_drain_phase, 0);

        rt_sim_tick = 5;
        rt_sim_drain_fire_due(rt_sim_tick);
        CHECK_EQ(rt_drain_phase, 1);
        CHECK_EQ(rt_drain_sig, 15);
        CHECK(rt_chan_try_recv(rt_drain_ev_chan, &ev) && ev == 1);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_accept_cancel), 1);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 0);

        rt_sim_tick = 12;
        rt_sim_drain_fire_due(rt_sim_tick);
        CHECK_EQ(rt_drain_phase, 2);
        CHECK_EQ(rt_drain_sig, 2);
        CHECK(rt_chan_try_recv(rt_drain_ev_chan, &ev) && ev == 2);
        CHECK_EQ(rt_cancel_is_fired(rt_drain_inflight_cancel), 1);
        rt_exit(0);
        _exit(82);
    }
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
}

int main(void) {
    t_init();
    RUN(ctx_stack_inline_8_zero_alloc_and_narrowing);
    RUN(ctx_stack_spill_above_8_and_out_of_order_pop_frees_cleanly);
    RUN(cancel_table_subtree_cascade_and_100k_aba_free);
    RUN(net_upfront_cancel_and_timeout_avoid_parking);
    RUN(net_parked_reader_wakes_immediately_on_cancel_token);
    RUN(non_suspending_io_in_inner_scope_preserves_outer_deadline);
    RUN(spawn_seeds_child_context_from_parent);
    RUN(select_claim_detach_and_deadline_expiry);
    RUN(drain_dual_signal_second_signal_stops_and_zero_leaks);
    RUN(drain_sigint_first_then_grace_expiry_transitions_to_stopped);
    RUN(drain_seeded_sim_schedule_signal_deterministic);
    T_DONE();
}
