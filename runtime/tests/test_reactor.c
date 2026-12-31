/* Area net/epoll: the descriptor wait (epoll reactor with CAIMAN_EPOLL=1, poll(2) otherwise), the descriptor table
   (RT_MAXFD), descriptor reuse, connect in two steps, and 2,200 connections (lane 012, N2). The same file runs with
   CAIMAN_EPOLL=1 and with it unset; checks that depend on the mode say so. A test whose descriptors the hard limit does
   not allow says why with T_SKIP (lane 145, B-124): the file then exits with 77, a skip and not a pass. */
#include "harness.h"
#include <dirent.h>
#include <fcntl.h>

static int epoll_mode(void) { return rt_ep_on(); }
static int new_task(void) { return t_new_slot("t"); }

static void make_pair(int sv[2]) {
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);
    rt_fd_nonblock(sv[0]);
    rt_fd_nonblock(sv[1]);
}
static void poke(int fd) { char c = 'x'; CHECK_EQ(write(fd, &c, 1), 1); }
static void eat(int fd) { char c; CHECK_EQ(read(fd, &c, 1), 1); }
static int port_of(int64_t lfd) {
    struct sockaddr_in a;
    socklen_t al = sizeof a;
    CHECK(getsockname(rt_h_fd(lfd), (struct sockaddr*)&a, &al) == 0);
    return ntohs(a.sin_port);
}

/* RLIMIT_NOFILE as text: the soft and the hard limit, `unlimited` for RLIM_INFINITY (lane 145, B-124). Both buffers hold n
   bytes. */
static void fd_limits(char* soft, char* hard, size_t n) {
    struct rlimit rl;
    getrlimit(RLIMIT_NOFILE, &rl);
    if (rl.rlim_cur == RLIM_INFINITY) snprintf(soft, n, "unlimited"); else snprintf(soft, n, "%lu", (unsigned long)rl.rlim_cur);
    if (rl.rlim_max == RLIM_INFINITY) snprintf(hard, n, "unlimited"); else snprintf(hard, n, "%lu", (unsigned long)rl.rlim_max);
}
static void note_descriptor_limits(void) {
    char soft[24], hard[24];
    fd_limits(soft, hard, sizeof soft);
    printf("note: descriptor limits at start: soft %s hard %s\n", soft, hard);
}

static void the_mode_follows_the_environment(void) {
    const char* e = getenv("CAIMAN_EPOLL");
#ifdef RT_OS_PORTABLE
    CHECK_EQ(epoll_mode(), 0);                 /* the portable platform has no persistent reactor, with or without the variable */
    if (e == NULL || e[0] != '0') CHECK(rt_rx_open_refused >= 1);
#else
    CHECK_EQ(epoll_mode(), e == NULL || e[0] != '0');
#endif
    if (epoll_mode()) CHECK(rt_ep_fd >= 0); else CHECK_EQ(rt_ep_fd, -1);
}

static void a_ready_descriptor_wakes_its_waiter_at_once(void) {
    int sv[2];
    make_pair(sv);
    poke(sv[1]);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);               /* the suspend code */
    CHECK_EQ(rt_cur, 0);                                /* it was the only waiter and it was ready */
    CHECK_EQ(rt_tasks[0]->status, ST_READY);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_fd_at(sv[0])->task, 0);
    if (epoll_mode()) CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 1); /* registered once, for reading, and it stays */
    eat(sv[0]);
    rt_fd_close(sv[0]); rt_fd_close(sv[1]);
    CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 0);
}

static void the_direction_can_change_on_the_same_descriptor(void) {
    int sv[2];
    make_pair(sv);
    poke(sv[1]);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);
    if (epoll_mode()) CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 1);
    CHECK_EQ(rt_suspend_fd(sv[0], 1), 2);               /* writable at once: an empty send buffer */
    CHECK(rt_tasks[0]->wait_write == 1);
    if (epoll_mode()) CHECK_EQ(rt_fd_at(sv[0])->ep_mode, 2); /* modified, not a second ADD */
    CHECK_EQ(rt_suspend_fd(sv[0], 1), 2);               /* the same direction again: no syscall needed */
    eat(sv[0]);
    rt_fd_close(sv[0]); rt_fd_close(sv[1]);
}

static void a_stale_event_is_unregistered_and_the_waiting_descriptor_is_served(void) {
    int a[2], b[2];
    make_pair(a); make_pair(b);
    poke(a[1]);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(a[0], 0), 2);                /* main waited on a and was woken; a is still readable */
    if (epoll_mode()) CHECK_EQ(rt_fd_at(a[0])->ep_mode, 1);
    poke(b[1]);
    CHECK_EQ(rt_suspend_fd(b[0], 0), 2);                /* the wait reports a (nobody waits on it) and b (main waits) */
    CHECK_EQ(rt_cur, 0);
    if (epoll_mode()) {
        CHECK_EQ(rt_fd_at(a[0])->ep_mode, 0);           /* level-triggered and unwatched: removed so it does not spin */
        CHECK_EQ(rt_fd_at(b[0])->ep_mode, 1);
    }
    CHECK_EQ(rt_suspend_fd(a[0], 0), 2);                /* waiting on a again registers it again */
    if (epoll_mode()) CHECK_EQ(rt_fd_at(a[0])->ep_mode, 1);
    eat(a[0]); eat(b[0]);
    rt_fd_close(a[0]); rt_fd_close(a[1]); rt_fd_close(b[0]); rt_fd_close(b[1]);
}

static void closing_clears_the_registration_so_a_reused_number_registers_again(void) {
    int round;
    int first_fd = -1;
    for (round = 0; round < 3; round++) {
        int sv[2];
        make_pair(sv);
        if (first_fd < 0) first_fd = sv[0]; else CHECK_EQ(sv[0], first_fd);   /* the kernel reuses the lowest number */
        poke(sv[1]);
        rt_cur = 0;
        CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);           /* a stale rt_ep_mode would turn this ADD into a failing MOD */
        eat(sv[0]);
        rt_fd_close(sv[0]); rt_fd_close(sv[1]);
    }
}

/* B-2398: descriptors at or above legacy RT_MAXFD (16384) now live inside the paged descriptor table with
   rt_npollonly == 0 and are served directly by the persistent reactor (no 16,384 poll(2) cliff). */
