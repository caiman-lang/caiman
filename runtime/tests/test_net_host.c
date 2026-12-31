/* Area net (lane 303, DECISIONS 117.303): sockets over a dotted-quad IPv4 address (tcp_listen_at, tcp_connect_to) and the
   stdin read (stdin_read). The address parse, the descriptor count after failed calls, a listener on this machine's
   own non-loopback address (found with getifaddrs; the test never binds 0.0.0.0 and never connects outside this
   machine), and stdin over a pipe, a regular file and /dev/null. The wait of stdin_read (a program with a second
   riverflow) is tested in prototype/tests/host_net_stdin.rs. */
#include "harness.h"
#include <dirent.h>
#include <ifaddrs.h>
#include <net/if.h>
#ifndef IFF_UP /* the strict POSIX build (-DRT_OS_PORTABLE) hides the interface flags; these are the Linux values */
#define IFF_UP 0x1
#define IFF_LOOPBACK 0x8
#endif

static rt_str S(const char* s) { return (rt_str){s, strlen(s), NULL}; }

static int fd_count(void) {
    int n = 0;
    DIR* d = opendir(T_FD_DIR);
    if (d == NULL) return -1;
    while (readdir(d) != NULL) n++;
    closedir(d);
    return n;
}

static void the_address_parse_takes_dotted_quad_only(void) {
    uint32_t a = 0;
    CHECK_EQ(rt_ip4_of(S("127.0.0.1"), &a), 0);
    CHECK(a == rt_os_ip4_loopback());
    CHECK_EQ(rt_ip4_of(S("10.20.30.40"), &a), 0);
    CHECK(a == htonl(0x0a141e28u));
    CHECK_EQ(rt_ip4_of(S("255.255.255.255"), &a), 0);
    /* All interfaces: the parse succeeds, and nothing is bound. */
    a = 1;
    CHECK_EQ(rt_ip4_of(S("0.0.0.0"), &a), 0);
    CHECK_EQ(a, 0);
    {
        const char* bad[] = {"", "localhost", "127.0.0", "256.0.0.1", "::1", " 127.0.0.1", "127.0.0.1 ", "127.0.0.1:80", "1.2.3.4.5",
                             "127.0.0.", "a.b.c.d", "127.0.0.1\n", "-1.0.0.1", "1234567890123456"};
        size_t i;
        for (i = 0; i < sizeof bad / sizeof bad[0]; i++) CHECK_EQ(rt_ip4_of(S(bad[i]), &a), 1);
    }
    CHECK_EQ(rt_ip4_of((rt_str){"127.0.0.1\0xx", 12, NULL}, &a), 1); /* a NUL inside the text */
}

static void failed_calls_return_an_error_and_keep_no_descriptor(void) {
    const char* bad[] = {"", "localhost", "127.0.0", "256.0.0.1", "::1", " 127.0.0.1", "127.0.0.1:80"};
    int64_t out = -7;
    int before = fd_count(), i;
    CHECK(before > 0);
    for (i = 0; i < 7; i++) {
        CHECK_EQ(rt_tcp_listen_at(S(bad[i]), 7000, &out), 1);
        CHECK_EQ(rt_tcp_connect_to(S(bad[i]), 7000, &out), 1);
    }
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), -1, &out), 1);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 65536, &out), 1);
    CHECK_EQ(rt_tcp_connect_to(S("127.0.0.1"), -1, &out), 1);
    CHECK_EQ(rt_tcp_connect_to(S("127.0.0.1"), 65536, &out), 1);
    CHECK_EQ(out, -7);
    CHECK_EQ(fd_count(), before);
    CHECK_EQ(rt_tasks[rt_cur]->pend_plus1, 0);
}

static int port_of(int64_t lfd, struct sockaddr_in* a) {
    socklen_t al = sizeof *a;
    return getsockname(rt_h_fd(lfd), (struct sockaddr*)a, &al) == 0 ? ntohs(a->sin_port) : -1;
}

/* Connects through the platform layer to addr:port and returns the SO_ERROR step's result (0 connected, 1 refused). */
static int os_connect_result(uint32_t addr_be, int port) {
    int fd = rt_os_tcp_socket(), st, res;
    struct pollfd p;
    CHECK(fd >= 0);
    st = rt_os_tcp_connect_at(fd, addr_be, port);
    if (st == 2) {
        close(fd);
        return 1;
    }
    if (st == 1) {
        p.fd = fd;
        p.events = POLLOUT;
        p.revents = 0;
        CHECK(poll(&p, 1, 5000) == 1);
    }
    res = rt_os_tcp_connect_error(fd);
    close(fd);
    return res;
}

/* Like os_connect_result, except poll() expiry sets *timed_out = 1 and returns -1 (for hosts where a firewall/stealth
   mode silently drops hairpinned non-loopback SYNs). */
static int os_connect_result_or_timeout(uint32_t addr_be, int port, int timeout_ms, int* timed_out) {
    int fd = rt_os_tcp_socket(), st, res;
    struct pollfd p;
    *timed_out = 0;
    CHECK(fd >= 0);
    st = rt_os_tcp_connect_at(fd, addr_be, port);
    if (st == 2) {
        close(fd);
        return 1;
    }
    if (st == 1) {
        int pr;
        p.fd = fd;
        p.events = POLLOUT;
        p.revents = 0;
        pr = poll(&p, 1, timeout_ms);
        if (pr == 0) {
            *timed_out = 1;
            close(fd);
            return -1;
        }
        CHECK_EQ(pr, 1);
    }
    res = rt_os_tcp_connect_error(fd);
    close(fd);
    return res;
}

