#include "conform.h"

static void*
cf01_wake_thread(void* arg) {
    rt_os_ring* ring = (rt_os_ring*)arg;
    struct timespec ts = { 0, 15000000L }; /* 15 ms */
    nanosleep(&ts, NULL);
    CF_CHECK_EQ(rt_os_ring_wake(ring), RT_OS_OK);
    return NULL;
}

static void
cf01_ring_lifecycle_and_wake(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    pthread_t th;
    uint64_t t0, dt;
    int r;

    CF_CHECK(base_fds >= 0);
    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK(rt_os_backend_name(&ring) != NULL);

    /* Self wake: wakes blocking wait once and drains wake descriptor (kills M-15). */
    CF_CHECK_EQ(rt_os_ring_wake(&ring), RT_OS_OK);
    r = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
    CF_CHECK_EQ(r, 0);
    CF_CHECK_EQ(err, RT_OS_OK);

    /* Non-blocking wait sees 0 events; timed wait must actually sleep (wake pipe drained). */
    r = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
    CF_CHECK_EQ(r, 0);
    t0 = rt_os_monotonic_ns();
    r = rt_os_ring_wait(&ring, cqes, 8u, 25000000LL, &err); /* 25 ms */
    dt = rt_os_monotonic_ns() - t0;
    CF_CHECK_EQ(r, 0);
    CF_CHECK_EQ(err, RT_OS_OK);
    CF_CHECK(dt >= 15000000ULL); /* >= 15 ms proves wake pipe did not stay level-triggered */

    /* Cross-thread wake: wakes 5s wait well before expiry. */
    CF_CHECK_EQ(pthread_create(&th, NULL, cf01_wake_thread, &ring), 0);
    t0 = rt_os_monotonic_ns();
    r = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
    dt = rt_os_monotonic_ns() - t0;
    CF_CHECK_EQ(r, 0);
    CF_CHECK_EQ(err, RT_OS_OK);
    CF_CHECK(dt < 2000000000ULL);
    CF_CHECK_EQ(pthread_join(th, NULL), 0);

    cf_teardown_ring(&ring, base_fds);
}

static void
cf02_tcp_listen_connect_accept(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    uint32_t ip = 0u;
    rt_os_handle lst = RT_OS_INVALID_HANDLE;
    rt_os_handle cli = RT_OS_INVALID_HANDLE;
    rt_os_handle srv = RT_OS_INVALID_HANDLE;
    int64_t port = 0, pip1 = 0, pip2 = 0;
    rt_os_op op_acc, op_conn, op_r;
    uint8_t buf[16];
    int got_acc = 0, got_conn = 0;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* Invalid dotted-quad tests open 0 sockets. */
    CF_CHECK_EQ(rt_os_ip4_parse("999." "0.0.1", &ip), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_ip4_parse("127.0.0", &ip), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_ip4_parse(NULL, &ip), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_ip4_parse("", &ip), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(cf_count_open_fds(), base_fds + 2); /* only ring wake_pipe */

    CF_CHECK_EQ(rt_os_ip4_parse("127.0.0.1", &ip), RT_OS_OK);
    CF_CHECK_EQ(ip, rt_os_ip4_loopback());

    CF_CHECK_EQ(rt_os_tcp_listen(&ring, ip, 0u, 16u, &lst), RT_OS_OK);
    CF_CHECK(rt_os_handle_valid(lst) == 1);
    CF_CHECK_EQ(rt_os_tcp_local_port(lst, &port), RT_OS_OK);
    CF_CHECK(port > 0 && port <= 65535);

    CF_CHECK_EQ(rt_os_submit_accept(&ring, &op_acc, lst, RT_OS_DEADLINE_NONE, 201u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_connect(&ring, &op_conn, ip, (uint16_t)port, RT_OS_DEADLINE_NONE, 202u), RT_OS_OK);

    while (!got_acc || !got_conn) {
        int i, n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
        CF_CHECK(n >= 0);
        CF_CHECK_EQ(err, RT_OS_OK);
        for (i = 0; i < n; i++) {
            CF_CHECK_EQ(cqes[i].err_code, RT_OS_OK);
            CF_CHECK(cqes[i].result >= 0);
            if (cqes[i].user_data == 201u) {
                srv = (rt_os_handle)cqes[i].result;
                got_acc = 1;
            } else if (cqes[i].user_data == 202u) {
                cli = (rt_os_handle)cqes[i].result;
                got_conn = 1;
            }
        }
    }

    CF_CHECK(rt_os_handle_valid(srv) == 1);
    CF_CHECK(rt_os_handle_valid(cli) == 1);
    CF_CHECK_EQ(rt_os_tcp_peer_ip4(cli, &pip1), RT_OS_OK);
    CF_CHECK_EQ(pip1, 2130706433LL); /* 127.0.0.1 */
    CF_CHECK_EQ(rt_os_tcp_peer_ip4(srv, &pip2), RT_OS_OK);
    CF_CHECK_EQ(pip2, 2130706433LL);

    /* Accepted socket must be non-blocking (kills M-06): recv on quiet peer parks. */
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, buf, sizeof(buf), RT_OS_DEADLINE_NONE, 203u), RT_OS_OK);
    CF_CHECK_EQ(op_r.state, RT_OS_OP_ST_SUBMITTED);
    CF_CHECK_EQ(rt_os_op_cancel(&ring, &op_r), RT_OS_OK);
    {
        int n = rt_os_ring_wait(&ring, cqes, 8u, 1000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].user_data, 203u);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CANCELED);
    }

    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, lst), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf03_tcp_connect_failure_and_timeout(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    uint32_t ip = rt_os_ip4_loopback();
    rt_os_handle lst = RT_OS_INVALID_HANDLE;
    int64_t port = 0;
    rt_os_op op_conn, op_acc, op_r;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    rt_os_handle pr = RT_OS_INVALID_HANDLE, pw = RT_OS_INVALID_HANDLE;
    uint8_t buf[8];

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* Port 0 rejected immediately. */
    CF_CHECK_EQ(rt_os_submit_connect(&ring, &op_conn, ip, 0u, RT_OS_DEADLINE_NONE, 300u), RT_OS_ERR_INVALID);

    /* Unused loopback port -> RT_OS_ERR_CONNREFUSED (kills M-07). */
    CF_CHECK_EQ(rt_os_tcp_listen(&ring, ip, 0u, 1u, &lst), RT_OS_OK);
    CF_CHECK_EQ(rt_os_tcp_local_port(lst, &port), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, lst), RT_OS_OK);

    CF_CHECK_EQ(rt_os_submit_connect(&ring, &op_conn, ip, (uint16_t)port, RT_OS_DEADLINE_NONE, 301u), RT_OS_OK);
    {
        int n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].user_data, 301u);
        CF_CHECK_EQ(cqes[0].result, -1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CONNREFUSED);
        CF_CHECK_EQ(rt_os_err_cause(cqes[0].err_code), 0);
    }

    /* Deadline timeout on unaccepted listener & quiet pipe -> RT_OS_ERR_TIMED_OUT (cause 4), 0 leaked slots. */
    CF_CHECK_EQ(rt_os_tcp_listen(&ring, ip, 0u, 1u, &lst), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_accept(&ring, &op_acc, lst, rt_os_monotonic_ns() + 15000000ULL, 302u), RT_OS_OK);
    {
        int n = rt_os_ring_wait(&ring, cqes, 8u, 2000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].user_data, 302u);
        CF_CHECK_EQ(cqes[0].result, -1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_TIMED_OUT);
        CF_CHECK_EQ(rt_os_err_cause(cqes[0].err_code), 4);
    }
    CF_CHECK_EQ(rt_os_close(&ring, lst), RT_OS_OK);

    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pr, &pw), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf, sizeof(buf), rt_os_monotonic_ns() + 15000000ULL, 303u), RT_OS_OK);
    {
        int n = rt_os_ring_wait(&ring, cqes, 8u, 2000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].user_data, 303u);
        CF_CHECK_EQ(cqes[0].result, -1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_TIMED_OUT);
        CF_CHECK_EQ(rt_os_err_cause(cqes[0].err_code), 4);
    }
    CF_CHECK_EQ(rt_os_close(&ring, pr), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, pw), RT_OS_OK);

    cf_teardown_ring(&ring, base_fds);
}