static void a_descriptor_at_or_above_RT_MAXFD_uses_paged_table_with_no_poll_cliff(void) {
    struct rlimit rl;
    int sv[2], hi = RT_MAXFD + 100, low[2], t1 = new_task();
    getrlimit(RLIMIT_NOFILE, &rl);
    if (rl.rlim_cur < (rlim_t)hi + 64) {
        rl.rlim_cur = rl.rlim_max < (rlim_t)hi + 64 ? rl.rlim_max : (rlim_t)hi + 64;
        setrlimit(RLIMIT_NOFILE, &rl);
    }
    rt_fd_set_cap_for_test(-1);
    make_pair(sv);
    make_pair(low);
    if (dup2(sv[0], hi) != hi) {                        /* the limits do not reach hi: close what was made, then skip */
        char soft[24], hard[24];
        fd_limits(soft, hard, sizeof soft);
        rt_fd_close(sv[0]); rt_fd_close(sv[1]); rt_fd_close(low[0]); rt_fd_close(low[1]);
        T_SKIP("descriptor %d (the high-descriptor check) cannot be made; the descriptor limits are soft %s hard %s (raise the hard limit with ulimit -Hn)", hi, soft, hard);
    }
    rt_fd_nonblock(hi);
    poke(sv[1]);
    rt_enqueue(t1);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(hi, 0), 2);                  /* main waits on hi inside paged table; dispatcher runs t1 */
    CHECK_EQ(rt_cur, t1);
    CHECK_EQ(rt_npollonly, 0);                          /* NO poll(2) cliff past 16,384! */
    CHECK_EQ(rt_nwfd, 1);
    if (epoll_mode()) CHECK_EQ(rt_fd_at(hi)->ep_mode, 1);
    CHECK_EQ(rt_suspend_fd(low[0], 0), 2);              /* t1 waits on low; persistent reactor wakes main on hi */
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_npollonly, 0);
    CHECK_EQ(rt_nwfd, 1);
    CHECK_EQ(rt_fd_at(low[0])->task, t1 + 1);           /* t1 is still registered on its descriptor */
    eat(sv[0]);                                         /* hi is quiet again */
    poke(low[1]);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(hi, 0), 2);                  /* main waits again; ready low wakes t1 */
    CHECK_EQ(rt_cur, t1);
    CHECK_EQ(rt_nwfd, 1);
    rt_wfd_detach(0);
    rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_fd_close(hi);
    rt_fd_close(sv[0]); rt_fd_close(sv[1]); rt_fd_close(low[0]); rt_fd_close(low[1]);
}

/* B-2398: a descriptor above RT_MAXFD tracks 31-bit close generations inside its lazy page and continues to wake
   through the persistent reactor with rt_npollonly == 0 after reuse. */
static void a_big_descriptor_keeps_its_generation_and_persistent_reactor_after_close(void) {
    struct rlimit rl;
    int sv[2], hi = RT_MAXFD + 200, low[2], t1 = new_task();
    int64_t h;
    getrlimit(RLIMIT_NOFILE, &rl);
    if (rl.rlim_cur < (rlim_t)hi + 64) {
        rl.rlim_cur = rl.rlim_max < (rlim_t)hi + 64 ? rl.rlim_max : (rlim_t)hi + 64;
        setrlimit(RLIMIT_NOFILE, &rl);
    }
    rt_fd_set_cap_for_test(-1);
    make_pair(sv);
    make_pair(low);
    if (dup2(sv[0], hi) != hi) {
        char soft[24], hard[24];
        fd_limits(soft, hard, sizeof soft);
        rt_fd_close(sv[0]); rt_fd_close(sv[1]); rt_fd_close(low[0]); rt_fd_close(low[1]);
        T_SKIP("descriptor %d (the high-descriptor check) cannot be made; the descriptor limits are soft %s hard %s (raise the hard limit with ulimit -Hn)", hi, soft, hard);
    }
    h = rt_h_make(hi);
    CHECK_EQ(h, hi);                                    /* never closed: generation 0 */
    rt_fd_close(hi);                                    /* generation bumps to 1 */
    CHECK_EQ(rt_h_fd(h), -1);                           /* stale handle refused */
    CHECK_EQ(dup2(sv[0], hi), hi);
    h = rt_h_make(hi);
    CHECK_EQ(h, ((int64_t)1 << 32) | hi);
    CHECK_EQ(rt_h_fd(h), hi);
    rt_fd_nonblock(hi);
    poke(sv[1]);
    rt_enqueue(t1);
    rt_cur = 0;
    CHECK_EQ(rt_suspend_fd(hi, 0), 2);
    CHECK_EQ(rt_cur, t1);
    CHECK_EQ(rt_npollonly, 0);
    CHECK_EQ(rt_nwfd, 1);
    CHECK_EQ(rt_suspend_fd(low[0], 0), 2);
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_npollonly, 0);
    CHECK_EQ(rt_fd_at(low[0])->task, t1 + 1);
    eat(sv[0]);
    rt_wfd_detach(t1);
    rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_host_close(h);                                   /* closed by its handle: generation bumps to 2 */
    CHECK(fcntl(hi, F_GETFD) < 0);
    CHECK_EQ(rt_h_fd(h), -1);
    CHECK_EQ(rt_h_make(hi), ((int64_t)2 << 32) | hi);
    rt_fd_close(sv[0]); rt_fd_close(sv[1]); rt_fd_close(low[0]); rt_fd_close(low[1]);
}

static void connect_takes_two_steps_and_a_refused_one_reports_an_error(void) {
    int64_t lfd, fd = -1, got = -1;
    int port, r;
    CHECK_EQ(rt_tcp_listen(0, &lfd), 0);
    port = port_of(lfd);
    rt_cur = 0;
    r = rt_tcp_connect(port, &fd);
    if (r == 2) {                                       /* in progress: the retry reads SO_ERROR */
        CHECK(rt_tasks[0]->pend_plus1 > 0);
        r = rt_tcp_connect(port, &fd);
    }
    CHECK_EQ(r, 0);
    CHECK_EQ(rt_tasks[0]->pend_plus1, 0);
    CHECK(rt_h_fd(fd) >= 0);                            /* lane 487: the resumed connect returns a handle of the current generation, not the raw number */
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &got), 0);
    rt_host_close(fd); rt_host_close(got);
    rt_host_close(lfd);                                 /* nobody listens on `port` now */
    r = rt_tcp_connect(port, &fd);
    if (r == 2) {
        int64_t pend = rt_tasks[0]->pend_plus1 - 1;
        r = rt_tcp_connect(port, &fd);
        CHECK_EQ(rt_fd_at((int)pend)->ep_mode, 0);      /* lane 012 B2: the failed descriptor is closed through rt_fd_close */
    }
    CHECK_EQ(r, 1);
    CHECK_EQ(rt_tasks[0]->pend_plus1, 0);
}

