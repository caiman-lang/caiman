/* Area os: the rt_os interface itself, run on the three implementations (linux, -DRT_OS_PORTABLE, -DRT_OS_MACOS): the platform name,
   the error kinds, the clock, the sampling timer's defined answer, files (all four open modes, sync, size, truncate,
   rename), the one-shot wait pair, a loopback socket pair (listen, connect, accept, send, read), and the zero-copy send's
   defined "not supported" answer. The tests of the other areas then run on whichever implementation was built. */
#include "harness.h"
#include <time.h>

static char dir[] = "/tmp/rt_os_XXXXXX";
static char path[300];
static volatile int ticks = 0;

static void tick(int sig) { (void)sig; ticks++; }

static void the_platform_names_itself(void) {
#if defined(RT_OS_PORTABLE)
    CHECK(strcmp(RT_OS_NAME, "portable") == 0);
    CHECK_EQ(RT_OS_SENDFILE_ZC, 0);
#elif defined(RT_OS_MACOS)
    CHECK(strcmp(RT_OS_NAME, "macos") == 0);
    CHECK_EQ(RT_OS_SENDFILE_ZC, 0);
#else
    CHECK(strcmp(RT_OS_NAME, "linux") == 0);
#endif
}

static void error_kinds_are_classified(void) {
    int fd = rt_os_open("/nonexistent_dir_rt_os/x", RT_OS_OPEN_READ);
    CHECK(fd < 0);
    CHECK_EQ(rt_os_err(), RT_OS_E_OTHER);
    errno = EINTR;
    CHECK_EQ(rt_os_err(), RT_OS_E_INTR);
    errno = EAGAIN;
    CHECK_EQ(rt_os_err(), RT_OS_E_AGAIN);
    errno = EINPROGRESS;
    CHECK_EQ(rt_os_err(), RT_OS_E_INPROGRESS);
    errno = ENOSYS;
    CHECK_EQ(rt_os_err(), RT_OS_E_NOTSUP);
}

static void errno_values_map_to_the_io_causes(void) {
    CHECK_EQ(rt_os_cause_of(ENOENT), 1);
    CHECK_EQ(rt_os_cause_of(ENOTDIR), 1);
    CHECK_EQ(rt_os_cause_of(EACCES), 2);
    CHECK_EQ(rt_os_cause_of(EBADF), 2);
    CHECK_EQ(rt_os_cause_of(EPIPE), 3);
    CHECK_EQ(rt_os_cause_of(ECONNRESET), 3);
    CHECK_EQ(rt_os_cause_of(EINVAL), 0);
}

static void the_clock_is_monotonic(void) {
    uint64_t a = rt_os_clock_ns();
    uint64_t b;
    int i;
    for (i = 0; i < 100000; i++) { b = rt_os_clock_ns(); CHECK(b >= a); a = b; }
    CHECK(a > 0);
}

static void the_wall_clock_is_near_the_host_date(void) {
    time_t before = time(NULL);
    uint64_t w = rt_os_wall_ns();
    time_t after = time(NULL);
    CHECK(w / 1000000000ULL + 1 >= (uint64_t)before);
    CHECK(w / 1000000000ULL <= (uint64_t)after + 1);
}

static void the_sampling_timer_starts_or_says_unavailable(void) {
    int r = rt_os_sample_start(1000, tick);
    CHECK(r == 0 || r == 1);
    CHECK_EQ(rt_os_sample_start(0, tick), 1);
    if (r == 0) {
        uint64_t t0 = rt_os_clock_ns();
        while (ticks < 3 && rt_os_clock_ns() - t0 < 3000000000ULL) { }
        CHECK(ticks >= 1);
    }
    rt_os_sample_stop();
#ifdef T_OS_POSIX
    CHECK_EQ(r, 1);
#else
    CHECK_EQ(r, 0);
#endif
}