static void
cf_make_tcp_pair(rt_os_ring* ring, rt_os_handle* cli_out, rt_os_handle* srv_out) {
    uint32_t ip = rt_os_ip4_loopback();
    rt_os_handle lst = RT_OS_INVALID_HANDLE;
    int64_t port = 0;
    rt_os_op op_acc, op_conn;
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    int got_acc = 0, got_conn = 0;

    CF_CHECK_EQ(rt_os_tcp_listen(ring, ip, 0u, 16u, &lst), RT_OS_OK);
    CF_CHECK_EQ(rt_os_tcp_local_port(lst, &port), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_accept(ring, &op_acc, lst, RT_OS_DEADLINE_NONE, 9001u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_connect(ring, &op_conn, ip, (uint16_t)port, RT_OS_DEADLINE_NONE, 9002u), RT_OS_OK);
    while (!got_acc || !got_conn) {
        int i, n = rt_os_ring_wait(ring, cqes, 4u, 5000000000LL, &err);
        CF_CHECK(n > 0);
        for (i = 0; i < n; i++) {
            CF_CHECK_EQ(cqes[i].err_code, RT_OS_OK);
            if (cqes[i].user_data == 9001u) { *srv_out = (rt_os_handle)cqes[i].result; got_acc = 1; }
            if (cqes[i].user_data == 9002u) { *cli_out = (rt_os_handle)cqes[i].result; got_conn = 1; }
        }
    }
    CF_CHECK_EQ(rt_os_close(ring, lst), RT_OS_OK);
}

static void
cf04_partial_recv_and_send(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle cli = RT_OS_INVALID_HANDLE, srv = RT_OS_INVALID_HANDLE;
    static const size_t sizes[4] = { 1u, 7u, 4096u, 65535u };
    size_t total = 1u + 7u + 4096u + 65535u;
    uint8_t* tx = (uint8_t*)malloc(total);
    uint8_t* rx = (uint8_t*)malloc(total);
    size_t sent_off = 0u, recv_off = 0u;
    size_t chunk_idx = 0u, chunk_done = 0u;
    rt_os_op op_s, op_r;
    int s_active = 0, r_active = 0;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    size_t i;

    CF_CHECK(tx != NULL && rx != NULL);
    for (i = 0u; i < total; i++) tx[i] = (uint8_t)((i * 131u + 17u) & 0xFFu);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    cf_make_tcp_pair(&ring, &cli, &srv);

    /* Zero-byte send/recv complete immediately. */
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, cli, tx, 0u, RT_OS_DEADLINE_NONE, 400u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, rx, 0u, RT_OS_DEADLINE_NONE, 401u), RT_OS_OK);
    {
        int got = 0;
        while (got < 2) {
            int k, n = rt_os_ring_wait(&ring, cqes, 8u, 1000000000LL, &err);
            CF_CHECK(n > 0);
            for (k = 0; k < n; k++) {
                CF_CHECK_EQ(cqes[k].err_code, RT_OS_OK);
                CF_CHECK_EQ(cqes[k].result, 0);
                got++;
            }
        }
    }

    while (recv_off < total) {
        if (!s_active && chunk_idx < 4u) {
            size_t rem = sizes[chunk_idx] - chunk_done;
            CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, cli, tx + sent_off, rem, RT_OS_DEADLINE_NONE, 410u), RT_OS_OK);
            s_active = 1;
        }
        if (!r_active && recv_off < total) {
            size_t want = (recv_off % 2u == 0u) ? 513u : 2999u;
            if (want > total - recv_off) want = total - recv_off;
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, rx + recv_off, want, RT_OS_DEADLINE_NONE, 411u), RT_OS_OK);
            r_active = 1;
        }
        {
            int k, n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
            CF_CHECK(n > 0);
            for (k = 0; k < n; k++) {
                CF_CHECK_EQ(cqes[k].err_code, RT_OS_OK);
                CF_CHECK(cqes[k].result > 0);
                if (cqes[k].user_data == 410u) {
                    size_t w = (size_t)cqes[k].result;
                    sent_off += w;
                    chunk_done += w;
                    if (chunk_done == sizes[chunk_idx]) {
                        chunk_idx++;
                        chunk_done = 0u;
                    }
                    s_active = 0;
                } else if (cqes[k].user_data == 411u) {
                    recv_off += (size_t)cqes[k].result;
                    r_active = 0;
                }
            }
        }
    }
    CF_CHECK_EQ(sent_off, total);
    CF_CHECK_EQ(memcmp(tx, rx, total), 0);

    free(tx);
    free(rx);
    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf05_peer_fin_with_unread_bytes(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle cli = RT_OS_INVALID_HANDLE, srv = RT_OS_INVALID_HANDLE;
    rt_os_handle pr = RT_OS_INVALID_HANDLE, pw = RT_OS_INVALID_HANDLE;
    uint8_t msg[64];
    uint8_t got[64];
    uint8_t buf[24];
    rt_os_op op_s, op_r;
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    size_t pos = 0u;
    int i;

    for (i = 0; i < 64; i++) msg[i] = (uint8_t)(0xA0u ^ (uint8_t)i);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* TCP: send 64B, shutdown SHUT_WR, close cli BEFORE reader submits recv (kills M-01). */
    cf_make_tcp_pair(&ring, &cli, &srv);
    {
        size_t sent = 0u;
        while (sent < 64u) {
            int n;
            CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, cli, msg + sent, 64u - sent, RT_OS_DEADLINE_NONE, 501u), RT_OS_OK);
            n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            sent += (size_t)cqes[0].result;
        }
    }
    CF_CHECK_EQ(rt_os_tcp_shutdown(&ring, cli, RT_OS_SHUT_WR), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);

    /* Give loopback a brief moment for FIN arrival if async. */
    {
        struct timespec ts = { 0, 5000000L };
        nanosleep(&ts, NULL);
    }

    while (pos < 64u) {
        int n;
        CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, buf, 24u, RT_OS_DEADLINE_NONE, 502u), RT_OS_OK);
        n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        CF_CHECK(cqes[0].result > 0);
        memcpy(got + pos, buf, (size_t)cqes[0].result);
        pos += (size_t)cqes[0].result;
    }
    CF_CHECK_EQ(memcmp(msg, got, 64u), 0);

    /* Next recv must observe 0-byte EOF with RT_OS_CQE_F_EOF. */
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, buf, 24u, RT_OS_DEADLINE_NONE, 503u), RT_OS_OK);
    {
        int n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        CF_CHECK_EQ(cqes[0].result, 0);
        CF_CHECK((cqes[0].flags & RT_OS_CQE_F_EOF) != 0u);
    }
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);

    /* Pipe: write 64B, close write end, read 24, 24, 16, 0(EOF). */
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pr, &pw), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, pw, msg, 64u, RT_OS_DEADLINE_NONE, 504u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 64);
    CF_CHECK_EQ(rt_os_close(&ring, pw), RT_OS_OK);

    pos = 0u;
    memset(got, 0, sizeof(got));
    while (pos < 64u) {
        int n;
        CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf, 24u, RT_OS_DEADLINE_NONE, 505u), RT_OS_OK);
        n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        CF_CHECK(cqes[0].result > 0);
        memcpy(got + pos, buf, (size_t)cqes[0].result);
        pos += (size_t)cqes[0].result;
    }
    CF_CHECK_EQ(memcmp(msg, got, 64u), 0);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf, 24u, RT_OS_DEADLINE_NONE, 506u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 0);
    CF_CHECK((cqes[0].flags & RT_OS_CQE_F_EOF) != 0u);
    CF_CHECK_EQ(rt_os_close(&ring, pr), RT_OS_OK);

    cf_teardown_ring(&ring, base_fds);
}

static void
cf06_peer_rst_and_broken_pipe(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle pr = RT_OS_INVALID_HANDLE, pw = RT_OS_INVALID_HANDLE;
    rt_os_handle cli = RT_OS_INVALID_HANDLE, srv = RT_OS_INVALID_HANDLE;
    rt_os_op op_s;
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    uint8_t data[64];
    int iter;

    memset(data, 0x5Au, sizeof(data));
    rt_os_ignore_broken_pipe();

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* Pipe write to closed read end -> RT_OS_ERR_CLOSED (cause 3), no SIGPIPE (kills M-09). */
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pr, &pw), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, pr), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, pw, data, sizeof(data), RT_OS_DEADLINE_NONE, 601u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, -1);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CLOSED);
    CF_CHECK_EQ(rt_os_err_cause(cqes[0].err_code), 3);
    CF_CHECK_EQ(rt_os_close(&ring, pw), RT_OS_OK);

    /* TCP peer closes with unread bytes -> RST -> send fails with RT_OS_ERR_CLOSED. */
    cf_make_tcp_pair(&ring, &cli, &srv);
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, srv, data, sizeof(data), RT_OS_DEADLINE_NONE, 602u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
    {
        struct timespec ts = { 0, 10000000L };
        nanosleep(&ts, NULL);
    }
    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);
    {
        int saw_closed = 0;
        for (iter = 0; iter < 50 && !saw_closed; iter++) {
            struct timespec ts = { 0, 2000000L };
            nanosleep(&ts, NULL);
            CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, srv, data, sizeof(data), RT_OS_DEADLINE_NONE, 603u), RT_OS_OK);
            CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err), 1);
            if (cqes[0].result < 0) {
                CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CLOSED);
                CF_CHECK_EQ(rt_os_err_cause(cqes[0].err_code), 3);
                saw_closed = 1;
            }
        }
        CF_CHECK(saw_closed == 1);
    }
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);

    cf_teardown_ring(&ring, base_fds);
}