static void a_listener_on_the_loopback_address_accepts_a_connection(void) {
    int64_t lfd = -1, conn = -1;
    struct sockaddr_in a;
    int port, before = fd_count();
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    port = port_of(lfd, &a);
    CHECK(port > 0);
    CHECK(a.sin_addr.s_addr == rt_os_ip4_loopback());
    CHECK(fcntl(rt_h_fd(lfd), F_GETFL) & O_NONBLOCK);
    CHECK_EQ(os_connect_result(rt_os_ip4_loopback(), port), 0);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
    rt_host_close(conn);
    rt_host_close(lfd);
    CHECK_EQ(fd_count(), before);
}

/* Lane 372 (B-1046, B-1001): the peer address of a connection and the bound port of a listener. */
static void a_connected_pair_gives_the_loopback_peer_and_a_listener_gives_its_port(void) {
    int64_t lfd = -1, conn = -1, ip = 0, port = 0;
    struct sockaddr_in a;
    int cfd, before = fd_count();
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    CHECK(port >= 1 && port <= 65535);
    CHECK_EQ(port, port_of(lfd, &a));
    cfd = rt_os_tcp_socket();
    CHECK(cfd >= 0);
    if (rt_os_tcp_connect_at(cfd, rt_os_ip4_loopback(), port) == 1) {
        struct pollfd p;
        p.fd = cfd;
        p.events = POLLOUT;
        p.revents = 0;
        CHECK(poll(&p, 1, 5000) == 1);
    }
    CHECK_EQ(rt_os_tcp_connect_error(cfd), 0);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
    CHECK_EQ(rt_tcp_peer_ip4(conn, &ip), 0);
    CHECK_EQ(ip, 2130706433);
    ip = 0;
    CHECK_EQ(rt_tcp_peer_ip4(rt_h_make(cfd), &ip), 0); /* a socket made by the platform layer is a descriptor: rt_h_make names it */
    CHECK_EQ(ip, 2130706433);
    rt_host_close(rt_h_make(cfd));
    rt_host_close(conn);
    rt_host_close(lfd);
    CHECK_EQ(fd_count(), before);
}

static void an_unconnected_or_closed_descriptor_fails_the_peer_and_port_reads(void) {
    int64_t out = -7, lfd = -1;
    int fd = rt_os_tcp_socket(), before;
    int64_t fh = rt_h_make(fd); /* the handle of a socket made by the platform layer */
    CHECK(fd >= 0);
    before = fd_count();
    errno = 0;
    CHECK_EQ(rt_tcp_peer_ip4(fh, &out), 1);
    CHECK_EQ(rt_os_cause_of(errno), 3); /* ENOTCONN is the Closed cause */
    CHECK_EQ(out, -7);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    errno = 0;
    CHECK_EQ(rt_tcp_peer_ip4(lfd, &out), 1); /* a listener has no peer */
    CHECK_EQ(rt_os_cause_of(errno), 3);
    rt_host_close(lfd);
    rt_host_close(fh);
    errno = 0;
    CHECK_EQ(rt_tcp_peer_ip4(fh, &out), 1); /* a closed handle: Failed (lane 487), no longer the Denied of EBADF */
    CHECK_EQ(rt_os_cause_of(errno), 0);
    errno = 0;
    CHECK_EQ(rt_tcp_listener_port(fh, &out), 1);
    CHECK_EQ(rt_os_cause_of(errno), 0);
    CHECK(errno != 0);
    CHECK_EQ(out, -7);
    CHECK_EQ(fd_count(), before - 1); /* the socket opened above is closed; the listener came and went */
}

/* The first non-loopback IPv4 address of this machine (network order), or 0 when there is none. */
static uint32_t own_non_loopback_address(void) {
    struct ifaddrs *all = NULL, *i;
    uint32_t found = 0;
    if (getifaddrs(&all) != 0) return 0;
    for (i = all; i != NULL && found == 0; i = i->ifa_next) {
        if (i->ifa_addr == NULL || i->ifa_addr->sa_family != AF_INET || (i->ifa_flags & IFF_LOOPBACK) || !(i->ifa_flags & IFF_UP)) continue;
        found = ((struct sockaddr_in*)i->ifa_addr)->sin_addr.s_addr;
    }
    freeifaddrs(all);
    return found;
}

static void a_listener_on_a_non_loopback_address_refuses_the_loopback(void) {
    uint32_t addr = own_non_loopback_address();
    char text[32];
    int64_t lfd = -1, conn = -1;
    struct sockaddr_in a;
    int port, before = fd_count();
    int timed_out = 0, res;
    struct in_addr in;
    if (addr == 0) T_SKIP("non-loopback: no address (no non-loopback IPv4 interface is up on this machine)");
    CHECK(before > 0);
    in.s_addr = addr;
    snprintf(text, sizeof text, "%s", inet_ntoa(in));
    CHECK_EQ(rt_tcp_listen_at(S(text), 0, &lfd), 0);
    port = port_of(lfd, &a);
    CHECK(port > 0);
    CHECK(a.sin_addr.s_addr == addr);
    res = os_connect_result_or_timeout(addr, port, 1500, &timed_out);
    if (timed_out == 0) {
        CHECK_EQ(res, 0);
        t_readable(rt_h_fd(lfd));
        CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
        rt_host_close(conn);
    } else {
        printf("note: non-loopback self-connect to %s:%d timed out (host firewall/stealth mode dropped incoming SYN); checking loopback refusal only\n", text, port);
    }
    CHECK_EQ(os_connect_result(rt_os_ip4_loopback(), port), 1); /* bound to that address only */
    rt_host_close(lfd);
    CHECK_EQ(fd_count(), before);
}

