/* Area file/sendfile + net: tcp_sendfile (kernel sendfile, or the pread+send fallback when built with
   -DRT_SF_FORCE_FALLBACK), short sends against a slow reader, a closed peer (SIGPIPE ignored, lane 012 B1), tcp_write
   with MSG_NOSIGNAL, and the read hint (rt_short_fd). */
#include "harness.h"

static unsigned char pat(size_t i) { return (unsigned char)((i * 131u + (i >> 8)) & 0xFF); }

/* A temporary file of n pattern bytes, opened read-only like a segment file. */
static int64_t make_file(size_t n) {
    char path[] = "/tmp/rt_sf_XXXXXX";
    int fd = mkstemp(path);
    unsigned char* b = (unsigned char*)malloc(n ? n : 1);
    CHECK(fd >= 0 && b != NULL);
    for (size_t i = 0; i < n; i++) b[i] = pat(i);
    CHECK_EQ(write(fd, b, n), (ssize_t)n);
    free(b);
    close(fd);
    fd = open(path, O_RDONLY | O_CLOEXEC);
    CHECK(fd >= 0);
    unlink(path);
    return rt_h_make(fd); /* the file's handle (lane 487): an int64, the generation is its high half */
}

typedef struct { int fd; size_t want; size_t got; unsigned char* buf; int delay_us; } reader_t;
static void* reader_main(void* arg) {
    reader_t* r = (reader_t*)arg;
    while (r->got < r->want) {
        size_t chunk = r->want - r->got < 16384 ? r->want - r->got : 16384;
        ssize_t k = read(r->fd, r->buf + r->got, chunk);
        if (k < 0 && errno == EINTR) continue;
        if (k <= 0) break;
        r->got += (size_t)k;
        if (r->delay_us > 0) { struct timespec d = {0, (long)r->delay_us * 1000L}; nanosleep(&d, NULL); }
    }
    return NULL;
}

static void init_process_ignores_sigpipe(void) {
    struct sigaction old;
    CHECK_EQ(sigaction(SIGPIPE, NULL, &old), 0);
    CHECK(old.sa_handler == SIG_IGN);
}

static void a_small_send_arrives_whole(void) {
    int64_t lfd, srv, out = -1;
    int cli;
    int64_t ffd = make_file(1000);
    unsigned char got[1000];
    t_tcp_pair(&lfd, &cli, &srv, 0);
    rt_cur = 0;
    {
        uint64_t copied_before = rt_st_bytes_copied;
        CHECK_EQ(rt_tcp_sendfile(srv, ffd, 0, 1000, &out), 0);
        CHECK_EQ(out, 1000);
#if !RT_OS_SENDFILE_ZC
        CHECK(rt_st_bytes_copied >= copied_before + 2000);
#else
        (void)copied_before;
#endif
    }
    CHECK_EQ(recv(cli, got, 1000, MSG_WAITALL), 1000);
    for (int i = 0; i < 1000; i++) CHECK_EQ(got[i], pat((size_t)i));
    CHECK_EQ(rt_fd_at(rt_h_fd(srv))->short_fd, 1);               /* like a write: the next read waits first */
    out = -1;
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, 300, 50, &out), 0);   /* from an offset; the file position is not used */
    CHECK_EQ(out, 50);
    CHECK_EQ(recv(cli, got, 50, MSG_WAITALL), 50);
    for (int i = 0; i < 50; i++) CHECK_EQ(got[i], pat((size_t)(300 + i)));
    close(cli); rt_host_close(srv); rt_host_close(lfd); rt_host_close(ffd);
}

static void edges_zero_negative_end_of_file_and_past_it(void) {
    int64_t lfd, srv, out = 99;
    int cli;
    int64_t ffd = make_file(100);
    char c[200];
    t_tcp_pair(&lfd, &cli, &srv, 0);
    rt_cur = 0;
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, 0, 0, &out), 0);      /* n == 0: nothing to do */
    CHECK_EQ(out, 0);
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, 0, -1, &out), 1);
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, -1, 10, &out), 1);
    out = 99;
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, 100, 10, &out), 0);   /* at end of file: 0 sent, which the caller treats as an error */
    CHECK_EQ(out, 0);
    out = 99;
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, 1000, 10, &out), 0);  /* past it */
    CHECK_EQ(out, 0);
    out = 99;
    CHECK_EQ(rt_tcp_sendfile(srv, ffd, 90, 500, &out), 0);   /* more than is left: what is left */
    CHECK_EQ(out, 10);
    CHECK_EQ(recv(cli, c, 10, MSG_WAITALL), 10);
    CHECK_EQ(rt_tcp_sendfile(srv, 9999, 0, 10, &out), 1);    /* a bad descriptor is an error value */
    close(cli); rt_host_close(srv); rt_host_close(lfd); rt_host_close(ffd);
}