static void files_follow_the_four_open_modes(void) {
    int64_t sz = -1;
    char buf[16];
    int fd;
    snprintf(path, sizeof path, "%s/a", dir);
    fd = rt_os_open(path, RT_OS_OPEN_APPEND);
    CHECK(fd >= 0);
    CHECK_EQ(rt_os_write(fd, "hello", 5), 5);
    CHECK_EQ(rt_os_write(fd, "!!", 2), 2);
    CHECK_EQ(rt_os_sync(fd), 0);
    CHECK_EQ(rt_os_file_size(fd, &sz), 0);
    CHECK_EQ(sz, 7);
    CHECK(!rt_os_fd_read_only(fd));
    CHECK_EQ(rt_os_pread(fd, buf, 5, 1), 5);
    CHECK(memcmp(buf, "ello!", 5) == 0);
    CHECK_EQ(rt_os_truncate(fd, 3), 0);
    CHECK_EQ(rt_os_file_size(fd, &sz), 0);
    CHECK_EQ(sz, 3);
    rt_os_close(fd);
    fd = rt_os_open(path, RT_OS_OPEN_APPEND);          /* keeps the contents */
    CHECK_EQ(rt_os_file_size(fd, &sz), 0);
    CHECK_EQ(sz, 3);
    rt_os_close(fd);
    fd = rt_os_open(path, RT_OS_OPEN_CREATE);          /* empties */
    CHECK_EQ(rt_os_file_size(fd, &sz), 0);
    CHECK_EQ(sz, 0);
    rt_os_close(fd);
    fd = rt_os_open(path, RT_OS_OPEN_READ);
    CHECK(fd >= 0);
    CHECK(rt_os_fd_read_only(fd));
    CHECK(rt_os_write(fd, "x", 1) < 0);
    rt_os_close(fd);
    fd = rt_os_open(path, RT_OS_OPEN_WRITE_TRUNC);
    CHECK(fd >= 0);
    CHECK((fcntl(fd, F_GETFD) & FD_CLOEXEC) != 0);
    CHECK_EQ(rt_os_write(fd, "ab", 2), 2);
    rt_os_close(fd);
    {
        char to[300];
        snprintf(to, sizeof to, "%s/b", dir);
        CHECK_EQ(rt_os_rename(path, to), 0);
        fd = rt_os_open(path, RT_OS_OPEN_READ);
        CHECK(fd < 0);
        fd = rt_os_open(to, RT_OS_OPEN_READ);
        CHECK(fd >= 0);
        rt_os_close(fd);
    }
}