/* ---- stdin_read over descriptor 0 ---- */
static int saved0 = -1;
static void stdin_from_fd(int fd) {
    if (saved0 < 0) saved0 = dup(0);
    CHECK(dup2(fd, 0) == 0);
    close(fd);
}
static void stdin_restore(void) {
    if (saved0 >= 0) {
        dup2(saved0, 0);
        close(saved0);
        saved0 = -1;
    }
}
static void stdin_pipe(const char* data, size_t n, int close_writer, int* wfd) {
    int p[2];
    CHECK(pipe(p) == 0);
    if (n > 0) CHECK((size_t)write(p[1], data, n) == n);
    if (close_writer) close(p[1]);
    else *wfd = p[1];
    stdin_from_fd(p[0]);
}

static void the_readiness_probe_tells_a_wait_from_data_and_end_of_input(void) {
    int w = -1;
    stdin_pipe("", 0, 0, &w);
    CHECK_EQ(rt_os_fd_ready(0), 0); /* an open pipe with nothing in it: a read would wait */
    CHECK_EQ((int)write(w, "x", 1), 1);
    CHECK_EQ(rt_os_fd_ready(0), 1);
    close(w);
    CHECK_EQ(rt_os_fd_ready(0), 1); /* data, then end of input */
    stdin_restore();
}

static void stdin_end_of_input_is_zero_every_time_and_the_flags_are_untouched(void) {
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(4096);
    int w = -1, fl, k;
    stdin_pipe("", 0, 1, &w);
    fl = fcntl(0, F_GETFL);
    for (k = 0; k < 3; k++) {
        out = -1;
        CHECK_EQ(rt_stdin_read(&b, 0, 4096, &out), 0);
        CHECK_EQ(out, 0);
    }
    CHECK_EQ(fcntl(0, F_GETFL), fl);
    CHECK((fcntl(0, F_GETFL) & O_NONBLOCK) == 0);
    stdin_restore();
    rt_bytes_free(b);
}

static void stdin_reads_ten_bytes_then_zero(void) {
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(4096);
    int w = -1, fl;
    stdin_pipe("0123456789", 10, 1, &w);
    fl = fcntl(0, F_GETFL);
    CHECK_EQ(rt_stdin_read(&b, 0, 4096, &out), 0);
    CHECK_EQ(out, 10);
    CHECK(memcmp(b.p, "0123456789", 10) == 0);
    CHECK_EQ(rt_stdin_read(&b, 0, 4096, &out), 0);
    CHECK_EQ(out, 0);
    CHECK_EQ(fcntl(0, F_GETFL), fl); /* never left non-blocking */
    stdin_restore();
    rt_bytes_free(b);
}

static void stdin_reads_a_regular_file_and_dev_null(void) {
    char path[] = "/tmp/rt_stdin_XXXXXX";
    int fd = mkstemp(path);
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(64);
    CHECK(fd >= 0);
    CHECK_EQ((int)write(fd, "regular file", 12), 12);
    CHECK(lseek(fd, 0, SEEK_SET) == 0);
    stdin_from_fd(fd); /* a regular file is "ready" for poll and epoll refuses it: the read goes directly */
    CHECK_EQ(rt_stdin_read(&b, 0, 64, &out), 0);
    CHECK_EQ(out, 12);
    CHECK(memcmp(b.p, "regular file", 12) == 0);
    CHECK_EQ(rt_stdin_read(&b, 0, 64, &out), 0);
    CHECK_EQ(out, 0);
    stdin_restore();
    unlink(path);
    stdin_from_fd(open("/dev/null", O_RDONLY));
    CHECK_EQ(rt_stdin_read(&b, 0, 64, &out), 0);
    CHECK_EQ(out, 0);
    stdin_restore();
    rt_bytes_free(b);
}

static void stdin_fills_at_an_offset_and_extends_the_length(void) {
    int64_t out = -1;
    rt_bytes b = rt_bytes_with_cap(16);
    int w = -1;
    stdin_pipe("abcdef", 6, 1, &w);
    CHECK_EQ(rt_stdin_read(&b, 0, 4, &out), 0);
    CHECK_EQ(out, 4);
    CHECK_EQ(b.n, 4);
    CHECK_EQ(rt_stdin_read(&b, 4, 12, &out), 0);
    CHECK_EQ(out, 2);
    CHECK_EQ(b.n, 6);
    CHECK(memcmp(b.p, "abcdef", 6) == 0);
    CHECK_EQ(rt_stdin_read(&b, 0, 0, &out), 0); /* n = 0 reads nothing and does not wait */
    CHECK_EQ(out, 0);
    stdin_restore();
    rt_bytes_free(b);
}

static void stdin_past_the_buffer(void) {
    rt_bytes b = rt_bytes_new(8);
    int64_t out = 0;
    rt_stdin_read(&b, 4, 8, &out);
}
static void tcp_read_past_the_buffer(void) {
    rt_bytes b = rt_bytes_new(8);
    int64_t out = 0;
    rt_tcp_read(0, &b, 4, 8, &out);
}
static void stdin_past_the_end_stops_with_the_message_of_tcp_read(void) {
    CHECK(t_expect_fail(stdin_past_the_buffer, "bytes index out of range"));
    CHECK(t_expect_fail(tcp_read_past_the_buffer, "bytes index out of range"));
}

static void a_deadline_that_passed_fails_the_read(void) {
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(8);
    int w = -1;
    stdin_pipe("zz", 2, 0, &w);
    rt_tasks[rt_cur]->timed_out = 1; /* the riverflow's last wait ended by its net_deadline */
    CHECK_EQ(rt_stdin_read(&b, 0, 8, &out), 1);
    CHECK_EQ(rt_tasks[rt_cur]->timed_out, 0);
    CHECK_EQ(rt_stdin_read(&b, 0, 8, &out), 0); /* the flag is cleared: the next call reads */
    CHECK_EQ(out, 2);
    close(w);
    stdin_restore();
    rt_bytes_free(b);
}