static int open_fds(void) {
    int n = 0;
    DIR* d = opendir(T_FD_DIR);
    CHECK(d != NULL);
    while (readdir(d) != NULL) n++;
    closedir(d);
    return n;
}

/* Lane 135 N1 (B-161): a connect that is cancelled while it waits closes its pending descriptor and drops it from the
   reactor. 200 connects to a closed port, each cancelled by a second riverflow: the open-descriptor count stays flat. */
static void a_cancelled_connect_closes_its_pending_descriptor(void) {
    int64_t lfd, fd = -1;
    int port, i, before, pending = 0, t1 = new_task();
    CHECK_EQ(rt_tcp_listen(0, &lfd), 0);
    port = port_of(lfd);
    rt_host_close(lfd);                                 /* nobody listens on `port` now */
    before = open_fds();
    for (i = 0; i < 200; i++) {
        int64_t pend;
        rt_enqueue(t1);
        rt_cur = 0;
        if (rt_tcp_connect(port, &fd) != 2) {           /* refused at once: nothing pending, nothing to cancel */
            rt_cur = 0;
            while (rt_qn > 0) rt_dispatch(0);
            continue;
        }
        pending++;
        pend = rt_tasks[0]->pend_plus1 - 1;
        CHECK_EQ(rt_cur, t1);                           /* main waits on the descriptor; t1 runs and cancels it */
        rt_tasks[0]->cancelled = 1; rt_wake_cancelled(0); /* what rt_cancel does (no handle names main, riverflow 0) */
        CHECK_EQ(rt_tasks[0]->pend_plus1, 0);
        CHECK_EQ(rt_fd_at((int)pend)->ep_mode, 0);      /* no longer registered with the reactor */
        CHECK(fcntl((int)pend, F_GETFD) == -1);         /* closed */
        while (rt_qn > 0) rt_dispatch(0);               /* main runs again to unwind */
        rt_tasks[0]->cancelled = 0; rt_tasks[0]->unwinding = 0; rt_tasks[0]->status = ST_READY;
        rt_tasks[t1]->status = ST_READY;
        rt_cur = 0;
    }
    printf("note: %d of 200 connects were pending when cancelled\n", pending);
    CHECK(pending > 0);
    CHECK_EQ(open_fds(), before);
}

/* Lane 135 N2 (B-162): once a connect has completed the descriptor is registered for reading again, so it does not
   report a write-ready event nobody waits for. */
/* Lane 487, validator note S1: a pending connect that times out holds a raw descriptor, not a handle; the runtime closes it by
   number, so the number counts one more close and leaves the reactor. A close by handle would find the generation stale and leak it. */
static void a_timed_out_pending_connect_is_closed_by_number_and_counts_the_close(void) {
    int64_t lfd, fd = -1;
    int port, r, pend;
    uint32_t g0;
    rt_task* t = rt_tasks[0];
    CHECK_EQ(rt_tcp_listen(0, &lfd), 0);
    port = port_of(lfd);
    rt_host_close(lfd);                                 /* nothing listens now */
    rt_cur = 0;
    r = rt_tcp_connect(port, &fd);
    if (r != 2) T_SKIP("pending connect: the kernel refused the loopback connect at once, so no connect stayed pending");
    pend = (int)(t->pend_plus1 - 1);
    g0 = rt_fd_at(pend)->gen;
    t->timed_out = 1;                                   /* the wait ended by its deadline */
    errno = 0;
    r = rt_tcp_connect(port, &fd);
    CHECK_EQ(r, 1);
    CHECK_EQ(errno, ETIMEDOUT);
    CHECK_EQ(t->pend_plus1, 0);
    CHECK_EQ(rt_fd_at(pend)->ep_mode, 0);
    CHECK_EQ(rt_fd_at(pend)->gen, g0 + 1);              /* the close was counted */
    CHECK(fcntl(pend, F_GETFD) < 0);                    /* and the descriptor is closed, not leaked */
}

static void a_completed_connect_is_not_left_registered_for_writing(void) {
    int64_t lfd, fd = -1, got = -1;
    int port, r;
    CHECK_EQ(rt_tcp_listen(0, &lfd), 0);
    port = port_of(lfd);
    rt_cur = 0;
    r = rt_tcp_connect(port, &fd);
    if (r == 2) r = rt_tcp_connect(port, &fd);
    CHECK_EQ(r, 0);
    CHECK(rt_h_fd(fd) >= 0);                            /* a handle, not the raw number (lane 487) */
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &got), 0);
    if (epoll_mode() && rt_h_fd(fd) >= 0 && rt_fd_at(rt_h_fd(fd))->ep_mode != 0) {
        int t1 = new_task(), sv[2];
        CHECK_EQ(rt_fd_at(rt_h_fd(fd))->ep_mode, 1);    /* was 2 (EPOLLOUT) before the fix */
        make_pair(sv);
        poke(sv[1]);
        rt_enqueue(t1);
        rt_cur = 0;
        CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);           /* the connected socket is writable, but nobody waits on it */
        CHECK_EQ(rt_fd_at(rt_h_fd(fd))->ep_mode, 1);    /* a spurious writable report would have unregistered it (0) */
        eat(sv[0]);
        rt_fd_close(sv[0]); rt_fd_close(sv[1]);
        while (rt_qn > 0) rt_dispatch(0);
        rt_nwfd = 0; rt_fd_at(sv[0])->task = 0;
        rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
        rt_cur = 0;
    }
    rt_host_close(fd); rt_host_close(got); rt_host_close(lfd);
}

/* Lane 135 N4 (B-372): a socket wait with a deadline. The read below waits on a socket nobody writes to; with a 60 ms
   deadline the wait ends by timeout and the retried call fails (the IoError outcome), within twice the deadline. */