static void a_socket_pair_moves_bytes_and_the_poll_pair_reports_readiness(void) {
    int lfd, cfd, afd, spin;
    char buf[8];
    rt_os_pollitem it;
    struct sockaddr_in sa;
    socklen_t sl = sizeof sa;
    int port;
    lfd = rt_os_tcp_listen(0);                         /* the system picks the port */
    CHECK(lfd >= 0);
    CHECK(getsockname(lfd, (struct sockaddr*)&sa, &sl) == 0);
    port = ntohs(sa.sin_port);
    CHECK(rt_os_tcp_accept(lfd) < 0);                  /* nothing waits yet */
    CHECK_EQ(rt_os_err(), RT_OS_E_AGAIN);
    cfd = rt_os_tcp_socket();
    CHECK(cfd >= 0);
    {
        int st = rt_os_tcp_connect(cfd, port);
        CHECK(st == 0 || st == 1);
        if (st == 1) {
            rt_os_poll_set(&it, cfd, 1);
            CHECK_EQ(rt_os_poll_wait(&it, 1), 0);
            CHECK(rt_os_poll_ready(&it));
            CHECK_EQ(rt_os_tcp_connect_error(cfd), 0);
        }
    }
    afd = -1;
    for (spin = 0; spin < 1000 && afd < 0; spin++) afd = rt_os_tcp_accept(lfd);
    CHECK(afd >= 0);
    rt_os_poll_set(&it, afd, 0);
    CHECK_EQ(rt_os_sock_send(cfd, "ping", 4), 4);
    CHECK_EQ(rt_os_poll_wait(&it, 1), 0);
    CHECK(rt_os_poll_ready(&it));
    CHECK_EQ(rt_os_sock_read(afd, buf, sizeof buf), 4);
    CHECK(memcmp(buf, "ping", 4) == 0);
    CHECK(rt_os_sock_read(afd, buf, sizeof buf) < 0);  /* drained */
    CHECK_EQ(rt_os_err(), RT_OS_E_AGAIN);
    /* a file is not a zero-copy source on every platform: either bytes move, or the answer is "not supported" */
    {
        int64_t w;
        int ffd;
        snprintf(path, sizeof path, "%s/z", dir);
        ffd = rt_os_open(path, RT_OS_OPEN_APPEND);
        CHECK_EQ(rt_os_write(ffd, "0123456789", 10), 10);
        w = rt_os_sendfile(afd, ffd, 2, 6);
#if RT_OS_SENDFILE_ZC
        CHECK_EQ(w, 6);
        CHECK_EQ(rt_os_sock_read(cfd, buf, sizeof buf), 6);
        CHECK(memcmp(buf, "234567", 6) == 0);
#else
        CHECK_EQ(w, -1);
        CHECK_EQ(rt_os_err(), RT_OS_E_NOTSUP);
#endif
        rt_os_close(ffd);
    }
    rt_os_close(cfd);
    rt_os_close(afd);
    rt_os_close(lfd);
}

static void the_persistent_reactor_is_there_or_says_no(void) {
    int h = rt_os_rx_open();
    int fds[2], r;
    rt_os_rxev out[4];
    CHECK(h >= 0 || h == -1);
#ifdef RT_OS_PORTABLE
    CHECK_EQ(h, -1);
#else
    CHECK(h >= 0);
#endif
    if (h >= 0) {
        CHECK_EQ(pipe(fds), 0);
        CHECK_EQ(rt_os_rx_set(h, fds[0], 0, 0), 0);
        CHECK_EQ(write(fds[1], "x", 1), 1);
        r = rt_os_rx_wait(h, out, 4);
        CHECK_EQ(r, 1);
        CHECK_EQ(rt_os_rx_fd(&out[0]), fds[0]);
        rt_os_rx_forget(h, fds[0]);
        rt_os_close(fds[0]);
        rt_os_close(fds[1]);
        rt_os_close(h);
    }
}

static void fd_cap_and_backlog_and_writev_wrappers_work(void) {
    int cap = rt_os_fd_cap_init(RT_FD_HARD_MAX);
    int fds[2];
    rt_os_iov iov[2];
    char buf[16];
    CHECK(cap >= 64 && cap <= RT_FD_HARD_MAX);
    CHECK_EQ(RT_LISTEN_BACKLOG, 4096);
    CHECK_EQ(pipe(fds), 0);
    rt_os_iov_set(&iov[0], "hel", 3);
    rt_os_iov_set(&iov[1], "lo!", 3);
    CHECK_EQ(rt_os_file_writev(fds[1], iov, 2), 6);
    CHECK_EQ(read(fds[0], buf, sizeof buf), 6);
    CHECK(memcmp(buf, "hello!", 6) == 0);
    rt_os_close(fds[0]);
    rt_os_close(fds[1]);
}

static void the_crc_instruction_is_present_only_with_the_cpu_header(void) {
#ifdef T_OS_POSIX
#ifdef RT_OS_CRC32C_HW
    CHECK(0);                                          /* the portable platform has no hardware CRC */
#endif
#endif
    CHECK(1);
}

/* Lane 049: the counters answer with a defined source (never fatal). With hardware counters, a loop of known length counts at
   least that many user-space instructions and the group read is atomic; portable (and a host without a PMU) answers "none" and
   reads zeros; NOHW forces the unavailable answer everywhere. */