static void a_write_only_descriptor_zero_is_ready_so_the_read_fails_at_once(void) {
    int p[2];
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(8);
    CHECK(pipe(p) == 0);
    stdin_from_fd(p[1]); /* descriptor 0 is the write end; the read end stays open */
    CHECK_EQ(rt_os_fd_ready(0), 1); /* poll(POLLIN) never reports a write end: without the flag check the read would wait */
    CHECK_EQ(rt_stdin_read(&b, 0, 8, &out), 1); /* EBADF: Err(IoError) */
    stdin_restore();
    close(p[0]);
    rt_bytes_free(b);
}

static void a_second_waiter_for_descriptor_zero_fails_instead_of_replacing_the_first(void) {
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(8);
    int w = -1;
    stdin_pipe("", 0, 0, &w); /* an open pipe with nothing in it: a read would wait */
    rt_fd_page0[0].task = 2;  /* another riverflow (id 1) already waits on descriptor 0 */
    CHECK_EQ(rt_stdin_read(&b, 0, 8, &out), 1);
    CHECK_EQ(rt_fd_page0[0].task, 2); /* the first waiter is still the registered one */
    rt_fd_page0[0].task = 0;
    close(w);
    stdin_restore();
    rt_bytes_free(b);
}

/* ---- Lane 487: a host handle carries a generation (DECISIONS 117.487). A call on a closed handle answers Failed (return 1, an
   errno whose cause is 0) before any system call, and never reaches a descriptor number that another socket or file took. ---- */
static uint64_t sys_total(void) {
    uint64_t s = 0;
    int i;
    for (i = 0; i < RT_SYS_N; i++) s += rt_st_sys[i];
    return s;
}
#define STALE_FAILS(call) do { uint64_t s0_ = sys_total(); int r_, e_; errno = 0; r_ = (call); e_ = errno; \
    CHECK_EQ(r_, 1); CHECK(e_ != 0); CHECK_EQ(rt_os_cause_of(e_), 0); CHECK(sys_total() == s0_); } while (0)

/* A raw client socket connected to the loopback port (a plain descriptor of the test, not a runtime handle). */
static int raw_client(int64_t port) {
    int fd = rt_os_tcp_socket();
    CHECK(fd >= 0);
    if (rt_os_tcp_connect_at(fd, rt_os_ip4_loopback(), port) == 1) {
        struct pollfd p;
        p.fd = fd;
        p.events = POLLOUT;
        p.revents = 0;
        CHECK(poll(&p, 1, 5000) == 1);
    }
    CHECK_EQ(rt_os_tcp_connect_error(fd), 0);
    return fd;
}

static void a_closed_connection_or_listener_handle_fails_with_cause_failed_and_no_system_call(void) {
    int64_t lfd = -1, conn = -1, conn2 = -1, f = -1, out = 77, port = 0;
    rt_bytes w = rt_bytes_new(8), r = rt_bytes_with_cap(8);
    char dir[] = "/tmp/rt_net487_XXXXXX";
    char fp[64];
    int c1, c2, k;
    CHECK(mkdtemp(dir) != NULL);
    snprintf(fp, sizeof fp, "%s/f", dir);
    CHECK_EQ(rt_file_create(S(fp), &f), 0);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    c1 = raw_client(port);
    c2 = raw_client(port);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn2), 0);
    rt_host_close(conn);
    STALE_FAILS(rt_tcp_read(conn, &r, 0, 4, &out));
    STALE_FAILS(rt_tcp_write(conn, w, 0, 4, &out));
    STALE_FAILS(rt_tcp_peer_ip4(conn, &out));
    STALE_FAILS(rt_tcp_listener_port(conn, &out));
    STALE_FAILS(rt_tcp_sendfile(conn, f, 0, 4, &out));      /* the socket is stale */
    rt_host_close(f);
    STALE_FAILS(rt_tcp_sendfile(conn2, f, 0, 4, &out));     /* the file is stale: the second handle is decoded too */
    rt_host_close(lfd);
    STALE_FAILS(rt_tcp_accept(lfd, &out));
    STALE_FAILS(rt_tcp_listener_port(lfd, &out));
    STALE_FAILS(rt_tcp_peer_ip4(lfd, &out));
    CHECK_EQ(out, 77);
    CHECK_EQ(r.n, 0);
    rt_host_close(conn2);
    close(c1); close(c2);
    rt_bytes_free(w); rt_bytes_free(r);
    k = snprintf(fp, sizeof fp, "rm -rf %s", dir);
    if (k > 0 && system(fp) != 0) { /* leave it */ }
}

static void a_stale_socket_handle_never_reaches_the_connection_that_took_its_descriptor_number(void) {
    int64_t lfd = -1, conn1 = -1, conn2 = -1, out = 77, port = 0;
    rt_bytes z = rt_bytes_new(4), ok = rt_bytes_new(2), r = rt_bytes_with_cap(8);
    char buf[8];
    int c1, c2;
    ssize_t n;
    memcpy(z.p, "ZZZZ", 4);
    memcpy(ok.p, "ok", 2);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    c1 = raw_client(port);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn1), 0);
    c2 = raw_client(port);                                  /* takes a free number above conn1's */
    rt_host_close(conn1);                                   /* frees conn1's number: the next accept takes it, on Linux */
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn2), 0);
    CHECK_EQ(send(c2, "hi", 2, 0), 2);                      /* waiting for conn2 to read; the base would read it through conn1 */
    STALE_FAILS(rt_tcp_write(conn1, z, 0, 4, &out));
    n = recv(c2, buf, sizeof buf, MSG_DONTWAIT);
    CHECK_EQ(n, -1);                                        /* nothing was sent to c2 through the stale handle */
    CHECK_EQ(errno, EAGAIN);
    STALE_FAILS(rt_tcp_read(conn1, &r, 0, 4, &out));
    CHECK_EQ(r.n, 0);                                       /* c2's "hi" was not consumed through the stale handle */
    STALE_FAILS(rt_tcp_peer_ip4(conn1, &out));
    CHECK_EQ(rt_tcp_write(conn2, ok, 0, 2, &out), 0);       /* conn2 itself works */
    CHECK_EQ(out, 2);
    t_readable(c2);
    CHECK_EQ(recv(c2, buf, sizeof buf, 0), 2);
    CHECK(memcmp(buf, "ok", 2) == 0);
    rt_host_close(conn1);                                   /* a second close of conn1 closes nothing: conn2 stays open */
    CHECK_EQ(rt_tcp_write(conn2, ok, 0, 2, &out), 0);
    t_readable(c2);
    CHECK_EQ(recv(c2, buf, sizeof buf, 0), 2);
    rt_host_close(conn2);
    rt_host_close(lfd);
    close(c1); close(c2);
    rt_bytes_free(z); rt_bytes_free(ok); rt_bytes_free(r);
}