static void a_socket_wait_with_a_deadline_times_out_within_twice_the_deadline(void) {
    int run;
    for (run = 0; run < 5; run++) {
        int sv[2];
        int64_t got = -1;
        double t0, ms;
        rt_bytes b = rt_bytes_new(16);
        make_pair(sv);
        rt_cur = 0;
        rt_fd_at(sv[0])->short_fd = 0;
        rt_net_deadline(60);
        t0 = t_now_us();
        CHECK_EQ(rt_tcp_read(rt_h_make(sv[0]), &b, 0, 16, &got), 2);   /* EAGAIN: the riverflow waits; the only one, so the wait runs here */
        CHECK_EQ(rt_cur, 0);
        CHECK_EQ(rt_tcp_read(rt_h_make(sv[0]), &b, 0, 16, &got), 1);   /* the retry: timed out, an IoError */
        ms = (t_now_us() - t0) / 1000.0;
        CHECK(ms >= 55.0 && ms <= 120.0);
        CHECK_EQ(rt_tasks[0]->timed_out, 0);
        CHECK_EQ(rt_ndl, 0);
        CHECK_EQ(rt_nwfd, 0);
        rt_bytes_free(b);
        rt_fd_close(sv[0]); rt_fd_close(sv[1]);
    }
}

/* A wait that completes before its deadline is unaffected: the data arrives, the read returns it, nothing times out. */
static void a_socket_wait_that_completes_in_time_is_unaffected_by_its_deadline(void) {
    int sv[2], other[2], t1 = new_task();
    int64_t got = -1;
    rt_bytes b = rt_bytes_new(16);
    make_pair(sv); make_pair(other);
    rt_fd_at(sv[0])->short_fd = 0;
    rt_enqueue(t1);
    rt_cur = 0;
    rt_net_deadline(5000);
    CHECK_EQ(rt_tcp_read(rt_h_make(sv[0]), &b, 0, 16, &got), 2);       /* waits; t1 runs */
    CHECK_EQ(rt_cur, t1);
    CHECK_EQ(rt_ndl, 1);
    poke(sv[1]);
    CHECK_EQ(rt_suspend_fd(other[0], 0), 2);                /* t1 waits too; the wait finds data for main */
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_ndl, 0);                                    /* the deadline was dropped when the wait ended */
    CHECK_EQ(rt_tcp_read(rt_h_make(sv[0]), &b, 0, 16, &got), 0);
    CHECK_EQ(got, 1);
    CHECK_EQ(rt_tasks[0]->timed_out, 0);
    rt_bytes_free(b);
    rt_wfd_detach(t1);
    rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_fd_close(sv[0]); rt_fd_close(sv[1]); rt_fd_close(other[0]); rt_fd_close(other[1]);
}

/* The broker's pattern for many connections: every riverflow waits on its own descriptor; a request arrives for one,
   that riverflow is woken, reads it and waits again. `m` connections, `rounds` requests; returns microseconds per round. */
static double ring(int m, int rounds) {
    int64_t lfd, *sfd = (int64_t*)calloc((size_t)m, sizeof(int64_t));
    int *cfd = (int*)calloc((size_t)m, sizeof(int)), *tid = (int*)calloc((size_t)m, sizeof(int)), i, r, cur, nxt;
    struct sockaddr_in a;
    double t0, us;
    unsigned seed = 12345;
    CHECK(sfd && cfd && tid && m >= 2);
    CHECK_EQ(rt_tcp_listen(0, &lfd), 0);
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET; a.sin_port = htons((uint16_t)port_of(lfd)); a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    for (i = 0; i < m; i++) {                           /* connect, then accept: the listen backlog is 128 */
        int c = socket(AF_INET, SOCK_STREAM, 0);
        CHECK(connect(c, (struct sockaddr*)&a, sizeof a) == 0);
        rt_fd_nonblock(c);
        cfd[i] = c;
        t_readable(rt_h_fd(lfd));
        CHECK_EQ(rt_tcp_accept(lfd, &sfd[i]), 0);
        sfd[i] = rt_h_fd(sfd[i]);                       /* lane 487: the tables and the waits below take the descriptor, not the handle */
        CHECK(sfd[i] >= 0 && sfd[i] < RT_MAXFD);
        tid[i] = new_task();
    }
    /* Get every riverflow waiting: tid[1..] are queued as spawned; tid[0] waits first and hands over to the queue; each
       waits in turn. The last finds nothing ready, so a request for tid[0] is already there (the wait must not block). */
    for (i = 1; i < m; i++) rt_enqueue(tid[i]);
    rt_cur = tid[0];
    CHECK_EQ(rt_suspend_fd(sfd[0], 0), 2);
    for (i = 1; i < m; i++) {
        CHECK_EQ(rt_cur, tid[i]);
        if (i == m - 1) poke(cfd[0]);
        CHECK_EQ(rt_suspend_fd(sfd[i], 0), 2);
    }
    CHECK_EQ(rt_cur, tid[0]);
    CHECK_EQ(rt_nwfd, m - 1);
    cur = 0;
    t0 = t_now_us();
    for (r = 0; r < rounds; r++) {
        eat((int)sfd[cur]);                             /* the request */
        seed = seed * 1664525u + 1013904223u;
        nxt = (int)((seed >> 8) % (unsigned)m);
        if (nxt == cur) nxt = (nxt + 1) % m;
        poke(cfd[nxt]);                                 /* the next request, on another connection */
        CHECK_EQ(rt_suspend_fd(sfd[cur], 0), 2);
        CHECK_EQ(rt_cur, tid[nxt]);                     /* exactly the riverflow of that connection runs */
        cur = nxt;
    }
    us = (t_now_us() - t0) / rounds;
    eat((int)sfd[cur]);
    for (i = 0; i < m; i++) {
        rt_tasks[tid[i]]->status = ST_DONE;
        rt_fd_at((int)sfd[i])->task = 0;
        rt_fd_close((int)sfd[i]);
        close(cfd[i]);
    }
    rt_host_close(lfd);
    rt_nwfd = 0; rt_cur = 0;
    free(sfd); free(cfd); free(tid);
    return us;
}