/* A file bigger than the socket buffers, a reader that drains slowly: the send is short or the descriptor is full, and
   the riverflow waits for writability (rt_suspend_fd) and goes on from the count already sent. */
static void a_slow_reader_gets_every_byte_through_short_sends_and_waits(void) {
    enum { SIZE = 3 * 1024 * 1024 };
    int64_t lfd, srv, out;
    int64_t ffd = make_file(SIZE);
    int cli, sndbuf = 8192, shorts = 0, waits = 0;
    size_t sent = 0;
    reader_t rd = {0, SIZE, 0, NULL, 150};
    pthread_t th;
    unsigned char* buf = (unsigned char*)malloc(SIZE);
    CHECK(buf != NULL);
    t_tcp_pair(&lfd, &cli, &srv, 4096);
    setsockopt(rt_h_fd(srv), SOL_SOCKET, SO_SNDBUF, &sndbuf, sizeof sndbuf);
    rd.fd = cli; rd.buf = buf;
    CHECK_EQ(pthread_create(&th, NULL, reader_main, &rd), 0);
    rt_cur = 0;
    while (sent < SIZE) {
        int r = rt_tcp_sendfile(srv, ffd, (int64_t)sent, SIZE - (int64_t)sent, &out);
        if (r == 2) { waits++; continue; }                  /* suspended on a full socket, woken when writable */
        CHECK_EQ(r, 0);
        CHECK(out > 0);
        if ((size_t)out < SIZE - sent) shorts++;
        sent += (size_t)out;
    }
    shutdown(rt_h_fd(srv), SHUT_WR);
    pthread_join(th, NULL);
    CHECK_EQ(rd.got, SIZE);
    for (size_t i = 0; i < SIZE; i += 997) CHECK_EQ(buf[i], pat(i));
    CHECK(shorts + waits > 0);                              /* the slow path really ran */
    printf("note: %d short sends, %d waits\n", shorts, waits);
    free(buf);
    close(cli); rt_host_close(srv); rt_host_close(lfd); rt_host_close(ffd);
}

static void tcp_write_waits_on_a_full_socket_and_goes_on(void) {
    enum { SIZE = 2 * 1024 * 1024 };
    int64_t lfd, srv, out;
    int cli, sndbuf = 8192, waits = 0;
    size_t sent = 0;
    reader_t rd = {0, SIZE, 0, NULL, 150};
    pthread_t th;
    unsigned char* buf = (unsigned char*)malloc(SIZE);
    rt_bytes b = rt_bytes_new(SIZE);
    for (size_t i = 0; i < SIZE; i++) b.p[i] = pat(i);
    t_tcp_pair(&lfd, &cli, &srv, 4096);
    setsockopt(rt_h_fd(srv), SOL_SOCKET, SO_SNDBUF, &sndbuf, sizeof sndbuf);
    rd.fd = cli; rd.buf = buf;
    CHECK_EQ(pthread_create(&th, NULL, reader_main, &rd), 0);
    rt_cur = 0;
    while (sent < SIZE) {
        int r = rt_tcp_write(srv, b, (int64_t)sent, SIZE - (int64_t)sent, &out);
        if (r == 2) { waits++; continue; }
        CHECK_EQ(r, 0);
        sent += (size_t)out;
    }
    pthread_join(th, NULL);
    CHECK_EQ(rd.got, SIZE);
    CHECK_EQ(memcmp(buf, b.p, SIZE), 0);
    CHECK(waits > 0);
    rt_bytes_free(b);
    free(buf);
    close(cli); rt_host_close(srv); rt_host_close(lfd);
}

/* Lane 012 B1: a peer that closes mid-response is an error value on the next send, never SIGPIPE. */
static void a_peer_that_closes_gives_an_error_value_not_a_signal(void) {
    int64_t lfd, srv, out;
    int64_t ffd = make_file(1 << 20);
    int cli, n_ok = 0, r = 0, k;
    rt_bytes b = rt_bytes_new(4096);
    t_tcp_pair(&lfd, &cli, &srv, 0);
    rt_cur = 0;
    close(cli);                                          /* the peer goes away before the response */
    for (k = 0; k < 20000 && r != 1; k++) {
        r = rt_tcp_sendfile(srv, ffd, 0, 1 << 20, &out);
        if (r == 2) continue;
        if (r == 0) n_ok++;
    }
    CHECK_EQ(r, 1);                                      /* EPIPE or ECONNRESET: Err(IoError) for the program */
    CHECK_EQ(rt_tcp_write(srv, b, 0, 4096, &out), 1);    /* the plain write too */
    rt_bytes_free(b);
    rt_host_close(srv); rt_host_close(lfd); rt_host_close(ffd);
    (void)n_ok;
}