/* As in test_file.c: every free number below RT_MAXFD filled with /dev/null, so the next descriptor the kernel gives is RT_MAXFD. */
static int fill_below_maxfd(unsigned char* taken) {
    struct rlimit rl;
    int nul, i;
    if (getrlimit(RLIMIT_NOFILE, &rl) != 0) return -1;
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur <= (rlim_t)RT_MAXFD) return -1;
    nul = open("/dev/null", O_RDONLY);
    if (nul < 0) return -1;
    memset(taken, 0, RT_MAXFD);
    for (i = 3; i < RT_MAXFD; i++) {
        if (i == nul) continue;
        if (fcntl(i, F_GETFD) >= 0) continue;
        if (dup2(nul, i) == i) taken[i] = 1;
    }
    if (nul < RT_MAXFD) taken[nul] = 1;
    else close(nul);
    return 0;
}

/* Ruling 118.21: a descriptor at or above RT_MAXFD is served untagged (the handle is the bare descriptor), as on the base. The
   case makes an accepted connection, a listener and a pending-then-completed connect at RT_MAXFD, one at a time. */
static void a_descriptor_at_or_above_maxfd_is_served_untagged_for_an_accept_a_listener_and_a_connect(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t lfd = -1, conn = -5, out = -5, port = 0, n = 0;
    int c, c2, r, i;
    rt_bytes b = rt_bytes_new(8);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    c = raw_client(port);                                   /* a connection waits to be accepted */
    if (fill_below_maxfd(taken) != 0) {
        rt_host_close(lfd); close(c); rt_bytes_free(b);
        T_SKIP("maxfd: the soft descriptor limit is at most %d (the test needs a descriptor number at RT_MAXFD)", RT_MAXFD);
    }
    t_readable(rt_h_fd(lfd));
    errno = 0; r = rt_tcp_accept(lfd, &conn);
    CHECK_EQ(r, 0);                                         /* served: the accepted descriptor is RT_MAXFD */
    CHECK_EQ(conn, RT_MAXFD);                               /* untagged */
    CHECK_EQ(rt_h_fd(conn), RT_MAXFD);
    CHECK_EQ(send(c, "hi", 2, 0), 2);
    t_readable(rt_h_fd(conn));
    CHECK_EQ(rt_tcp_read(conn, &b, 0, 8, &n), 0);           /* the read goes through the handle */
    CHECK_EQ(n, 2);
    CHECK_EQ(rt_tcp_write(conn, b, 0, 2, &out), 0);
    CHECK_EQ(out, 2);
    rt_host_close(conn);
    CHECK(fcntl(RT_MAXFD, F_GETFD) < 0);                    /* closed by its handle, not leaked */
    out = -5;                                               /* c stays open: its number must not be free for the listener below */
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &out), 0); /* a listener at RT_MAXFD */
    CHECK_EQ(rt_h_fd(out), RT_MAXFD);                       /* the number again (lane 491: with its next count in the high half) */
    CHECK_EQ(rt_tcp_listener_port(out, &port), 0);
    c2 = raw_client(port);
    t_readable(rt_h_fd(out));
    CHECK_EQ(rt_tcp_accept(out, &conn), 0);                 /* the accepted number is above RT_MAXFD too: untagged */
    CHECK(conn > RT_MAXFD);
    CHECK_EQ(rt_h_fd(conn), conn);
    rt_host_close(conn); close(c2);
    rt_host_close(out);
    CHECK(fcntl(RT_MAXFD, F_GETFD) < 0);
    CHECK(fcntl((int)conn, F_GETFD) < 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);          /* the first listener (a small number) is still a live handle */
    r = rt_tcp_connect_to(S("127.0.0.1"), port, &out);      /* the socket is RT_MAXFD: no refusal, the connect starts */
    if (r == 2) r = rt_tcp_connect_to(S("127.0.0.1"), port, &out);
    CHECK_EQ(r, 0);
    CHECK_EQ(rt_h_fd(out), RT_MAXFD);
    CHECK_EQ(rt_tasks[rt_cur]->pend_plus1, 0);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
    rt_host_close(conn);
    rt_host_close(out);
    CHECK(fcntl(RT_MAXFD, F_GETFD) < 0);
    for (i = 0; i < RT_MAXFD; i++) if (taken[i]) close(i);
    close(c);
    rt_host_close(lfd);
    rt_bytes_free(b);
}

/* Ruling 118.21: a stale handle of a small number (the generation in the high half) and a handle with a high half on a low half at
   or above RT_MAXFD are refused with Failed and no system call, on the socket calls too. */