static int fds_available(int need) {
    struct rlimit rl;
    getrlimit(RLIMIT_NOFILE, &rl);
    if (rl.rlim_cur < (rlim_t)need) {
        rl.rlim_cur = rl.rlim_max < (rlim_t)need ? rl.rlim_max : (rlim_t)need;
        setrlimit(RLIMIT_NOFILE, &rl);
        getrlimit(RLIMIT_NOFILE, &rl);
    }
    return rl.rlim_cur >= (rlim_t)need;
}

static void many_connections_cost_about_the_same_per_request_as_few(void) {
    double small, big;
    if (!fds_available(4600 + 64)) {                    /* 2 x 2,200 connection descriptors, one listener, and headroom */
        char soft[24], hard[24];
        fd_limits(soft, hard, sizeof soft);
        T_SKIP("2,200 connections need 4664 descriptors; the descriptor limits are soft %s hard %s (raise the hard limit with ulimit -Hn)", soft, hard);
    }
    small = ring(20, 4000);
    big = ring(2200, 4000);
    printf("note: us per request, 20 connections %.1f, 2200 connections %.1f (%s)\n", small, big, epoll_mode() ? "epoll" : "poll");
    if (epoll_mode()) {
        CHECK(big < 150.0);                             /* lane 012 N2: was 626 us with 4096 slots, 20 to 24 us after */
        CHECK(big < 8.0 * small + 20.0);                /* the wait does not scan the connections */
    }
}

/* Lane 396 (B-1173): a riverflow that only yields must not starve the descriptor waits. t1 waits on a socket (main is queued, so
   the dispatcher runs main); main then yields in a loop, the way a busy `yield()` loop does, and never waits itself. */
static void a_yielding_riverflow_lets_a_ready_descriptor_waiter_run_within_64_yields(void) {
    int sv[2], t1 = new_task(), n;
    make_pair(sv);
    rt_cur = t1;
    rt_enqueue(0);
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);               /* t1 waits, nothing to read yet; main runs */
    CHECK_EQ(rt_cur, 0);
    poke(sv[1]);                                        /* the descriptor is readable now */
    for (n = 1; n <= 1000; n++) {
        rt_yield();
        if (rt_cur == t1) break;
    }
    CHECK_EQ(rt_cur, t1);                               /* the base never gets here: rt_dispatch polls only with an empty queue */
    CHECK(n <= 64);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_fd_at(sv[0])->task, 0);
    rt_cur = 0;
    while (rt_qn > 0) rt_dispatch(0);
    rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
    rt_cur = 0;
    rt_fd_close(sv[0]); rt_fd_close(sv[1]);
}

/* A descriptor wait with a deadline that nobody satisfies expires while another riverflow only yields. */
static void a_descriptor_wait_with_a_deadline_expires_while_another_riverflow_yields(void) {
    int sv[2], t1 = new_task();
    double t0, ms = 0;
    make_pair(sv);
    rt_cur = t1;
    rt_net_deadline(60);
    rt_enqueue(0);
    CHECK_EQ(rt_suspend_fd(sv[0], 0), 2);
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_ndl, 1);
    t0 = t_now_us();
    while (ms < 2000.0) {                               /* a bound in time, so that the base fails after 2 s and a loaded host still passes */
        rt_yield();
        if (rt_cur == t1) break;
        ms = (t_now_us() - t0) / 1000.0;
    }
    CHECK_EQ(rt_cur, t1);
    CHECK(ms >= 55.0);                                  /* no upper bound: how long the yield loop takes to see the deadline depends on the load of the host */
    CHECK_EQ(rt_tasks[t1]->timed_out, 1);
    CHECK_EQ(rt_ndl, 0);
    CHECK_EQ(rt_nwfd, 0);
    rt_cur = 0;
    while (rt_qn > 0) rt_dispatch(0);
    rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
    rt_cur = 0;
    rt_fd_close(sv[0]); rt_fd_close(sv[1]);
}

/* With no riverflow on a descriptor, a yield loop makes no wait call at all. rt_poll_fds returns before it counts a system call when
   nothing waits, so the system-call counter alone cannot tell: the yield counter, which rt_yield advances only on the way to a poll,
   must not move either. */
static void yields_with_no_descriptor_waiter_make_no_wait_call(void) {
    uint64_t before = rt_st_sys[RT_SYS_POLL];
    unsigned yields_before = rt_yield_n;
    int n;
    rt_cur = 0;
    CHECK_EQ(rt_nwfd, 0);
    for (n = 0; n < 1000; n++) {
        rt_yield();
        CHECK_EQ(rt_cur, 0);
    }
    CHECK_EQ(rt_st_sys[RT_SYS_POLL], before);
    CHECK_EQ(rt_yield_n, yields_before);
}

static void a_cancelled_fd_waiter_detaches_immediately(void) {
    int sv[2];
    int t1 = new_task();
    make_pair(sv);
    rt_tasks[t1]->status = ST_WFD;
    rt_tasks[t1]->wait_arg = sv[0];
    rt_tasks[t1]->wait_write = 0;
    rt_tasks[t1]->poll_only = 0;
    rt_tasks[t1]->wait_deadline_ns = 123456789ull;
    rt_fd_at(sv[0])->task = t1 + 1;
    rt_nwfd++;
    rt_ndl++;
    rt_dl_heap_push(t1);
    rt_tasks[t1]->cancelled = 1;
    rt_wake_cancelled(t1);
    /* Detached immediately before rt_dispatch runs: */
    CHECK_EQ(rt_tasks[t1]->status, ST_READY);
    CHECK_EQ(rt_fd_at(sv[0])->task, 0);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_ndl, 0);
    CHECK_EQ(rt_dl_heap_n, 0);
    CHECK_EQ(rt_tasks[t1]->dl_heap_idx, -1);
    CHECK_EQ(rt_tasks[t1]->wait_deadline_ns, 0u);
    CHECK(rt_tasks[t1]->queued);
    /* Second cancel is a no-op: */
    rt_wake_cancelled(t1);
    CHECK_EQ(rt_nwfd, 0);
    CHECK_EQ(rt_ndl, 0);
    while (rt_qn > 0) rt_dispatch(0);
    CHECK_EQ(rt_nwfd, 0);
    rt_tasks[t1]->cancelled = 0;
    rt_tasks[t1]->status = ST_READY;
    rt_cur = 0;
    rt_fd_close(sv[0]);
    rt_fd_close(sv[1]);
}