static void
cf07_backpressure_and_write_recovery(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle cli = RT_OS_INVALID_HANDLE, srv = RT_OS_INVALID_HANDLE;
    uint8_t* wbuf = (uint8_t*)malloc(65536u);
    uint8_t rbuf[65536];
    rt_os_op op_s, op_r;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    size_t total_sent = 0u, total_recv = 0u;
    int parked = 0, s_done = 0;
    uint8_t tail_tx[128], tail_rx[128];
    size_t i;

    CF_CHECK(wbuf != NULL);
    for (i = 0u; i < 65536u; i++) wbuf[i] = (uint8_t)(i & 0xFFu);
    for (i = 0u; i < 128u; i++) tail_tx[i] = (uint8_t)(0x55u ^ i);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    cf_make_tcp_pair(&ring, &cli, &srv);

    /* Saturate TCP send buffer until submit_send parks in SUBMITTED (kills M-02). */
    for (i = 0u; i < 256u; i++) {
        CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, cli, wbuf, 65536u, RT_OS_DEADLINE_NONE, 701u), RT_OS_OK);
        if (op_s.state == RT_OS_OP_ST_SUBMITTED) {
            parked = 1;
            break;
        }
        {
            int n = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            CF_CHECK(cqes[0].result > 0);
            total_sent += (size_t)cqes[0].result;
        }
    }
    CF_CHECK(parked == 1);

    /* Drain from peer so parked send wakes and completes. */
    while (!s_done || total_recv < total_sent) {
        int r_parked = 0;
        if (total_recv < total_sent || !s_done) {
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, rbuf, sizeof(rbuf), RT_OS_DEADLINE_NONE, 702u), RT_OS_OK);
            r_parked = 1;
        }
        while (r_parked || !s_done) {
            int k, n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
            CF_CHECK(n > 0);
            for (k = 0; k < n; k++) {
                CF_CHECK_EQ(cqes[k].err_code, RT_OS_OK);
                if (cqes[k].user_data == 701u) {
                    CF_CHECK(cqes[k].result > 0);
                    total_sent += (size_t)cqes[k].result;
                    s_done = 1;
                } else if (cqes[k].user_data == 702u) {
                    CF_CHECK(cqes[k].result > 0);
                    total_recv += (size_t)cqes[k].result;
                    r_parked = 0;
                }
            }
            if (!r_parked && total_recv >= total_sent && s_done) break;
            if (!r_parked) break;
        }
    }

    /* Follow-up send + recv must also succeed cleanly. */
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_s, cli, tail_tx, sizeof(tail_tx), RT_OS_DEADLINE_NONE, 703u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, (int64_t)sizeof(tail_tx));

    {
        size_t got = 0u;
        while (got < sizeof(tail_rx)) {
            int n;
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, srv, tail_rx + got, sizeof(tail_rx) - got, RT_OS_DEADLINE_NONE, 704u), RT_OS_OK);
            n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            got += (size_t)cqes[0].result;
        }
        CF_CHECK_EQ(memcmp(tail_tx, tail_rx, sizeof(tail_tx)), 0);
    }

    free(wbuf);
    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf08_full_duplex_concurrent_recv_and_send(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle cli = RT_OS_INVALID_HANDLE, srv = RT_OS_INVALID_HANDLE;
    uint8_t* wbuf = (uint8_t*)malloc(65536u);
    uint8_t rbuf[65536];
    uint8_t cli_rx[37];
    uint8_t srv_tx[37];
    rt_os_op op_cli_r, op_cli_w, op_srv_r, op_srv_w;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    int cli_w_parked = 0, cli_w_done = 0, cli_r_done = 0;
    size_t cli_sent = 0u, srv_recvd = 0u, cli_recvd = 0u, i;

    CF_CHECK(wbuf != NULL);
    memset(wbuf, 0x3Cu, 65536u);
    for (i = 0u; i < 37u; i++) srv_tx[i] = (uint8_t)(0x80u + i);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    cf_make_tcp_pair(&ring, &cli, &srv);

    /* Park submit_recv on cli (srv has not written yet). */
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_cli_r, cli, cli_rx, sizeof(cli_rx), RT_OS_DEADLINE_NONE, 801u), RT_OS_OK);
    CF_CHECK_EQ(op_cli_r.state, RT_OS_OP_ST_SUBMITTED);

    /* Saturate cli send buffer while cli's submit_recv remains parked on the SAME slot. */
    for (i = 0u; i < 256u; i++) {
        CF_CHECK_EQ(rt_os_submit_send(&ring, &op_cli_w, cli, wbuf, 65536u, RT_OS_DEADLINE_NONE, 802u), RT_OS_OK);
        if (op_cli_w.state == RT_OS_OP_ST_SUBMITTED) {
            cli_w_parked = 1;
            break;
        }
        {
            int n = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            cli_sent += (size_t)cqes[0].result;
        }
    }
    CF_CHECK(cli_w_parked == 1);
    CF_CHECK_EQ(op_cli_r.state, RT_OS_OP_ST_SUBMITTED);

    /* srv sends 37 bytes to cli AND drains cli's send buffer. */
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_srv_w, srv, srv_tx, sizeof(srv_tx), RT_OS_DEADLINE_NONE, 803u), RT_OS_OK);
    {
        int srv_r_active = 0, srv_w_done = 0;
        while (!cli_w_done || !cli_r_done || !srv_w_done || srv_recvd < cli_sent) {
            int k, n;
            if (!srv_r_active && (srv_recvd < cli_sent || !cli_w_done)) {
                CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_srv_r, srv, rbuf, sizeof(rbuf), RT_OS_DEADLINE_NONE, 804u), RT_OS_OK);
                srv_r_active = 1;
            }
            n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
            CF_CHECK(n > 0);
            for (k = 0; k < n; k++) {
                CF_CHECK_EQ(cqes[k].err_code, RT_OS_OK);
                if (cqes[k].user_data == 801u) {
                    cli_recvd += (size_t)cqes[k].result;
                    if (cli_recvd == sizeof(cli_rx)) {
                        cli_r_done = 1;
                    } else {
                        CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_cli_r, cli, cli_rx + cli_recvd, sizeof(cli_rx) - cli_recvd, RT_OS_DEADLINE_NONE, 801u), RT_OS_OK);
                    }
                } else if (cqes[k].user_data == 802u) {
                    cli_sent += (size_t)cqes[k].result;
                    cli_w_done = 1;
                } else if (cqes[k].user_data == 803u) {
                    srv_w_done = 1;
                } else if (cqes[k].user_data == 804u) {
                    srv_recvd += (size_t)cqes[k].result;
                    srv_r_active = 0;
                }
            }
        }
        if (srv_r_active) {
            int n;
            CF_CHECK_EQ(rt_os_op_cancel(&ring, &op_srv_r), RT_OS_OK);
            n = rt_os_ring_wait(&ring, cqes, 8u, 1000000000LL, &err);
            CF_CHECK_EQ(n, 1);
        }
    }
    CF_CHECK_EQ(memcmp(cli_rx, srv_tx, sizeof(srv_tx)), 0);

    free(wbuf);
    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf09_close_while_registered_and_fd_reuse(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle ar = RT_OS_INVALID_HANDLE, aw = RT_OS_INVALID_HANDLE;
    rt_os_handle br = RT_OS_INVALID_HANDLE, bw = RT_OS_INVALID_HANDLE;
    rt_os_handle cr = RT_OS_INVALID_HANDLE, cw = RT_OS_INVALID_HANDLE;
    rt_os_op op_ar, op_br, op_cr, op_w;
    uint8_t buf_a[8], buf_b[8], buf_c[8];
    uint8_t msg[4] = { 'p', 'i', 'n', 'g' };
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    int got_cancel = 0, n;
    uint64_t t0, dt;

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &ar, &aw), RT_OS_OK);
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &br, &bw), RT_OS_OK);

    /* Register both ar and br in pollfd array. */
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_ar, ar, buf_a, sizeof(buf_a), RT_OS_DEADLINE_NONE, 901u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_br, br, buf_b, sizeof(buf_b), RT_OS_DEADLINE_NONE, 902u), RT_OS_OK);
    CF_CHECK_EQ(op_ar.state, RT_OS_OP_ST_SUBMITTED);
    CF_CHECK_EQ(op_br.state, RT_OS_OP_ST_SUBMITTED);

    /* Make ar readable, then close ar WITHOUT reading it (kills M-03). */
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_w, aw, msg, sizeof(msg), RT_OS_DEADLINE_NONE, 903u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, ar), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, aw), RT_OS_OK);

    /* Open pipe C (reuses A's OS fd on Unix). */
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &cr, &cw), RT_OS_OK);

    /* Drain cancel + send CQEs. */
    while (!got_cancel) {
        int i;
        n = rt_os_ring_wait(&ring, cqes, 8u, 1000000000LL, &err);
        CF_CHECK(n > 0);
        for (i = 0; i < n; i++) {
            if (cqes[i].user_data == 901u) {
                CF_CHECK_EQ(cqes[i].err_code, RT_OS_ERR_CANCELED);
                got_cancel = 1;
            }
        }
    }

    /* Wait 20 ms while br is parked and cr is idle: zero spurious wakeups or EBADF/POLLNVAL spin. */
    t0 = rt_os_monotonic_ns();
    n = rt_os_ring_wait(&ring, cqes, 8u, 20000000LL, &err);
    dt = rt_os_monotonic_ns() - t0;
    CF_CHECK_EQ(n, 0);
    CF_CHECK_EQ(err, RT_OS_OK);
    CF_CHECK(dt >= 12000000ULL);

    /* C operates cleanly. */
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_cr, cr, buf_c, sizeof(buf_c), RT_OS_DEADLINE_NONE, 904u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_w, cw, msg, sizeof(msg), RT_OS_DEADLINE_NONE, 905u), RT_OS_OK);
    {
        int got_c = 0, got_w = 0;
        while (!got_c || !got_w) {
            int i;
            n = rt_os_ring_wait(&ring, cqes, 8u, 1000000000LL, &err);
            CF_CHECK(n > 0);
            for (i = 0; i < n; i++) {
                CF_CHECK_EQ(cqes[i].err_code, RT_OS_OK);
                if (cqes[i].user_data == 904u) { CF_CHECK_EQ(cqes[i].result, 4); got_c = 1; }
                if (cqes[i].user_data == 905u) { CF_CHECK_EQ(cqes[i].result, 4); got_w = 1; }
            }
        }
    }
    CF_CHECK_EQ(memcmp(buf_c, msg, 4u), 0);

    CF_CHECK_EQ(rt_os_close(&ring, br), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, bw), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, cr), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, cw), RT_OS_OK);
    n = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].user_data, 902u);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CANCELED);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf10_close_while_op_submitted(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle pr = RT_OS_INVALID_HANDLE, pw = RT_OS_INVALID_HANDLE;
    rt_os_op op_r;
    uint8_t buf[64];
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    int n;

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pr, &pw), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf, sizeof(buf), RT_OS_DEADLINE_NONE, 1001u), RT_OS_OK);
    CF_CHECK_EQ(op_r.state, RT_OS_OP_ST_SUBMITTED);

    CF_CHECK_EQ(rt_os_close(&ring, pr), RT_OS_OK);
    CF_CHECK_EQ(rt_os_handle_valid(pr), 0);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf, sizeof(buf), RT_OS_DEADLINE_NONE, 1002u), RT_OS_ERR_STALE);

    n = rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].user_data, 1001u);
    CF_CHECK_EQ(cqes[0].result, -1);
    CF_CHECK(cqes[0].err_code == RT_OS_ERR_CANCELED || cqes[0].err_code == RT_OS_ERR_CLOSED);

    CF_CHECK_EQ(rt_os_close(&ring, pw), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf11_stale_handle_and_high_fd_scaling(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle h0r = RT_OS_INVALID_HANDLE, h0w = RT_OS_INVALID_HANDLE;
    rt_os_handle h1r = RT_OS_INVALID_HANDLE, h1w = RT_OS_INVALID_HANDLE;
    rt_os_op op;
    uint8_t buf[16];
    int64_t tmp64 = 0;
    struct rlimit rl;

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* Part A: stale generation check across all handle-accepting APIs (kills M-04). */
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &h0r, &h0w), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, h0r), RT_OS_OK);
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &h1r, &h1w), RT_OS_OK);

    CF_CHECK_EQ(rt_os_handle_valid(h0r), 0);
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op, h0r, buf, sizeof(buf), RT_OS_DEADLINE_NONE, 1u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op, h0r, buf, sizeof(buf), RT_OS_DEADLINE_NONE, 2u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_accept(&ring, &op, h0r, RT_OS_DEADLINE_NONE, 3u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_pread(&ring, &op, h0r, buf, sizeof(buf), 0, 4u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, h0r, buf, sizeof(buf), 0, 5u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_fsync(&ring, &op, h0r, 6u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_file_size(h0r, &tmp64), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_file_truncate(h0r, 0), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_tcp_peer_ip4(h0r, &tmp64), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_tcp_local_port(h0r, &tmp64), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_sendfile(&ring, &op, h0r, h1r, 0, 8u, RT_OS_DEADLINE_NONE, 7u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_submit_sendfile(&ring, &op, h1r, h0r, 0, 8u, RT_OS_DEADLINE_NONE, 8u), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_tcp_shutdown(&ring, h0r, RT_OS_SHUT_RDWR), RT_OS_ERR_STALE);
    CF_CHECK_EQ(rt_os_close(&ring, h0r), RT_OS_ERR_STALE);

    CF_CHECK_EQ(rt_os_close(&ring, h0w), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, h1r), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, h1w), RT_OS_OK);

    /* Part B: > 16,384 handle scaling (8,500 pipe pairs = 17,000 handles). */
    CF_CHECK_EQ(getrlimit(RLIMIT_NOFILE, &rl), 0);
    if (rl.rlim_cur < 20000u && (rl.rlim_max == RLIM_INFINITY || rl.rlim_max >= 20000u)) {
        rl.rlim_cur = 20000u;
        (void)setrlimit(RLIMIT_NOFILE, &rl);
        (void)getrlimit(RLIMIT_NOFILE, &rl);
    }
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur < 20000u) {
        cf_teardown_ring(&ring, base_fds);
        CF_SKIP("CF-11 high-fd scaling skipped: RLIMIT_NOFILE=%llu < 20000", (unsigned long long)rl.rlim_cur);
    }
    {
        enum { N_PAIRS = 8500 };
        rt_os_handle* rs = (rt_os_handle*)malloc((size_t)N_PAIRS * sizeof(rt_os_handle));
        rt_os_handle* ws = (rt_os_handle*)malloc((size_t)N_PAIRS * sizeof(rt_os_handle));
        rt_os_op op_r, op_w;
        uint8_t msg[2] = { 'o', 'k' }, rx[2] = { 0, 0 };
        rt_os_cqe cqes[4];
        rt_os_err err = RT_OS_OK;
        int i, got = 0;
        CF_CHECK(rs != NULL && ws != NULL);
        for (i = 0; i < N_PAIRS; i++) {
            CF_CHECK_EQ(rt_os_pipe_pair(&ring, &rs[i], &ws[i]), RT_OS_OK);
        }
        CF_CHECK_EQ(rt_os_slots.open_count, (uint32_t)(N_PAIRS * 2));
        CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, rs[N_PAIRS - 1], rx, 2u, RT_OS_DEADLINE_NONE, 1101u), RT_OS_OK);
        CF_CHECK_EQ(rt_os_submit_send(&ring, &op_w, ws[N_PAIRS - 1], msg, 2u, RT_OS_DEADLINE_NONE, 1102u), RT_OS_OK);
        while (got < 2) {
            int k, n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
            CF_CHECK(n > 0);
            for (k = 0; k < n; k++) {
                CF_CHECK_EQ(cqes[k].err_code, RT_OS_OK);
                CF_CHECK_EQ(cqes[k].result, 2);
                got++;
            }
        }
        CF_CHECK_EQ(memcmp(rx, msg, 2u), 0);
        for (i = 0; i < N_PAIRS; i++) {
            CF_CHECK_EQ(rt_os_close(&ring, rs[i]), RT_OS_OK);
            CF_CHECK_EQ(rt_os_close(&ring, ws[i]), RT_OS_OK);
        }
        free(rs);
        free(ws);
    }

    cf_teardown_ring(&ring, base_fds);
}