static void a_wrong_high_half_is_refused_for_the_socket_calls_without_a_system_call(void) {
    int64_t lfd = -1, conn = -5, port = 0, out = 77;
    int c, fd;
    uint32_t g;
    rt_bytes b = rt_bytes_new(8);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    c = raw_client(port);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
    fd = rt_h_fd(conn);
    g = rt_fd_at(fd)->gen;
    CHECK_EQ(conn, ((int64_t)g << 32) | fd);
    STALE_FAILS(rt_tcp_read(((int64_t)(g + 1u) << 32) | fd, &b, 0, 8, &out));
    STALE_FAILS(rt_tcp_write(((int64_t)(g + 1u) << 32) | fd, b, 0, 1, &out));
    STALE_FAILS(rt_tcp_peer_ip4(((int64_t)(g + 1u) << 32) | fd, &out));
    STALE_FAILS(rt_tcp_read(((int64_t)1 << 32) | RT_MAXFD, &b, 0, 8, &out));
    STALE_FAILS(rt_tcp_write(((int64_t)2 << 32) | (RT_MAXFD + 7), b, 0, 1, &out));
    STALE_FAILS(rt_tcp_accept(((int64_t)1 << 32) | RT_MAXFD, &out));
    STALE_FAILS(rt_tcp_listener_port(((int64_t)1 << 32) | RT_MAXFD, &out));
    CHECK_EQ(out, 77);
    CHECK_EQ(rt_tcp_peer_ip4(conn, &out), 0);               /* the live handle works */
    rt_host_close(conn); close(c);
    rt_host_close(lfd);
    rt_bytes_free(b);
}

/* ---- Lane 491 (DECISIONS 117.491): a big connection or listener (a number at or above RT_MAXFD) has a generation too: a stale
   handle of it fails with Failed and no system call, and never reaches the connection or listener that took its number. ---- */
static void unfill_below_maxfd(const unsigned char* taken) {
    int i;
    for (i = 0; i < RT_MAXFD; i++) if (taken[i]) close(i);
}

static void a_closed_big_connection_or_listener_handle_fails_with_cause_failed_and_no_system_call(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t lfd = -1, conn = -1, conn2 = -1, l2 = -1, f = -1, out = 77, port = 0;
    rt_bytes w = rt_bytes_new(8), r = rt_bytes_with_cap(8);
    char dir[] = "/tmp/rt_net491_XXXXXX";
    char fp[64];
    int c1, c2, k;
    CHECK(mkdtemp(dir) != NULL);
    snprintf(fp, sizeof fp, "%s/f", dir);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    c1 = raw_client(port);
    c2 = raw_client(port);
    if (fill_below_maxfd(taken) != 0) {
        rt_host_close(lfd); close(c1); close(c2); rt_bytes_free(w); rt_bytes_free(r); rmdir(dir);
        T_SKIP("maxfd: the soft descriptor limit is at most %d (the test needs a descriptor number at RT_MAXFD)", RT_MAXFD);
    }
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn), 0);
    CHECK(rt_h_fd(conn) >= RT_MAXFD);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn2), 0);
    CHECK_EQ(rt_file_create(S(fp), &f), 0);
    rt_host_close(conn);                                    /* its number is free now: nobody took it */
    STALE_FAILS(rt_tcp_read(conn, &r, 0, 4, &out));        /* the base answered EBADF from the kernel: Denied, after a system call */
    STALE_FAILS(rt_tcp_write(conn, w, 0, 4, &out));
    STALE_FAILS(rt_tcp_peer_ip4(conn, &out));
    STALE_FAILS(rt_tcp_listener_port(conn, &out));
    STALE_FAILS(rt_tcp_accept(conn, &out));
    STALE_FAILS(rt_tcp_sendfile(conn, f, 0, 4, &out));      /* the socket is stale */
    rt_host_close(f);
    STALE_FAILS(rt_tcp_sendfile(conn2, f, 0, 4, &out));     /* the file is stale: the second handle is decoded too */
    {
        uint64_t c0 = rt_st_sys[RT_SYS_CLOSE];
        rt_host_close(conn);                                /* a second close: nothing */
        CHECK(rt_st_sys[RT_SYS_CLOSE] == c0);
    }
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &l2), 0); /* a big listener, closed */
    CHECK(rt_h_fd(l2) >= RT_MAXFD);
    rt_host_close(l2);
    STALE_FAILS(rt_tcp_accept(l2, &out));
    STALE_FAILS(rt_tcp_listener_port(l2, &out));
    STALE_FAILS(rt_tcp_peer_ip4(l2, &out));
    CHECK_EQ(out, 77);
    CHECK_EQ(r.n, 0);
    rt_host_close(conn2);
    unfill_below_maxfd(taken);
    close(c1); close(c2);
    rt_host_close(lfd);
    rt_bytes_free(w); rt_bytes_free(r);
    k = snprintf(fp, sizeof fp, "rm -rf %s", dir);
    if (k > 0 && system(fp) != 0) { /* leave it */ }
}