/* B-2398: paged descriptor table boundaries (0, 1, 4095, 4096, cap-1, cap) and lazy page release. */
static void paged_table_cap_boundaries_and_lazy_page_release(void) {
    int orig_cap = rt_fd_cap_get();
    uint64_t live_before;
    CHECK_EQ(sizeof(rt_fdent), 12);
    /* Start clean with no lazy pages allocated. */
    rt_fd_pages_release();
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    live_before = rt_st_live;
    /* cap = 0: every fd refused */
    rt_fd_set_cap_for_test(0);
    CHECK_EQ(rt_h_make(0), -1);
    CHECK_EQ(rt_h_fd(0), -1);
    /* cap = 1: 0 allowed, 1 refused, 0 lazy pages */
    rt_fd_set_cap_for_test(1);
    CHECK(rt_h_make(0) >= 0);
    CHECK_EQ(rt_h_make(1), -1);
    CHECK_EQ(rt_h_fd(1), -1);
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    /* cap = 4095: 4094 allowed, 4095 refused, 0 lazy pages */
    rt_fd_set_cap_for_test(4095);
    CHECK(rt_h_make(4094) >= 0);
    CHECK_EQ(rt_h_make(4095), -1);
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    /* cap = 4096: 4095 allowed (page 0 in BSS), 4096 refused, 0 lazy pages */
    rt_fd_set_cap_for_test(4096);
    CHECK(rt_h_make(4095) >= 0);
    CHECK_EQ(rt_h_make(4096), -1);
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    CHECK_EQ(rt_st_live, live_before);
    /* cap = 8192: 4096 allocates page 1 (48 KiB), 8191 allocates page 1, 8192 refused */
    rt_fd_set_cap_for_test(8192);
    CHECK(rt_h_make(4096) >= 0);
    CHECK_EQ(rt_fd_pages_allocated(), 1);
    CHECK(rt_h_make(8191) >= 0);
    CHECK_EQ(rt_fd_pages_allocated(), 1);
    CHECK_EQ(rt_h_make(8192), -1);
    CHECK_EQ(rt_h_fd(8192), -1);
    /* Release lazy pages when rt_nwfd == 0 -> live_allocs returns to baseline */
    CHECK_EQ(rt_nwfd, 0);
    rt_fd_pages_release();
    CHECK_EQ(rt_fd_pages_allocated(), 0);
    CHECK_EQ(rt_st_live, live_before);
    rt_fd_set_cap_for_test(orig_cap);
}

/* B-1788: closing a descriptor while another riverflow waits on it in ST_WFD wakes that waiter immediately
   instead of hanging forever in epoll/kqueue. */
static void close_while_waiting_wakes_waiter_without_deadlock(void) {
    int sv[2], t1 = new_task();
    int64_t h, got = -1;
    rt_bytes b = rt_bytes_new(8);
    make_pair(sv);
    h = rt_h_make(sv[0]);
    rt_enqueue(0);
    rt_cur = t1;
    CHECK_EQ(rt_tcp_read(h, &b, 0, 8, &got), 2);       /* t1 parks in ST_WFD on sv[0]; main runs */
    CHECK_EQ(rt_cur, 0);
    CHECK_EQ(rt_tasks[t1]->status, ST_WFD);
    CHECK_EQ(rt_fd_at(sv[0])->task, t1 + 1);
    rt_host_close(h);                                  /* main closes h while t1 waits on it! */
    CHECK_EQ(rt_tasks[t1]->fd_ready, 1);               /* woken immediately, never deadlocks */
    CHECK(rt_tasks[t1]->queued);
    rt_dispatch(0);                                    /* resumes t1 */
    CHECK_EQ(rt_cur, t1);
    CHECK_EQ(rt_nwfd, 0);
    errno = 0;
    CHECK_EQ(rt_tcp_read(h, &b, 0, 8, &got), 1);       /* retry sees stale handle -> Failed */
    CHECK_EQ(rt_os_cause_of(errno), 0);
    rt_tasks[0]->status = rt_tasks[t1]->status = ST_READY;
    while (rt_qn > 0) rt_dispatch(0);
    rt_cur = 0;
    rt_fd_close(sv[1]);
    rt_bytes_free(b);
}

/* B-1403: a descriptor refused by epoll (e.g. regular file /dev/null on Linux) increments rt_rx_fd_refused
   and falls back cleanly to poll(2) without failing. */
static void epoll_refused_descriptor_is_counted_and_degrades_to_poll(void) {
#if !defined(RT_OS_PORTABLE) && !defined(RT_OS_MACOS)
    if (epoll_mode()) {
        int fd = open("/dev/null", O_RDONLY | O_CLOEXEC);
        uint64_t before = rt_rx_fd_refused;
        CHECK(fd >= 0);
        rt_cur = 0;
        CHECK_EQ(rt_suspend_fd(fd, 0), 2);             /* epoll refuses /dev/null with EPERM -> poll fallback serves it */
        CHECK_EQ(rt_cur, 0);
        CHECK_EQ(rt_rx_fd_refused, before + 1);
        CHECK_EQ(rt_npollonly, 0);
        CHECK_EQ(rt_nwfd, 0);
        rt_fd_close(fd);
    }
#endif
}