static void
cf12_cancel_before_readiness_uaf_pin(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_handle pr = RT_OS_INVALID_HANDLE, pw = RT_OS_INVALID_HANDLE;
    rt_os_op op_r, op_w;
    uint8_t* buf1 = (uint8_t*)malloc(128u);
    uint8_t* buf2 = (uint8_t*)malloc(128u);
    uint8_t tx[128];
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    int i, n;

    CF_CHECK(buf1 != NULL && buf2 != NULL);
    for (i = 0; i < 128; i++) tx[i] = (uint8_t)(i ^ 0x42u);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pr, &pw), RT_OS_OK);

    /* Submit recv into buf1, cancel, reap RT_OS_ERR_CANCELED, free(buf1) immediately. */
    CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf1, 128u, RT_OS_DEADLINE_NONE, 1201u), RT_OS_OK);
    CF_CHECK_EQ(op_r.state, RT_OS_OP_ST_SUBMITTED);
    CF_CHECK_EQ(rt_os_op_cancel(&ring, &op_r), RT_OS_OK);
    n = rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].user_data, 1201u);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CANCELED);
    free(buf1);

    /* Write 128 bytes AFTER buf1 was freed -> zero ASan fault; fresh recv reads all 128B intact. */
    CF_CHECK_EQ(rt_os_submit_send(&ring, &op_w, pw, tx, 128u, RT_OS_DEADLINE_NONE, 1202u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 128);

    {
        size_t got = 0u;
        while (got < 128u) {
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf2 + got, 128u - got, RT_OS_DEADLINE_NONE, 1203u), RT_OS_OK);
            n = rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            got += (size_t)cqes[0].result;
        }
    }
    CF_CHECK_EQ(memcmp(tx, buf2, 128u), 0);
    free(buf2);

    CF_CHECK_EQ(rt_os_close(&ring, pr), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, pw), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
}