static void a_stale_big_socket_handle_never_reaches_the_connection_or_listener_that_took_its_number(void) {
    static unsigned char taken[RT_MAXFD];
    int64_t lfd = -1, conn1 = -1, conn2 = -1, conn3 = -1, l2 = -1, l3 = -1, f = -1, g = -1, out = 77, port = 0, port3 = 0;
    rt_bytes z = rt_bytes_new(4), ok = rt_bytes_new(2), r = rt_bytes_with_cap(8);
    char dir[] = "/tmp/rt_net491_XXXXXX";
    char fp[64], buf[8];
    int c1, c2, c3, k, rc, e;
    ssize_t n;
    memcpy(z.p, "ZZZZ", 4);
    memcpy(ok.p, "ok", 2);
    CHECK(mkdtemp(dir) != NULL);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    c1 = raw_client(port);
    c2 = raw_client(port);
    if (fill_below_maxfd(taken) != 0) {
        rt_host_close(lfd); close(c1); close(c2); rt_bytes_free(z); rt_bytes_free(ok); rt_bytes_free(r); rmdir(dir);
        T_SKIP("maxfd: the soft descriptor limit is at most %d (the test needs a descriptor number at RT_MAXFD)", RT_MAXFD);
    }
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn1), 0);
    CHECK(rt_h_fd(conn1) >= RT_MAXFD);
    rt_host_close(conn1);
    t_readable(rt_h_fd(lfd));
    CHECK_EQ(rt_tcp_accept(lfd, &conn2), 0);                /* the kernel gives conn1's number to c2's connection */
    CHECK_EQ(rt_h_fd(conn2), (int)(uint32_t)conn1);
    CHECK_EQ(send(c2, "hi", 2, 0), 2);                      /* two bytes wait for conn2 */
    {
        uint64_t s0 = sys_total();
        errno = 0; rc = rt_tcp_read(conn1, &r, 0, 4, &out); e = errno;
        printf("     bytes of conn2 read through the stale big handle: %lld (return %d)\n", (long long)r.n, rc);
        CHECK_EQ(r.n, 0);                                   /* the base consumed c2's "hi" here */
        CHECK_EQ(rc, 1);
        CHECK_EQ(rt_os_cause_of(e), 0);
        CHECK(sys_total() == s0);
    }
    CHECK(conn2 != conn1);
    STALE_FAILS(rt_tcp_write(conn1, z, 0, 4, &out));
    n = recv(c2, buf, sizeof buf, MSG_DONTWAIT);
    CHECK_EQ(n, -1);                                        /* nothing was sent to c2 through the stale handle */
    CHECK_EQ(errno, EAGAIN);
    STALE_FAILS(rt_tcp_peer_ip4(conn1, &out));
    STALE_FAILS(rt_tcp_listener_port(conn1, &out));
    STALE_FAILS(rt_tcp_accept(conn1, &out));
    snprintf(fp, sizeof fp, "%s/f", dir);
    CHECK_EQ(rt_file_create(S(fp), &f), 0);
    CHECK_EQ(rt_file_append(f, z, 0, 4, &out), 0);
    STALE_FAILS(rt_tcp_sendfile(conn1, f, 0, 4, &out));
    rt_host_close(f);
    snprintf(fp, sizeof fp, "%s/g", dir);
    CHECK_EQ(rt_file_create(S(fp), &g), 0);                 /* the file's number goes to file g */
    CHECK_EQ(rt_h_fd(g), (int)(uint32_t)f);
    CHECK_EQ(rt_file_append(g, z, 0, 4, &out), 0);
    STALE_FAILS(rt_tcp_sendfile(conn2, f, 0, 4, &out));     /* the stale file handle does not send g's bytes */
    n = recv(c2, buf, sizeof buf, MSG_DONTWAIT);
    CHECK_EQ(n, -1);
    CHECK_EQ(rt_tcp_read(conn2, &r, 0, 8, &out), 0);        /* conn2 itself reads its two bytes */
    CHECK_EQ(out, 2);
    CHECK(memcmp(r.p, "hi", 2) == 0);
    {
        uint64_t c0 = rt_st_sys[RT_SYS_CLOSE];
        rt_host_close(conn1);                               /* a second close of conn1 closes nothing: conn2 stays open */
        CHECK(rt_st_sys[RT_SYS_CLOSE] == c0);
    }
    CHECK_EQ(rt_tcp_write(conn2, ok, 0, 2, &out), 0);
    t_readable(c2);
    CHECK_EQ(recv(c2, buf, sizeof buf, 0), 2);
    CHECK(memcmp(buf, "ok", 2) == 0);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &l2), 0); /* a big listener, closed, its number taken by another listener */
    CHECK(rt_h_fd(l2) >= RT_MAXFD);
    rt_host_close(l2);
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &l3), 0);
    CHECK_EQ(rt_h_fd(l3), (int)(uint32_t)l2);
    CHECK_EQ(rt_tcp_listener_port(l3, &port3), 0);
    c3 = raw_client(port3);                                 /* one connection waits on l3 */
    out = 77;
    STALE_FAILS(rt_tcp_listener_port(l2, &out));
    STALE_FAILS(rt_tcp_accept(l2, &out));                   /* the base took l3's waiting connection here */
    STALE_FAILS(rt_tcp_peer_ip4(l2, &out));
    CHECK_EQ(out, 77);
    t_readable(rt_h_fd(l3));
    CHECK_EQ(rt_tcp_accept(l3, &conn3), 0);                 /* the waiting connection is still l3's */
    rt_host_close(conn3);
    close(c3);
    rt_host_close(l3);
    rt_host_close(g);
    rt_host_close(conn2);
    unfill_below_maxfd(taken);
    close(c1); close(c2);
    rt_host_close(lfd);
    rt_bytes_free(z); rt_bytes_free(ok); rt_bytes_free(r);
    k = snprintf(fp, sizeof fp, "rm -rf %s", dir);
    if (k > 0 && system(fp) != 0) { /* leave it */ }
}

static void sanitize_stdin_guards_closed_fd0(void) {
    int64_t out = -1;
    rt_bytes b = rt_bytes_new(8);
    int fd;
    if (saved0 < 0) saved0 = dup(0);
    CHECK(saved0 >= 0);
    close(0);
    CHECK_EQ(rt_os_sanitize_stdin(), 0);
    CHECK(fcntl(0, F_GETFD) >= 0); /* /dev/null now occupies fd 0 */
    fd = open("/dev/null", O_RDONLY);
    CHECK(fd > 0); /* new descriptors never get fd 0 */
    close(fd);
    rt_stdin_ok = 0;
    errno = 0;
    CHECK_EQ(rt_stdin_read(&b, 0, 8, &out), 1);
    CHECK_EQ(rt_os_cause_of(errno), 2); /* EBADF -> Denied */
    rt_stdin_ok = 1;
    stdin_restore();
    rt_bytes_free(b);
}