/* B-2405: 4-ary deadline min-heap orders scrambled & duplicate deadlines in chronological + slot order and removes cleanly. */
static uint64_t t_heap_now = 1000000000ull;
static uint64_t t_heap_clock(void) { return t_heap_now; }
static void deadline_4ary_heap_orders_and_removes_cleanly(void) {
    enum { N = 256 };
    int ids[N], i;
    unsigned seed = 98765u;
    rt_dl_virt_clock = t_heap_clock;
    t_heap_now = 1000000000ull;
    for (i = 0; i < N; i++) {
        ids[i] = new_task();
        rt_tasks[ids[i]]->status = ST_WFD;
        rt_tasks[ids[i]]->queued = 0;
        rt_tasks[ids[i]]->timed_out = 0;
        seed = seed * 1664525u + 1013904223u;
        rt_tasks[ids[i]]->wait_deadline_ns = t_heap_now + (uint64_t)(1 + (seed % 32)) * 1000000ull;
        rt_ndl++;
        rt_dl_heap_push(ids[i]);
    }
    CHECK_EQ(rt_dl_heap_n, N);
    /* Remove every 4th entry from arbitrary heap positions. */
    for (i = 0; i < N; i += 4) {
        rt_dl_heap_remove(ids[i]);
        CHECK_EQ(rt_tasks[ids[i]]->dl_heap_idx, -1);
        rt_tasks[ids[i]]->wait_deadline_ns = 0;
        rt_tasks[ids[i]]->status = ST_READY;
        rt_ndl--;
    }
    CHECK_EQ(rt_dl_heap_n, N - N / 4);
    /* Expire all remaining deadlines in monotonic order and verify slot-order tie-breaking. */
    t_heap_now += 100000000ull;
    rt_dl_expire();
    CHECK_EQ(rt_dl_heap_n, 0);
    {
        uint64_t prev_dl = 0;
        int prev_id = -1;
        int popped = 0;
        while (rt_qn > 0) {
            int cur_id = rt_q[rt_qhead];
            rt_qhead = (rt_qhead + 1) & (rt_qcap - 1);
            rt_qn--;
            rt_tasks[cur_id]->queued = 0;
            CHECK(rt_tasks[cur_id]->timed_out == 1);
            CHECK(rt_tasks[cur_id]->wait_deadline_ns >= prev_dl);
            if (rt_tasks[cur_id]->wait_deadline_ns == prev_dl) CHECK(cur_id > prev_id);
            prev_dl = rt_tasks[cur_id]->wait_deadline_ns;
            prev_id = cur_id;
            rt_tasks[cur_id]->wait_deadline_ns = 0;
            rt_tasks[cur_id]->status = ST_READY;
            rt_tasks[cur_id]->timed_out = 0;
            rt_ndl--;
            popped++;
        }
        CHECK_EQ(popped, N - N / 4);
    }
    CHECK_EQ(rt_ndl, 0);
    rt_dl_virt_clock = NULL;
    rt_cur = 0;
}

/* B-2426: rt_tcp_writev batches > RT_OS_IOV_MAX slices, advances *sent_inout across EAGAIN, and refuses stale handles. */
typedef struct { int fd; size_t want; size_t got; uint8_t* buf; } wv_reader_t;
static void* wv_reader_fn(void* arg) {
    wv_reader_t* r = (wv_reader_t*)arg;
    while (r->got < r->want) {
        ssize_t k = read(r->fd, r->buf + r->got, r->want - r->got);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) break;
        r->got += (size_t)k;
    }
    return NULL;
}
static void tcp_writev_batches_partial_resume_and_stale(void) {
    int64_t lfd, srv, sent = 0, out = -1;
    int cli, i, sndbuf = 8192;
    rt_bytes parts[1100];
    size_t total = 0;
    uint8_t* expected;
    uint8_t* received;
    wv_reader_t rd;
    pthread_t th;
    t_tcp_pair(&lfd, &cli, &srv, 4096);
    setsockopt(rt_h_fd(srv), SOL_SOCKET, SO_SNDBUF, &sndbuf, sizeof sndbuf);
    for (i = 0; i < 1100; i++) {
        size_t len = (i % 9 == 0) ? 0u : (size_t)(64 + (i % 257));
        parts[i] = rt_bytes_new((int64_t)len);
        for (size_t j = 0; j < len; j++) parts[i].p[j] = (uint8_t)((i * 31u + j * 7u) & 0xFFu);
        total += len;
    }
    expected = (uint8_t*)malloc(total);
    received = (uint8_t*)malloc(total);
    CHECK(expected != NULL && received != NULL);
    {
        size_t off = 0;
        for (i = 0; i < 1100; i++) {
            if (parts[i].n > 0) {
                memcpy(expected + off, parts[i].p, (size_t)parts[i].n);
                off += (size_t)parts[i].n;
            }
        }
    }
    rd.fd = cli; rd.want = total; rd.got = 0; rd.buf = received;
    CHECK_EQ(pthread_create(&th, NULL, wv_reader_fn, &rd), 0);
    rt_cur = 0;
    for (;;) {
        int r = rt_tcp_writev(srv, parts, 1100, &sent, &out);
        if (r == 2) continue;
        CHECK_EQ(r, 0);
        break;
    }
    CHECK_EQ((size_t)out, total);
    CHECK_EQ((size_t)sent, total);
    shutdown(rt_h_fd(srv), SHUT_WR);
    pthread_join(th, NULL);
    CHECK_EQ(rd.got, total);
    CHECK_EQ(memcmp(expected, received, total), 0);
    rt_host_close(srv);
    errno = 0;
    sent = 0;
    CHECK_EQ(rt_tcp_writev(srv, parts, 2, &sent, &out), 1); /* stale handle refused */
    CHECK_EQ(rt_os_cause_of(errno), 0);
    close(cli);
    rt_host_close(lfd);
    for (i = 0; i < 1100; i++) rt_bytes_free(parts[i]);
    free(expected);
    free(received);
}

/* B-2429 + AUD-G04: Linux opt-in CAIMAN_IOURING=1 fallback (ENOSYS/EPERM/EOPNOTSUPP), batched sends across concurrent
   riverflows, and mid-flight cancellation freeing caller rt_bytes immediately without ASan UAF. */