typedef struct cf13_race_ctx {
    int             wfd;
    pthread_mutex_t mu;
    pthread_cond_t  cv;
    int             go;
    int             stop;
    uint8_t         payload[64];
} cf13_race_ctx;

static void*
cf13_writer_thread(void* arg) {
    cf13_race_ctx* ctx = (cf13_race_ctx*)arg;
    for (;;) {
        size_t done = 0u;
        pthread_mutex_lock(&ctx->mu);
        while (!ctx->go && !ctx->stop) pthread_cond_wait(&ctx->cv, &ctx->mu);
        if (ctx->stop) {
            pthread_mutex_unlock(&ctx->mu);
            break;
        }
        ctx->go = 0;
        pthread_mutex_unlock(&ctx->mu);
        while (done < 64u) {
            ssize_t w = write(ctx->wfd, ctx->payload + done, 64u - done);
            if (w > 0) done += (size_t)w;
            else if (w < 0 && errno != EINTR && errno != EAGAIN) break;
        }
    }
    return NULL;
}

static void
cf13_cancel_racing_readiness(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    int fds[2];
    rt_os_handle pr = RT_OS_INVALID_HANDLE;
    cf13_race_ctx ctx;
    pthread_t th;
    int iter;
    uint8_t expected[64];

    for (iter = 0; iter < 64; iter++) expected[iter] = (uint8_t)(0x30u + iter);
    CF_CHECK_EQ(pipe(fds), 0);
    (void)fcntl(fds[0], F_SETFL, fcntl(fds[0], F_GETFL, 0) | O_NONBLOCK);
    (void)fcntl(fds[0], F_SETFD, FD_CLOEXEC);
    (void)fcntl(fds[1], F_SETFD, FD_CLOEXEC);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_slot_alloc(ring.slots, (intptr_t)fds[0], RT_OS_HFLAG_IS_PIPE | RT_OS_HFLAG_NONBLOCK | RT_OS_HFLAG_READ_ONLY, &pr), RT_OS_OK);

    memset(&ctx, 0, sizeof(ctx));
    ctx.wfd = fds[1];
    memcpy(ctx.payload, expected, 64u);
    CF_CHECK_EQ(pthread_mutex_init(&ctx.mu, NULL), 0);
    CF_CHECK_EQ(pthread_cond_init(&ctx.cv, NULL), 0);
    CF_CHECK_EQ(pthread_create(&th, NULL, cf13_writer_thread, &ctx), 0);

    for (iter = 0; iter < 200; iter++) {
        uint8_t* buf = (uint8_t*)malloc(64u);
        uint8_t verify[64];
        size_t got = 0u;
        rt_os_op op_r;
        rt_os_cqe cqes[4];
        rt_os_err err = RT_OS_OK;
        int n;

        CF_CHECK(buf != NULL);
        pthread_mutex_lock(&ctx.mu);
        ctx.go = 1;
        pthread_cond_signal(&ctx.cv);
        pthread_mutex_unlock(&ctx.mu);

        CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, pr, buf, 64u, RT_OS_DEADLINE_NONE, (uint64_t)(1300 + iter)), RT_OS_OK);
        CF_CHECK_EQ(rt_os_op_cancel(&ring, &op_r), RT_OS_OK);

        n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(cqes[0].user_data, (uint64_t)(1300 + iter));
        if (cqes[0].err_code == RT_OS_OK) {
            CF_CHECK(cqes[0].result > 0 && cqes[0].result <= 64);
            got = (size_t)cqes[0].result;
            memcpy(verify, buf, got);
        } else {
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CANCELED);
        }
        free(buf);

        /* Zero double-CQEs allowed. */
        CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 0, &err), 0);

        /* Drain any remaining bytes from this iteration's 64-byte write. */
        while (got < 64u) {
            rt_os_op op_d;
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_d, pr, verify + got, 64u - got, RT_OS_DEADLINE_NONE, 13999u), RT_OS_OK);
            n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            got += (size_t)cqes[0].result;
        }
        CF_CHECK_EQ(memcmp(verify, expected, 64u), 0);
    }

    pthread_mutex_lock(&ctx.mu);
    ctx.stop = 1;
    pthread_cond_signal(&ctx.cv);
    pthread_mutex_unlock(&ctx.mu);
    CF_CHECK_EQ(pthread_join(th, NULL), 0);
    pthread_cond_destroy(&ctx.cv);
    pthread_mutex_destroy(&ctx.mu);

    CF_CHECK_EQ(rt_os_close(&ring, pr), RT_OS_OK);
    CF_CHECK_EQ(close(fds[1]), 0);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf14_timer_expiry_vs_cancel(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_op t1, t2, t3, t4;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    uint64_t t0;
    int n;

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    t0 = rt_os_monotonic_ns();

    /* Timer expiry >= 2 ms. */
    CF_CHECK_EQ(rt_os_timer_submit(&ring, &t1, t0 + 2000000ULL, 1401u), RT_OS_OK);
    n = rt_os_ring_wait(&ring, cqes, 8u, 2000000000LL, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].user_data, 1401u);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
    CF_CHECK(rt_os_monotonic_ns() >= t0 + 2000000ULL);

    /* Cancelled 10s timer completes immediately and is removed from heap (kills M-14). */
    CF_CHECK_EQ(rt_os_timer_submit(&ring, &t2, rt_os_monotonic_ns() + 10000000000ULL, 1402u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_timer_cancel(&ring, &t2), RT_OS_OK);
    n = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].user_data, 1402u);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CANCELED);

    /* Cancelled short 3ms timer must never emit a second CQE after its deadline passes. */
    CF_CHECK_EQ(rt_os_timer_submit(&ring, &t3, rt_os_monotonic_ns() + 3000000ULL, 1403u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_timer_cancel(&ring, &t3), RT_OS_OK);
    n = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].err_code, RT_OS_ERR_CANCELED);
    {
        struct timespec ts = { 0, 10000000L }; /* 10 ms */
        nanosleep(&ts, NULL);
    }
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 8u, 0, &err), 0);

    /* Expired-and-cancelled race emits exactly 1 CQE. */
    CF_CHECK_EQ(rt_os_timer_submit(&ring, &t4, rt_os_monotonic_ns() + 1000000ULL, 1404u), RT_OS_OK);
    {
        struct timespec ts = { 0, 5000000L };
        nanosleep(&ts, NULL);
    }
    CF_CHECK_EQ(rt_os_timer_cancel(&ring, &t4), RT_OS_OK);
    n = rt_os_ring_wait(&ring, cqes, 8u, 0, &err);
    CF_CHECK_EQ(n, 1);
    CF_CHECK_EQ(cqes[0].user_data, 1404u);
    CF_CHECK(cqes[0].err_code == RT_OS_OK || cqes[0].err_code == RT_OS_ERR_CANCELED);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 8u, 0, &err), 0);

    cf_teardown_ring(&ring, base_fds);
}

static volatile sig_atomic_t cf15_sig_count = 0;