static void async_connect_error_preserves_so_error_errno(void) {
    int64_t lfd = -1, out = -1;
    int port, fd, st;
    CHECK_EQ(rt_tcp_listen_at(S("127.0.0.1"), 0, &lfd), 0);
    port = port_of(lfd, &(struct sockaddr_in){0});
    rt_host_close(lfd);
    /* Direct platform check: async connect to closed port sets errno from SO_ERROR */
    fd = rt_os_tcp_socket();
    CHECK(fd >= 0);
    st = rt_os_tcp_connect_at(fd, rt_os_ip4_loopback(), port);
    if (st == 1) {
        struct pollfd p;
        p.fd = fd;
        p.events = POLLOUT;
        p.revents = 0;
        CHECK_EQ(poll(&p, 1, 5000), 1);
        errno = 0;
        CHECK_EQ(rt_os_tcp_connect_error(fd), 1);
        CHECK(errno != 0);
    }
    close(fd);
    /* Runtime rt_tcp_connect check: errno stays non-zero after rt_fd_close on failure */
    errno = 0;
    if (rt_tcp_connect(port, &out) == 2) {
        struct pollfd p;
        int pfd = (int)(rt_tasks[rt_cur]->pend_plus1 - 1);
        p.fd = pfd;
        p.events = POLLOUT;
        p.revents = 0;
        CHECK_EQ(poll(&p, 1, 5000), 1);
        errno = 0;
        CHECK_EQ(rt_tcp_connect(port, &out), 1);
    }
    CHECK(errno != 0);
}

static void recycled_fd_clears_short_fd_and_keeps_deadline(void) {
    int sv[2];
    int64_t h1, h2, out = -1;
    int fd_num;
    rt_bytes b = rt_bytes_new(8);
    CHECK_EQ(socketpair(AF_UNIX, SOCK_STREAM, 0, sv), 0);
    rt_fd_nonblock(sv[0]);
    rt_fd_nonblock(sv[1]);
    fd_num = sv[0];
    h1 = rt_h_make(fd_num);
    CHECK_EQ(rt_tcp_write(h1, b, 0, 4, &out), 0);
    CHECK_EQ(rt_fd_at(fd_num)->short_fd, 1);
    rt_host_close(h1);
    CHECK_EQ(rt_fd_at(fd_num)->short_fd, 0);
    /* Recycle the exact fd_num with buffered data and verify immediate tcp_read preserves net_deadline */
    {
        int sv2[2];
        CHECK_EQ(socketpair(AF_UNIX, SOCK_STREAM, 0, sv2), 0);
        rt_fd_nonblock(sv2[0]);
        rt_fd_nonblock(sv2[1]);
        if (sv2[0] != fd_num) {
            CHECK_EQ(dup2(sv2[0], fd_num), fd_num);
            close(sv2[0]);
            rt_fd_nonblock(fd_num);
        }
        h2 = rt_h_make(fd_num);
        CHECK_EQ((int)write(sv2[1], "ping", 4), 4);
        rt_net_deadline(500);
        CHECK_EQ(rt_tcp_read(h2, &b, 0, 4, &out), 0);
        CHECK_EQ(out, 4);
        CHECK_EQ(rt_tasks[rt_cur]->dl_ms_next, 500); /* deadline untouched: did not suspend */
        rt_net_deadline(0);
        rt_host_close(h2);
        close(sv2[1]);
    }
    close(sv[1]);
    rt_bytes_free(b);
}

int main(void) {
    t_init();
    RUN(the_address_parse_takes_dotted_quad_only);
    RUN(failed_calls_return_an_error_and_keep_no_descriptor);
    RUN(a_listener_on_the_loopback_address_accepts_a_connection);
    RUN(a_listener_on_a_non_loopback_address_refuses_the_loopback);
    RUN(a_connected_pair_gives_the_loopback_peer_and_a_listener_gives_its_port);
    RUN(an_unconnected_or_closed_descriptor_fails_the_peer_and_port_reads);
    RUN(the_readiness_probe_tells_a_wait_from_data_and_end_of_input);
    RUN(stdin_end_of_input_is_zero_every_time_and_the_flags_are_untouched);
    RUN(stdin_reads_ten_bytes_then_zero);
    RUN(stdin_reads_a_regular_file_and_dev_null);
    RUN(stdin_fills_at_an_offset_and_extends_the_length);
    RUN(stdin_past_the_end_stops_with_the_message_of_tcp_read);
    RUN(a_deadline_that_passed_fails_the_read);
    RUN(a_write_only_descriptor_zero_is_ready_so_the_read_fails_at_once);
    RUN(a_second_waiter_for_descriptor_zero_fails_instead_of_replacing_the_first);
    RUN(sanitize_stdin_guards_closed_fd0);
    RUN(async_connect_error_preserves_so_error_errno);
    RUN(recycled_fd_clears_short_fd_and_keeps_deadline);
    RUN(a_closed_connection_or_listener_handle_fails_with_cause_failed_and_no_system_call);
    RUN(a_stale_socket_handle_never_reaches_the_connection_that_took_its_descriptor_number);
    RUN(a_descriptor_at_or_above_maxfd_is_served_untagged_for_an_accept_a_listener_and_a_connect);
    RUN(a_wrong_high_half_is_refused_for_the_socket_calls_without_a_system_call);
    RUN(a_closed_big_connection_or_listener_handle_fails_with_cause_failed_and_no_system_call);
    RUN(a_stale_big_socket_handle_never_reaches_the_connection_or_listener_that_took_its_number);
    T_DONE();
}