static void the_counters_are_there_or_say_so(void) {
    uint64_t c[RT_OS_CTR_N];
    volatile uint64_t sink = 0;
    uint64_t i;
    int src = rt_os_counters_open(RT_OS_CTRS_BASIC);
    CHECK(src == RT_OS_CTR_SRC_HW || src == RT_OS_CTR_SRC_NONE || src == RT_OS_CTR_SRC_CALLGRIND);
#ifdef T_OS_POSIX
    CHECK_EQ(src, RT_OS_CTR_SRC_NONE);
#endif
    rt_os_counters_start();
    for (i = 0; i < 100000; i++) sink += i;
    CHECK(sink > 0);
    rt_os_counters_stop(c);
    if (src == RT_OS_CTR_SRC_HW) {
        CHECK(c[RT_OS_CTR_INSTR] >= 100000);
        CHECK(c[RT_OS_CTR_INSTR] < 100000 * 20);
        CHECK(c[RT_OS_CTR_CYCLES] > 0);
    } else {
        CHECK_EQ(c[RT_OS_CTR_INSTR], 0);
    }
    rt_os_counters_close();
    CHECK_EQ(rt_os_counters_open(RT_OS_CTRS_NOHW) == RT_OS_CTR_SRC_HW, 0);
    rt_os_counters_close();
}

static void timespec_ms_checked_overflow_and_wall_ms(void) {
    int64_t out = 0;
    CHECK_EQ(rt_os_timespec_to_ms(0, 0, &out), 0);
    CHECK_EQ(out, 0);
    CHECK_EQ(rt_os_timespec_to_ms(-1, 500000000, &out), 0);
    CHECK_EQ(out, -500);
    CHECK_EQ(rt_os_timespec_to_ms(INT64_MAX / 1000, 807999999, &out), 0);
    errno = 0;
    CHECK_EQ(rt_os_timespec_to_ms(INT64_MAX / 1000, 808000000, &out), 1);
    CHECK_EQ(errno, EOVERFLOW);
    errno = 0;
    CHECK_EQ(rt_os_timespec_to_ms(INT64_MAX / 1000 + 1, 0, &out), 1);
    CHECK_EQ(errno, EOVERFLOW);
    errno = 0;
    CHECK_EQ(rt_os_timespec_to_ms(INT64_MIN / 1000 - 1, 0, &out), 1);
    CHECK_EQ(errno, EOVERFLOW);
    {
        time_t before = time(NULL);
        int64_t wm = rt_os_wall_ms();
        time_t after = time(NULL);
        CHECK(wm / 1000 + 1 >= (int64_t)before);
        CHECK(wm / 1000 <= (int64_t)after + 1);
    }
}

int main(void) {
    t_init();
    CHECK(mkdtemp(dir) != NULL);
    RUN(the_platform_names_itself);
    RUN(error_kinds_are_classified);
    RUN(errno_values_map_to_the_io_causes);
    RUN(the_clock_is_monotonic);
    RUN(the_wall_clock_is_near_the_host_date);
    RUN(timespec_ms_checked_overflow_and_wall_ms);
    RUN(the_sampling_timer_starts_or_says_unavailable);
    RUN(files_follow_the_four_open_modes);
    RUN(a_socket_pair_moves_bytes_and_the_poll_pair_reports_readiness);
    RUN(the_persistent_reactor_is_there_or_says_no);
    RUN(fd_cap_and_backlog_and_writev_wrappers_work);
    RUN(the_crc_instruction_is_present_only_with_the_cpu_header);
    RUN(the_counters_are_there_or_say_so);
    { char cmd[400]; snprintf(cmd, sizeof cmd, "rm -rf %s", dir); if (system(cmd) != 0) { /* leave it */ } }
    T_DONE();
}