static void
cf15_usr1_handler(int sig) {
    (void)sig;
    cf15_sig_count++;
}

typedef struct cf15_sig_ctx {
    pthread_t target;
} cf15_sig_ctx;

static void*
cf15_sig_thread(void* arg) {
    cf15_sig_ctx* ctx = (cf15_sig_ctx*)arg;
    struct timespec ts = { 0, 20000000L }; /* 20 ms */
    nanosleep(&ts, NULL);
    (void)pthread_kill(ctx->target, SIGUSR1);
    return NULL;
}

static void
cf15_eintr_signal_during_wait(void) {
    int base_fds = cf_count_open_fds();
    rt_os_ring ring;
    rt_os_op t1;
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    cf15_sig_ctx sctx;
    pthread_t th;
    struct sigaction old_sa;
    int r, got_timer = 0;

    cf15_sig_count = 0;
    CF_CHECK_EQ(sigaction(SIGUSR1, NULL, &old_sa), 0);
    rt_os_on_usr1(cf15_usr1_handler);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_timer_submit(&ring, &t1, rt_os_monotonic_ns() + 80000000ULL, 1501u), RT_OS_OK);

    sctx.target = pthread_self();
    CF_CHECK_EQ(pthread_create(&th, NULL, cf15_sig_thread, &sctx), 0);

    r = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
    CF_CHECK(r == -1 ? (err == RT_OS_ERR_INTR) : (r >= 0));
    if (r == 1) {
        CF_CHECK_EQ(cqes[0].user_data, 1501u);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        got_timer = 1;
    }
    CF_CHECK_EQ(pthread_join(th, NULL), 0);
    CF_CHECK(cf15_sig_count >= 1);

    /* Queued timer CQE must still arrive cleanly without corrupted timeout. */
    if (!got_timer) {
        r = rt_os_ring_wait(&ring, cqes, 4u, 2000000000LL, &err);
        CF_CHECK_EQ(r, 1);
        CF_CHECK_EQ(cqes[0].user_data, 1501u);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
    }

    (void)sigaction(SIGUSR1, &old_sa, NULL);
    cf_teardown_ring(&ring, base_fds);
}

static void
cf16_sendfile_offset_and_backpressure(void) {
    int base_fds = cf_count_open_fds();
    char dir[128], path[256];
    rt_os_ring ring;
    rt_os_handle fh = RT_OS_INVALID_HANDLE, cli = RT_OS_INVALID_HANDLE, srv = RT_OS_INVALID_HANDLE;
    enum { OFF = 137, PAYLOAD = 200000, TOTAL = OFF + PAYLOAD };
    uint8_t* fdata = (uint8_t*)malloc(TOTAL);
    uint8_t* rdata = (uint8_t*)malloc(PAYLOAD);
    uint8_t rbuf[16384];
    rt_os_op op_w, op_sf, op_r;
    rt_os_cqe cqes[8];
    rt_os_err err = RT_OS_OK;
    size_t sent = 0u, recvd = 0u, i;
    int sf_active = 0, r_active = 0;

    CF_CHECK(fdata != NULL && rdata != NULL);
    for (i = 0u; i < (size_t)TOTAL; i++) fdata[i] = (uint8_t)((i * 73u + 19u) & 0xFFu);

    cf_mk_tmpdir(dir, sizeof(dir), "cf16");
    CF_CHECK(snprintf(path, sizeof(path), "%s/blob.bin", dir) > 0);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_WRITE_TRUNC, &fh), RT_OS_OK);
    {
        size_t wdone = 0u;
        while (wdone < (size_t)TOTAL) {
            int n;
            CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op_w, fh, fdata + wdone, (size_t)TOTAL - wdone, (int64_t)wdone, 1600u), RT_OS_OK);
            n = rt_os_ring_wait(&ring, cqes, 4u, 5000000000LL, &err);
            CF_CHECK_EQ(n, 1);
            CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
            wdone += (size_t)cqes[0].result;
        }
    }
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_READ, &fh), RT_OS_OK);
    cf_make_tcp_pair(&ring, &cli, &srv);

    /* Invalid negative offset and 0-byte edge cases. */
    CF_CHECK_EQ(rt_os_submit_sendfile(&ring, &op_sf, srv, fh, -1, 100u, RT_OS_DEADLINE_NONE, 1601u), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_submit_sendfile(&ring, &op_sf, srv, fh, OFF, 0u, RT_OS_DEADLINE_NONE, 1602u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 0);

    /* Transfer 200,000 bytes from offset 137 concurrently with receiver draining (kills M-08). */
    while (recvd < (size_t)PAYLOAD) {
        int k, n;
        if (!sf_active && sent < (size_t)PAYLOAD) {
            CF_CHECK_EQ(rt_os_submit_sendfile(&ring, &op_sf, srv, fh, (int64_t)(OFF + sent), (size_t)PAYLOAD - sent, RT_OS_DEADLINE_NONE, 1610u), RT_OS_OK);
            sf_active = 1;
        }
        if (!r_active) {
            size_t want = sizeof(rbuf);
            if (want > (size_t)PAYLOAD - recvd) want = (size_t)PAYLOAD - recvd;
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &op_r, cli, rbuf, want, RT_OS_DEADLINE_NONE, 1611u), RT_OS_OK);
            r_active = 1;
        }
        n = rt_os_ring_wait(&ring, cqes, 8u, 5000000000LL, &err);
        CF_CHECK(n > 0);
        for (k = 0; k < n; k++) {
            CF_CHECK_EQ(cqes[k].err_code, RT_OS_OK);
            if (cqes[k].user_data == 1610u) {
                CF_CHECK(cqes[k].result > 0);
                sent += (size_t)cqes[k].result;
                sf_active = 0;
            } else if (cqes[k].user_data == 1611u) {
                size_t got = (size_t)cqes[k].result;
                CF_CHECK(got > 0 && recvd + got <= (size_t)PAYLOAD);
                memcpy(rdata + recvd, rbuf, got);
                recvd += got;
                r_active = 0;
            }
        }
    }
    CF_CHECK_EQ(sent, (size_t)PAYLOAD);
    CF_CHECK_EQ(cf_ref_crc32c_update(0u, rdata, PAYLOAD), cf_ref_crc32c_update(0u, fdata + OFF, PAYLOAD));
    CF_CHECK_EQ(memcmp(rdata, fdata + OFF, PAYLOAD), 0);

    free(fdata);
    free(rdata);
    CF_CHECK_EQ(rt_os_close(&ring, cli), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, srv), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
    cf_rm_rf(dir);
}