/* tcp_write uses MSG_NOSIGNAL: even with SIGPIPE at its default action it must return an error, not kill the process. */
static void tcp_write_to_a_closed_peer_survives_the_default_sigpipe(void) {
    pid_t pid;
    int st = 0;
    fflush(stdout);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int64_t lfd, srv, out;
        int cli, r = 0, k;
        rt_bytes b;
#ifdef T_OS_POSIX
        rt_os_ignore_broken_pipe();                      /* no per-call way to suppress the signal here: the process ignores it */
#else
        signal(SIGPIPE, SIG_DFL);
#endif
        b = rt_bytes_new(4096);
        t_tcp_pair(&lfd, &cli, &srv, 0);
        close(cli);
        for (k = 0; k < 20000 && r != 1; k++) r = rt_tcp_write(srv, b, 0, 4096, &out);
        _exit(r == 1 ? 0 : 3);
    }
    CHECK_EQ(waitpid(pid, &st, 0), pid);
    CHECK(WIFEXITED(st));
    CHECK_EQ(WEXITSTATUS(st), 0);
}

static void the_read_hint_waits_first_after_a_short_read_and_a_write(void) {
    int64_t lfd, srv, out = -1;
    int cli;
    rt_bytes b = rt_bytes_new(64);
    t_tcp_pair(&lfd, &cli, &srv, 0);
    rt_cur = 0;
    /* One checked index: gcc 16 at -O2 cannot otherwise bound rt_h_fd(srv) inside the hint table and fails the build on
       -Warray-bounds (seen in the lane 802 VM; clang does not warn). */
    int sfd = (int)rt_h_fd(srv);
    if (sfd < 0 || sfd >= rt_fd_cap_get()) { CHECK(0); return; }
    rt_fd_at(sfd)->short_fd = 0;                         /* clear hint so first read does not suspend */
    CHECK_EQ(send(cli, "hello", 5, 0), 5);
    t_readable(rt_h_fd(srv));
    CHECK_EQ(rt_tcp_read(srv, &b, 0, 64, &out), 0);      /* no hint: reads at once */
    CHECK_EQ(out, 5);
    CHECK_EQ(b.n, 64);
    CHECK_EQ(rt_fd_at(sfd)->short_fd, 1);                /* it was short: the socket is drained, so wait before the next */
    CHECK_EQ(send(cli, "x", 1, 0), 1);
    CHECK_EQ(rt_tcp_read(srv, &b, 0, 64, &out), 2);      /* the wait (data is there, so it returns at once) */
    CHECK_EQ(rt_fd_at(sfd)->short_fd, 0);                /* cleared: the retry reads */
    t_readable(rt_h_fd(srv));
    CHECK_EQ(rt_tcp_read(srv, &b, 0, 64, &out), 0);
    CHECK_EQ(out, 1);
    CHECK_EQ(rt_tcp_read(srv, &b, 0, 0, &out), 0);       /* n == 0 reads nothing */
    CHECK_EQ(out, 0);
    close(cli);
    rt_fd_at(sfd)->short_fd = 0;
    t_readable(rt_h_fd(srv));
    CHECK_EQ(rt_tcp_read(srv, &b, 0, 64, &out), 0);      /* a closed peer: 0 bytes */
    CHECK_EQ(out, 0);
    rt_bytes_free(b);
    rt_host_close(srv); rt_host_close(lfd);
}

int main(void) {
    t_init();
#ifdef RT_SF_FORCE_FALLBACK
    printf("note: built with RT_SF_FORCE_FALLBACK (pread + send)\n");
#endif
    RUN(init_process_ignores_sigpipe);
    RUN(a_small_send_arrives_whole);
    RUN(edges_zero_negative_end_of_file_and_past_it);
    RUN(a_slow_reader_gets_every_byte_through_short_sends_and_waits);
    RUN(tcp_write_waits_on_a_full_socket_and_goes_on);
    RUN(a_peer_that_closes_gives_an_error_value_not_a_signal);
    RUN(tcp_write_to_a_closed_peer_survives_the_default_sigpipe);
    RUN(the_read_hint_waits_first_after_a_short_read_and_a_write);
    T_DONE();
}