static void io_uring_fallback_batching_and_cancel_safety(void) {
#if !defined(RT_OS_PORTABLE) && !defined(RT_OS_MACOS)
    const char* prev_env = getenv("CAIMAN_IOURING");
    char saved[32];
    int had_prev = 0;
    if (prev_env != NULL) {
        snprintf(saved, sizeof saved, "%s", prev_env);
        had_prev = 1;
    }
    setenv("CAIMAN_IOURING", "1", 1);
    /* 1. Verify ENOSYS, EPERM, and EOPNOTSUPP all disable io_uring cleanly and bump fallback counter. */
    {
        static const int errs[3] = {ENOSYS, EPERM, EOPNOTSUPP};
        int k;
        for (k = 0; k < 3; k++) {
            uint64_t fb0 = rt_os_uring_stat_fallbacks();
            rt_os_uring_reset_for_test(errs[k]);
            CHECK_EQ(rt_os_uring_on(0), 0);
            CHECK_EQ(rt_os_uring_stat_fallbacks(), fb0 + 1);
        }
        rt_os_uring_reset_for_test(0);
    }
    /* 2. Real io_uring batched fan-out across 64 concurrent riverflows (if kernel permits io_uring). */
    if (rt_uring_on()) {
        enum { N = 64 };
        int sv[N][2], tids[N], i;
        int64_t hs[N], outs[N];
        rt_bytes bufs[N];
        uint64_t sub0 = rt_os_uring_stat_submits();
        uint64_t bat0 = rt_os_uring_stat_batches();
        for (i = 0; i < N; i++) {
            make_pair(sv[i]);
            hs[i] = rt_h_make(sv[i][0]);
            bufs[i] = rt_bytes_new(64);
            memset(bufs[i].p, (int)('A' + (i % 26)), 64);
            tids[i] = new_task();
            outs[i] = -1;
        }
        /* Enqueue tids[1..N-1], run tids[0..N-1] staging all 64 SQEs into one batch. */
        for (i = 1; i < N; i++) rt_enqueue(tids[i]);
        rt_cur = tids[0];
        for (i = 0; i < N; i++) {
            CHECK_EQ(rt_cur, tids[i]);
            CHECK_EQ(rt_tcp_write(hs[i], bufs[i], 0, 64, &outs[i]), 2);
        }
        /* All 64 SQEs were submitted in far fewer batches than submits! */
        CHECK(rt_os_uring_stat_submits() - sub0 >= (uint64_t)N);
        CHECK(rt_os_uring_stat_batches() - bat0 < (uint64_t)N);
        /* Complete the retried rt_tcp_write for each riverflow (tids[0] is already current). */
        for (i = 0; i < N; i++) {
            int cur = rt_cur;
            int idx = -1, k;
            for (k = 0; k < N; k++) if (tids[k] == cur) { idx = k; break; }
            CHECK(idx >= 0);
            CHECK_EQ(rt_tcp_write(hs[idx], bufs[idx], 0, 64, &outs[idx]), 0);
            CHECK_EQ(outs[idx], 64);
            rt_tasks[cur]->status = ST_DONE;
            if (i + 1 < N) rt_dispatch(cur);
        }
        for (i = 0; i < N; i++) {
            char got[64];
            CHECK_EQ(read(sv[i][1], got, 64), 64);
            CHECK_EQ(memcmp(got, bufs[i].p, 64), 0);
            rt_bytes_free(bufs[i]);
            rt_host_close(hs[i]);
            rt_fd_close(sv[i][1]);
        }
        rt_cur = 0;
        /* 3. Mid-flight cancellation (AUD-G04): cancel staged/in-flight send, immediately free caller rt_bytes,
           reap CQEs -> 0 ASan UAF and 0 LSan leaks. */
        {
            int cpair[2], tc = new_task();
            int64_t ch, cout = -1;
            rt_bytes cb = rt_bytes_new(1024);
            uint64_t can0 = rt_os_uring_stat_cancels();
            memset(cb.p, 0x5A, 1024);
            make_pair(cpair);
            ch = rt_h_make(cpair[0]);
            rt_enqueue(0);
            rt_cur = tc;
            CHECK_EQ(rt_tcp_write(ch, cb, 0, 1024, &cout), 2); /* staged SQE, tc suspended, main runs */
            CHECK_EQ(rt_cur, 0);
            CHECK(rt_tasks[tc]->uring_slot >= 0);
            rt_tasks[tc]->cancelled = 1;
            rt_wake_cancelled(tc);                     /* non-blocking IORING_OP_ASYNC_CANCEL (G7) */
            CHECK_EQ(rt_tasks[tc]->uring_slot, -1);
            CHECK(rt_os_uring_stat_cancels() >= can0 + 1);
            rt_bytes_free(cb);                         /* free caller buffer IMMEDIATELY while CQE may still be in flight! */
            /* Flush and reap any remaining CQE so cancelled CQE-owned slot recycles cleanly. */
            for (i = 0; i < 10 && rt_os_uring_has_work(); i++) rt_uring_flush();
            while (rt_qn > 0) rt_dispatch(0);
            rt_tasks[tc]->cancelled = 0;
            rt_tasks[tc]->status = ST_READY;
            rt_cur = 0;
            rt_host_close(ch);
            rt_fd_close(cpair[1]);
        }
        rt_uring_cleanup();
    }
    if (had_prev) setenv("CAIMAN_IOURING", saved, 1);
    else unsetenv("CAIMAN_IOURING");
    rt_os_uring_reset_for_test(0);
#endif
}

int main(void) {
    t_init();
    note_descriptor_limits();
    RUN(the_mode_follows_the_environment);
    RUN(a_ready_descriptor_wakes_its_waiter_at_once);
    RUN(the_direction_can_change_on_the_same_descriptor);
    RUN(a_stale_event_is_unregistered_and_the_waiting_descriptor_is_served);
    RUN(closing_clears_the_registration_so_a_reused_number_registers_again);
    RUN(a_descriptor_at_or_above_RT_MAXFD_uses_paged_table_with_no_poll_cliff);
    RUN(a_big_descriptor_keeps_its_generation_and_persistent_reactor_after_close);
    RUN(paged_table_cap_boundaries_and_lazy_page_release);
    RUN(close_while_waiting_wakes_waiter_without_deadlock);
    RUN(epoll_refused_descriptor_is_counted_and_degrades_to_poll);
    RUN(deadline_4ary_heap_orders_and_removes_cleanly);
    RUN(tcp_writev_batches_partial_resume_and_stale);
    RUN(io_uring_fallback_batching_and_cancel_safety);
    RUN(connect_takes_two_steps_and_a_refused_one_reports_an_error);
    RUN(a_cancelled_connect_closes_its_pending_descriptor);
    RUN(a_cancelled_fd_waiter_detaches_immediately);
    RUN(a_timed_out_pending_connect_is_closed_by_number_and_counts_the_close);
    RUN(a_completed_connect_is_not_left_registered_for_writing);
    RUN(a_socket_wait_with_a_deadline_times_out_within_twice_the_deadline);
    RUN(a_socket_wait_that_completes_in_time_is_unaffected_by_its_deadline);
    RUN(a_yielding_riverflow_lets_a_ready_descriptor_waiter_run_within_64_yields);
    RUN(a_descriptor_wait_with_a_deadline_expires_while_another_riverflow_yields);
    RUN(yields_with_no_descriptor_waiter_make_no_wait_call);
    RUN(many_connections_cost_about_the_same_per_request_as_few);
    T_DONE();
}