static void
cf17_file_modes_pread_pwrite_size_truncate(void) {
    int base_fds = cf_count_open_fds();
    char dir[128], path[256];
    rt_os_ring ring;
    rt_os_handle fh = RT_OS_INVALID_HANDLE;
    rt_os_op op;
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    int64_t sz = -1;
    uint8_t buf[32];

    cf_mk_tmpdir(dir, sizeof(dir), "cf17");
    CF_CHECK(snprintf(path, sizeof(path), "%s/f.txt", dir) > 0);
    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* NULL / "" paths rejected with RT_OS_ERR_INVALID (per SPEC 4.3). */
    CF_CHECK_EQ(rt_os_file_open(&ring, NULL, RT_OS_OPEN_READ, &fh), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_file_open(&ring, "", RT_OS_OPEN_READ, &fh), RT_OS_ERR_INVALID);

    /* OPEN_CREATE + atomic append. */
    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_CREATE, &fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)"hello", 5u, RT_OS_OFFSET_APPEND, 1701u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 5);
    CF_CHECK_EQ(rt_os_file_size(fh, &sz), RT_OS_OK);
    CF_CHECK_EQ(sz, 5);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    /* OPEN_APPEND appends without overwriting byte 0 (kills M-10). */
    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_APPEND, &fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)" world", 6u, RT_OS_OFFSET_APPEND, 1702u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 6);
    CF_CHECK_EQ(rt_os_file_size(fh, &sz), RT_OS_OK);
    CF_CHECK_EQ(sz, 11);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    /* OPEN_READ rejects 0-byte and N-byte pwrite and truncate with RT_OS_ERR_DENIED (kills M-10). */
    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_READ, &fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)"", 0u, 0, 1703u), RT_OS_ERR_DENIED);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)"x", 1u, 0, 1704u), RT_OS_ERR_DENIED);
    CF_CHECK_EQ(rt_os_file_truncate(fh, 2), RT_OS_ERR_DENIED);
    CF_CHECK_EQ(rt_os_submit_pread(&ring, &op, fh, buf, 11u, 0, 1705u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 11);
    CF_CHECK_EQ(memcmp(buf, "hello world", 11u), 0);
    CF_CHECK_EQ(rt_os_submit_pread(&ring, &op, fh, buf, 5u, 6, 1706u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 5);
    CF_CHECK_EQ(memcmp(buf, "world", 5u), 0);
    CF_CHECK_EQ(rt_os_submit_pread(&ring, &op, fh, buf, 5u, -1, 1707u), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    /* OPEN_WRITE_TRUNC + positional pwrite + truncate + invalid negative offset. */
    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_WRITE_TRUNC, &fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)"abcdef", 6u, 0, 1708u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)"XY", 2u, 2, 1709u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(rt_os_submit_pwrite(&ring, &op, fh, (const uint8_t*)"Z", 1u, -2, 1710u), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_file_truncate(fh, -1), RT_OS_ERR_INVALID);
    CF_CHECK_EQ(rt_os_file_truncate(fh, 4), RT_OS_OK);
    CF_CHECK_EQ(rt_os_file_size(fh, &sz), RT_OS_OK);
    CF_CHECK_EQ(sz, 4);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    CF_CHECK_EQ(rt_os_file_open(&ring, path, RT_OS_OPEN_READ, &fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_pread(&ring, &op, fh, buf, 8u, 0, 1711u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 4);
    CF_CHECK_EQ(memcmp(buf, "abXY", 4u), 0);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    cf_teardown_ring(&ring, base_fds);
    cf_rm_rf(dir);
}

static void
cf18_fsync_dirsync_rename_replace(void) {
    int base_fds = cf_count_open_fds();
    char dir[128], d1[256], d2[256], p1[300], p2[300], ptmp[320];
    rt_os_ring ring;
    rt_os_handle fh = RT_OS_INVALID_HANDLE;
    rt_os_op op;
    rt_os_cqe cqes[4];
    rt_os_err err = RT_OS_OK;
    struct stat st;
    uint8_t rbuf[32];

    cf_mk_tmpdir(dir, sizeof(dir), "cf18");
    CF_CHECK(snprintf(d1, sizeof(d1), "%s/d1", dir) > 0);
    CF_CHECK(snprintf(d2, sizeof(d2), "%s/d2", dir) > 0);
    CF_CHECK_EQ(rt_os_dir_create(d1), RT_OS_OK);
    CF_CHECK_EQ(rt_os_dir_create(d2), RT_OS_OK);
    CF_CHECK(snprintf(p1, sizeof(p1), "%s/a.txt", d1) > 0);
    CF_CHECK(snprintf(p2, sizeof(p2), "%s/b.txt", d1) > 0);
    CF_CHECK(snprintf(ptmp, sizeof(ptmp), "%s/b.txt.tmp", d1) > 0);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    /* file_replace writes atomically via .tmp and removes .tmp. */
    CF_CHECK_EQ(rt_os_file_replace(p1, (const uint8_t*)"v1", 2u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_file_replace(p1, (const uint8_t*)"version2", 8u), RT_OS_OK);
    CF_CHECK_EQ(stat(ptmp, &st), -1);

    CF_CHECK_EQ(rt_os_file_open(&ring, p1, RT_OS_OPEN_READ, &fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_submit_pread(&ring, &op, fh, rbuf, 16u, 0, 1801u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
    CF_CHECK_EQ(cqes[0].result, 8);
    CF_CHECK_EQ(memcmp(rbuf, "version2", 8u), 0);
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);

    /* Same-parent rename succeeds; cross-parent rename fails RT_OS_ERR_INVALID (kills M-12). */
    CF_CHECK_EQ(rt_os_file_rename(p1, p2), RT_OS_OK);
    {
        char p_other[300];
        CF_CHECK(snprintf(p_other, sizeof(p_other), "%s/c.txt", d2) > 0);
        CF_CHECK_EQ(rt_os_file_rename(p2, p_other), RT_OS_ERR_INVALID);
    }

    /* fsync & dir_sync. */
    CF_CHECK_EQ(rt_os_file_open(&ring, p2, RT_OS_OPEN_APPEND, &fh), RT_OS_OK);
    if (strcmp(rt_os_backend_name(&ring), "macos-kqueue") == 0) {
        setenv("CAIMAN_SYNC", "barrier", 1);
        CF_CHECK_EQ(rt_os_submit_fsync(&ring, &op, fh, 1802u), RT_OS_OK);
        CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        setenv("CAIMAN_SYNC", "full", 1);
        CF_CHECK_EQ(rt_os_submit_fsync(&ring, &op, fh, 1803u), RT_OS_OK);
        CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        unsetenv("CAIMAN_SYNC");
    } else {
        CF_CHECK_EQ(rt_os_submit_fsync(&ring, &op, fh, 1802u), RT_OS_OK);
        CF_CHECK_EQ(rt_os_ring_wait(&ring, cqes, 4u, 1000000000LL, &err), 1);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
    }
    CF_CHECK_EQ(rt_os_close(&ring, fh), RT_OS_OK);
    CF_CHECK_EQ(rt_os_dir_sync(d1), RT_OS_OK);

    cf_teardown_ring(&ring, base_fds);
    cf_rm_rf(dir);
}

typedef struct cf19_list_ctx {
    int saw_dot;
    int saw_dotdot;
    int saw_alpha;
    int saw_sub;
    int count;
} cf19_list_ctx;

static int
cf19_emit(void* ctx, const char* name, size_t len) {
    cf19_list_ctx* lc = (cf19_list_ctx*)ctx;
    if (len == 1u && memcmp(name, ".", 1u) == 0) lc->saw_dot = 1;
    if (len == 2u && memcmp(name, "..", 2u) == 0) lc->saw_dotdot = 1;
    if (len == 5u && memcmp(name, "alpha", 5u) == 0) lc->saw_alpha = 1;
    if (len == 3u && memcmp(name, "sub", 3u) == 0) lc->saw_sub = 1;
    lc->count++;
    return 0;
}

static void
cf19_dir_create_unlink_list_mtime(void) {
    int base_fds = cf_count_open_fds();
    char dir[128], deep[256], reg[256], reg_sub[280], miss[256];
    rt_os_ring ring;
    cf19_list_ctx lc;
    int64_t mtime_ms = 0;
    int64_t now_ms;

    cf_mk_tmpdir(dir, sizeof(dir), "cf19");
    CF_CHECK(snprintf(deep, sizeof(deep), "%s/sub/b/c", dir) > 0);
    CF_CHECK(snprintf(reg, sizeof(reg), "%s/alpha", dir) > 0);
    CF_CHECK(snprintf(reg_sub, sizeof(reg_sub), "%s/alpha/child", dir) > 0);
    CF_CHECK(snprintf(miss, sizeof(miss), "%s/never_existed", dir) > 0);

    /* Multi-level dir_create + idempotence. */
    CF_CHECK_EQ(rt_os_dir_create(deep), RT_OS_OK);
    CF_CHECK_EQ(rt_os_dir_create(deep), RT_OS_OK);

    /* Regular file as parent -> RT_OS_ERR_NOT_FOUND (kills M-13); as target -> RT_OS_ERR_EXIST. */
    CF_CHECK_EQ(rt_os_file_replace(reg, (const uint8_t*)"hi", 2u), RT_OS_OK);
    CF_CHECK_EQ(rt_os_dir_create(reg_sub), RT_OS_ERR_NOT_FOUND);
    CF_CHECK_EQ(rt_os_dir_create(reg), RT_OS_ERR_EXIST);

    /* dir_list omits "." and "..". */
    memset(&lc, 0, sizeof(lc));
    CF_CHECK_EQ(rt_os_dir_list(dir, &lc, cf19_emit), RT_OS_OK);
    CF_CHECK_EQ(lc.saw_dot, 0);
    CF_CHECK_EQ(lc.saw_dotdot, 0);
    CF_CHECK_EQ(lc.saw_alpha, 1);
    CF_CHECK_EQ(lc.saw_sub, 1);
    CF_CHECK_EQ(lc.count, 2);

    /* file_mtime_ms within +-10s of wall time. */
    CF_CHECK_EQ(rt_os_file_mtime_ms(reg, &mtime_ms), RT_OS_OK);
    now_ms = (int64_t)time(NULL) * 1000LL;
    CF_CHECK(mtime_ms >= now_ms - 10000LL && mtime_ms <= now_ms + 10000LL);

    /* file_unlink: missing -> OK; regular -> OK; dir -> error. */
    CF_CHECK_EQ(rt_os_file_unlink(miss), RT_OS_OK);
    CF_CHECK_EQ(rt_os_file_unlink(reg), RT_OS_OK);
    CF_CHECK(rt_os_file_unlink(deep) != RT_OS_OK);

    CF_CHECK_EQ(rt_os_ring_init(&ring, 16u), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
    cf_rm_rf(dir);
}

static void
cf20_dir_lock_exclusive(void) {
    int base_fds = cf_count_open_fds();
    char dir[128], miss[256];
    rt_os_ring ring;
    rt_os_handle lk1 = RT_OS_INVALID_HANDLE, lk2 = RT_OS_INVALID_HANDLE, lk3 = RT_OS_INVALID_HANDLE;

    cf_mk_tmpdir(dir, sizeof(dir), "cf20");
    CF_CHECK(snprintf(miss, sizeof(miss), "%s/no_such_dir", dir) > 0);
    CF_CHECK_EQ(rt_os_ring_init(&ring, 16u), RT_OS_OK);

    CF_CHECK_EQ(rt_os_dir_lock(&ring, dir, &lk1), RT_OS_OK);
    CF_CHECK(rt_os_handle_valid(lk1) == 1);

    CF_CHECK_EQ(rt_os_dir_lock(&ring, dir, &lk2), RT_OS_ERR_BUSY);
    CF_CHECK_EQ(rt_os_err_cause(RT_OS_ERR_BUSY), 0);
    CF_CHECK_EQ(rt_os_dir_lock(&ring, miss, &lk2), RT_OS_ERR_NOT_FOUND);

    CF_CHECK_EQ(rt_os_close(&ring, lk1), RT_OS_OK);
    CF_CHECK_EQ(rt_os_dir_lock(&ring, dir, &lk3), RT_OS_OK);
    CF_CHECK_EQ(rt_os_close(&ring, lk3), RT_OS_OK);

    cf_teardown_ring(&ring, base_fds);
    cf_rm_rf(dir);
}

static void
cf21_clocks_monotonic_wall_cpu(void) {
    uint64_t prev = rt_os_monotonic_ns();
    uint64_t u0 = 0u, s0 = 0u, u1 = 0u, s1 = 0u;
    int64_t wms, host_ms;
    uint64_t wns;
    volatile uint64_t sink = 0u;
    int i;

    CF_CHECK(prev > 0u);
    for (i = 0; i < 100000; i++) {
        uint64_t cur = rt_os_monotonic_ns();
        CF_CHECK(cur >= prev);
        prev = cur;
    }

    wms = rt_os_wall_ms();
    wns = rt_os_wall_ns();
    host_ms = (int64_t)time(NULL) * 1000LL;
    CF_CHECK(wns > 0u);
    CF_CHECK(wms >= host_ms - 2000LL && wms <= host_ms + 2000LL);

    rt_os_cpu_ns(&u0, &s0);
    for (i = 0; i < 5000000; i++) sink += (uint64_t)i * 2654435761ULL;
    (void)sink;
    rt_os_cpu_ns(&u1, &s1);
    CF_CHECK(u1 + s1 >= u0 + s0);
}

static void
cf22_crc_sanity_summary(void) {
    static const uint8_t msg[9] = { '1', '2', '3', '4', '5', '6', '7', '8', '9' };
    uint8_t z[32];
    int has_hw = rt_os_cpu_has_crc32c();
    memset(z, 0, sizeof(z));
    CF_CHECK(has_hw == 0 || has_hw == 1);
    CF_CHECK_EQ(cf_ref_crc32c_update(0u, msg, 9u), 0xE3069283u);
    CF_CHECK_EQ(cf_ref_crc32c_update(0u, z, 32u), 0x8A9136AAu);
}

static void
cf23_counters_and_sample_contract(void) {
    int src;
    uint64_t out[RT_OS_CTR_N];
    volatile uint64_t acc = 0u;
    int i;

    src = rt_os_counters_open(RT_OS_CTRS_BASIC);
    CF_CHECK(src == RT_OS_CTR_SRC_HW || src == RT_OS_CTR_SRC_CALLGRIND || src == RT_OS_CTR_SRC_NONE);
    rt_os_counters_start();
    for (i = 0; i < 100000; i++) acc += (uint64_t)i;
    (void)acc;
    rt_os_counters_stop(out);
    rt_os_counters_close();
    if (src == RT_OS_CTR_SRC_HW) {
        CF_CHECK(out[RT_OS_CTR_INSTR] >= 100000ULL);
    } else if (src == RT_OS_CTR_SRC_NONE) {
        CF_CHECK_EQ(out[RT_OS_CTR_INSTR], 0ULL);
    }

    src = rt_os_counters_open(RT_OS_CTRS_NOHW);
    CF_CHECK_EQ(src, RT_OS_CTR_SRC_NONE);
    rt_os_counters_start();
    rt_os_counters_stop(out);
    rt_os_counters_close();
    CF_CHECK_EQ(out[RT_OS_CTR_INSTR], 0ULL);

    CF_CHECK_EQ(rt_os_sample_start(0u, NULL), 1);
    rt_os_sample_stop();
}

typedef struct cf24_stack_arg {
    uint64_t checksum;
} cf24_stack_arg;

static void
cf24_deep_stack_fn(void* arg) {
    cf24_stack_arg* sa = (cf24_stack_arg*)arg;
    /* > 524 KiB macOS default pthread stack; exercises 16 MiB stack allocation. */
    volatile uint8_t big[1024 * 1024];
    uint64_t sum = 0u;
    size_t i;
    for (i = 0u; i < sizeof(big); i += 4096u) {
        big[i] = (uint8_t)((i >> 12) & 0xFFu);
    }
    for (i = 0u; i < sizeof(big); i += 4096u) {
        sum += big[i];
    }
    sa->checksum = sum;
}

static void
cf24_guard_fire(int sig) {
    (void)sig;
    (void)alarm(0u);
    rt_os_exit_now(42);
}

static void
cf24_run_on_stack_and_exit_guard(void) {
    cf24_stack_arg arg;
    pid_t pid;
    int st = 0;
    uint64_t t0, dt;

    arg.checksum = 0u;
    CF_CHECK_EQ(rt_os_run_on_stack(16u * 1024u * 1024u, cf24_deep_stack_fn, &arg), 0);
    CF_CHECK(arg.checksum > 0u);

    /* Test rt_os_arm_exit_guard(1000, ...) in a forked child with >= 1500 ms bound (per SPEC 4.3). */
    fflush(stdout);
    fflush(stderr);
    t0 = rt_os_monotonic_ns();
    pid = fork();
    CF_CHECK(pid >= 0);
    if (pid == 0) {
        rt_os_arm_exit_guard(1000u, cf24_guard_fire);
        for (;;) {
            struct timespec ts = { 0, 50000000L };
            nanosleep(&ts, NULL);
        }
    }
    CF_CHECK_EQ(waitpid(pid, &st, 0), pid);
    dt = rt_os_monotonic_ns() - t0;
    CF_CHECK(WIFEXITED(st));
    CF_CHECK_EQ(WEXITSTATUS(st), 42);
    CF_CHECK(dt <= 2500000000ULL);
    (void)alarm(0u);
}

int
main(void) {
    CF_RUN(cf01_ring_lifecycle_and_wake);
    CF_RUN(cf02_tcp_listen_connect_accept);
    CF_RUN(cf03_tcp_connect_failure_and_timeout);
    CF_RUN(cf04_partial_recv_and_send);
    CF_RUN(cf05_peer_fin_with_unread_bytes);
    CF_RUN(cf06_peer_rst_and_broken_pipe);
    CF_RUN(cf07_backpressure_and_write_recovery);
    CF_RUN(cf08_full_duplex_concurrent_recv_and_send);
    CF_RUN(cf09_close_while_registered_and_fd_reuse);
    CF_RUN(cf10_close_while_op_submitted);
    CF_RUN(cf11_stale_handle_and_high_fd_scaling);
    CF_RUN(cf12_cancel_before_readiness_uaf_pin);
    CF_RUN(cf13_cancel_racing_readiness);
    CF_RUN(cf14_timer_expiry_vs_cancel);
    CF_RUN(cf15_eintr_signal_during_wait);
    CF_RUN(cf16_sendfile_offset_and_backpressure);
    CF_RUN(cf17_file_modes_pread_pwrite_size_truncate);
    CF_RUN(cf18_fsync_dirsync_rename_replace);
    CF_RUN(cf19_dir_create_unlink_list_mtime);
    CF_RUN(cf20_dir_lock_exclusive);
    CF_RUN(cf21_clocks_monotonic_wall_cpu);
    CF_RUN(cf22_crc_sanity_summary);
    CF_RUN(cf23_counters_and_sample_contract);
    CF_RUN(cf24_run_on_stack_and_exit_guard);
    CF_DONE();
}
