#ifndef CAIMAN_RUNTIME_OS_CONFORM_GEN_SCRIPTS_H
#define CAIMAN_RUNTIME_OS_CONFORM_GEN_SCRIPTS_H

#include "conform.h"

static inline uint64_t
gs_splitmix64(uint64_t* state) {
    uint64_t z = (*state += 0x9E3779B97F4A7C15ULL);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ULL;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBULL;
    return z ^ (z >> 31);
}

static inline uint32_t
gs_rng_range(uint64_t* st, uint32_t lo, uint32_t hi) {
    uint64_t span = (uint64_t)(hi - lo + 1u);
    return lo + (uint32_t)(gs_splitmix64(st) % span);
}

static inline uint8_t
gs_stream_byte(uint64_t stream_id, uint64_t pos) {
    uint64_t x = (stream_id * 0x9E3779B97F4A7C15ULL) ^ (pos * 0xBF58476D1CE4E5B9ULL);
    x ^= x >> 33;
    x *= 0xFF51AFD7ED558CCDULL;
    x ^= x >> 33;
    return (uint8_t)(x & 0xFFu);
}

typedef struct gs_pipe_pair {
    rt_os_handle r;
    rt_os_handle w;
    int          r_open;
    int          w_open;
    uint64_t     tx_pos;
    uint64_t     rx_pos;
    uint64_t     stream_id;
} gs_pipe_pair;

typedef struct gs_sock_pair {
    rt_os_handle a;
    rt_os_handle b;
    int          a_open;
    int          b_open;
    int          a_shut_wr;
    int          b_shut_wr;
    int          dir; /* 0: a->b, 1: b->a */
    uint64_t     ab_tx;
    uint64_t     ab_rx;
    uint64_t     ba_tx;
    uint64_t     ba_rx;
    uint64_t     ab_id;
    uint64_t     ba_id;
} gs_sock_pair;

typedef struct gs_op_track {
    rt_os_op op;
    uint64_t ud;
    uint8_t  kind;
} gs_op_track;

static inline uint8_t
gs_lookup_op_kind(const gs_op_track* tracks, size_t n_tracks, uint64_t ud) {
    size_t i;
    for (i = 0u; i < n_tracks; i++) {
        if (tracks[i].ud == ud) return tracks[i].kind;
    }
    return RT_OS_OP_NONE;
}

static inline void
gs_wait_collect(
    rt_os_ring* ring, cf_trace* tr, const cf_sym_tab* sym, uint32_t* seq,
    gs_op_track* tracks, size_t n_tracks, int expected_total) {
    cf_cqe_item items[32];
    rt_os_cqe cqes[32];
    int collected = 0;
    CF_CHECK(expected_total <= 32);
    while (collected < expected_total) {
        rt_os_err err = RT_OS_OK;
        int i, n = rt_os_ring_wait(ring, cqes, 32u, 5000000000LL, &err);
        CF_CHECK(n > 0);
        CF_CHECK_EQ(err, RT_OS_OK);
        for (i = 0; i < n; i++) {
            CF_CHECK(collected < expected_total);
            items[collected].cqe = cqes[i];
            items[collected].op_kind = gs_lookup_op_kind(tracks, n_tracks, cqes[i].user_data);
            if ((items[collected].op_kind == RT_OS_OP_ACCEPT || items[collected].op_kind == RT_OS_OP_CONNECT) && cqes[i].result >= 0) {
                cf_sym_name(sym, (rt_os_handle)cqes[i].result, items[collected].norm_res, sizeof(items[collected].norm_res));
            } else {
                snprintf(items[collected].norm_res, sizeof(items[collected].norm_res), "%lld", (long long)cqes[i].result);
            }
            collected++;
        }
    }
    cf_trace_wait(tr, (*seq)++, items, collected);
}

static inline void
gs_accept_connect_pair(
    rt_os_ring* ring, cf_trace* tr, cf_sym_tab* sym, uint32_t* seq,
    uint64_t* next_ud, rt_os_handle lst, uint32_t ip, uint16_t port,
    gs_sock_pair* sp, uint64_t id_base) {
    gs_op_track tracks[2];
    cf_cqe_item items[2];
    int got_a = 0, got_b = 0, collected = 0;
    rt_os_cqe cqes[32];

    memset(sp, 0, sizeof(*sp));
    sp->ab_id = id_base;
    sp->ba_id = id_base + 1ULL;

    tracks[0].ud = (*next_ud)++;
    tracks[0].kind = RT_OS_OP_ACCEPT;
    CF_CHECK_EQ(rt_os_submit_accept(ring, &tracks[0].op, lst, RT_OS_DEADLINE_NONE, tracks[0].ud), RT_OS_OK);
    cf_trace_step(tr, sym, (*seq)++, "SUBMIT_ACCEPT", lst, 0, RT_OS_OK);

    tracks[1].ud = (*next_ud)++;
    tracks[1].kind = RT_OS_OP_CONNECT;
    CF_CHECK_EQ(rt_os_submit_connect(ring, &tracks[1].op, ip, port, RT_OS_DEADLINE_NONE, tracks[1].ud), RT_OS_OK);
    cf_trace_step(tr, sym, (*seq)++, "SUBMIT_CONNECT", lst, 0, RT_OS_OK);

    while (!got_a || !got_b) {
        int i, n;
        rt_os_err err = RT_OS_OK;
        n = rt_os_ring_wait(ring, cqes, 32u, 5000000000LL, &err);
        CF_CHECK(n > 0);
        CF_CHECK_EQ(err, RT_OS_OK);
        for (i = 0; i < n; i++) {
            CF_CHECK_EQ(cqes[i].err_code, RT_OS_OK);
            CF_CHECK(cqes[i].result >= 0);
            CF_CHECK(collected < 2);
            if (cqes[i].user_data == tracks[0].ud) {
                sp->a = (rt_os_handle)cqes[i].result;
                (void)cf_sym_register(sym, sp->a);
                sp->a_open = 1;
                got_a = 1;
            } else if (cqes[i].user_data == tracks[1].ud) {
                sp->b = (rt_os_handle)cqes[i].result;
                (void)cf_sym_register(sym, sp->b);
                sp->b_open = 1;
                got_b = 1;
            }
            items[collected].cqe = cqes[i];
            items[collected].op_kind = gs_lookup_op_kind(tracks, 2u, cqes[i].user_data);
            cf_sym_name(sym, (rt_os_handle)cqes[i].result, items[collected].norm_res, sizeof(items[collected].norm_res));
            collected++;
        }
    }
    cf_trace_wait(tr, (*seq)++, items, collected);
}

static inline void
gs_send_exact(
    rt_os_ring* ring, cf_trace* tr, cf_sym_tab* sym, uint32_t* seq,
    uint64_t* next_ud, rt_os_handle h, const uint8_t* buf, size_t len) {
    size_t sent = 0u;
    uint64_t ud_base = (*next_ud)++;
    uint64_t sub = 0u;
    rt_os_cqe cqes[32];
    while (sent < len) {
        gs_op_track trk;
        rt_os_err err = RT_OS_OK;
        int n;
        trk.ud = (ud_base << 16) | (sub++);
        trk.kind = RT_OS_OP_SEND;
        CF_CHECK_EQ(rt_os_submit_send(ring, &trk.op, h, buf + sent, len - sent, RT_OS_DEADLINE_NONE, trk.ud), RT_OS_OK);
        n = rt_os_ring_wait(ring, cqes, 32u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(err, RT_OS_OK);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        CF_CHECK(cqes[0].result > 0);
        sent += (size_t)cqes[0].result;
    }
    cf_trace_step(tr, sym, (*seq)++, "SEND_EXACT", h, (int64_t)len, RT_OS_OK);
}

static inline void
gs_recv_exact(
    rt_os_ring* ring, cf_trace* tr, cf_sym_tab* sym, uint32_t* seq,
    uint64_t* next_ud, rt_os_handle h, uint64_t stream_id, uint64_t* rx_pos,
    size_t len, uint8_t* tmp_buf) {
    size_t got = 0u;
    uint64_t ud_base = (*next_ud)++;
    uint64_t sub = 0u;
    rt_os_cqe cqes[32];
    while (got < len) {
        gs_op_track trk;
        rt_os_err err = RT_OS_OK;
        int n;
        size_t i, chunk;
        trk.ud = (ud_base << 16) | (sub++);
        trk.kind = RT_OS_OP_RECV;
        CF_CHECK_EQ(rt_os_submit_recv(ring, &trk.op, h, tmp_buf, len - got, RT_OS_DEADLINE_NONE, trk.ud), RT_OS_OK);
        n = rt_os_ring_wait(ring, cqes, 32u, 5000000000LL, &err);
        CF_CHECK_EQ(n, 1);
        CF_CHECK_EQ(err, RT_OS_OK);
        CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
        CF_CHECK(cqes[0].result > 0);
        chunk = (size_t)cqes[0].result;
        for (i = 0u; i < chunk; i++) {
            CF_CHECK_EQ(tmp_buf[i], gs_stream_byte(stream_id, (*rx_pos)++));
        }
        got += chunk;
    }
    cf_trace_step(tr, sym, (*seq)++, "RECV_EXACT", h, (int64_t)len, RT_OS_OK);
}

static inline void
gs_run_seed(uint64_t seed, cf_trace* tr_out) {
    int base_fds = cf_count_open_fds();
    uint64_t rng = seed;
    rt_os_ring ring;
    cf_sym_tab sym;
    uint32_t seq = 0u;
    uint64_t next_ud = 1ULL;
    uint64_t next_sid = 1ULL;
    uint32_t n_pipes, n_socks, n_steps, i, step;
    gs_pipe_pair pipes[6];
    gs_sock_pair socks[4];
    uint32_t ip = rt_os_ip4_loopback();
    rt_os_handle lst = RT_OS_INVALID_HANDLE;
    int64_t lst_port = 0;
    int shut_reopened = 0;
    uint8_t* tx_buf = (uint8_t*)malloc(32768u);
    uint8_t* rx_buf = (uint8_t*)malloc(32768u);
    rt_os_cqe cqes[32];

    CF_CHECK(base_fds >= 0);
    CF_CHECK(tx_buf != NULL && rx_buf != NULL);
    cf_sym_init(&sym);
    cf_trace_init(tr_out);
    CF_CHECK_EQ(rt_os_ring_init(&ring, 64u), RT_OS_OK);

    n_pipes = gs_rng_range(&rng, 2u, 6u);
    n_socks = gs_rng_range(&rng, 1u, 4u);
    n_steps = gs_rng_range(&rng, 25u, 80u);

    for (i = 0u; i < n_pipes; i++) {
        memset(&pipes[i], 0, sizeof(pipes[i]));
        CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pipes[i].r, &pipes[i].w), RT_OS_OK);
        pipes[i].r_open = 1;
        pipes[i].w_open = 1;
        pipes[i].stream_id = next_sid++;
        (void)cf_sym_register(&sym, pipes[i].r);
        (void)cf_sym_register(&sym, pipes[i].w);
        cf_trace_step(tr_out, &sym, seq++, "PIPE_READ_END", pipes[i].r, 0, RT_OS_OK);
        cf_trace_step(tr_out, &sym, seq++, "PIPE_WRITE_END", pipes[i].w, 0, RT_OS_OK);
    }

    CF_CHECK_EQ(rt_os_tcp_listen(&ring, ip, 0u, 16u, &lst), RT_OS_OK);
    CF_CHECK_EQ(rt_os_tcp_local_port(lst, &lst_port), RT_OS_OK);
    (void)cf_sym_register(&sym, lst);
    cf_sym_set_port(&sym, lst, (uint16_t)lst_port);
    cf_trace_step(tr_out, &sym, seq++, "TCP_LISTEN", lst, 0, RT_OS_OK);

    for (i = 0u; i < n_socks; i++) {
        gs_accept_connect_pair(&ring, tr_out, &sym, &seq, &next_ud, lst, ip, (uint16_t)lst_port, &socks[i], next_sid);
        next_sid += 2ULL;
    }

    for (step = 0u; step < n_steps; step++) {
        uint32_t kind = gs_rng_range(&rng, 0u, 7u);
        if (kind == 0u) {
            /* Pipe partial send & recv (1..4096 bytes). */
            uint32_t pi = gs_rng_range(&rng, 0u, n_pipes - 1u);
            if (pipes[pi].r_open && pipes[pi].w_open) {
                size_t len = (size_t)gs_rng_range(&rng, 1u, 4096u);
                size_t k;
                for (k = 0u; k < len; k++) tx_buf[k] = gs_stream_byte(pipes[pi].stream_id, pipes[pi].tx_pos++);
                gs_send_exact(&ring, tr_out, &sym, &seq, &next_ud, pipes[pi].w, tx_buf, len);
                gs_recv_exact(&ring, tr_out, &sym, &seq, &next_ud, pipes[pi].r, pipes[pi].stream_id, &pipes[pi].rx_pos, len, rx_buf);
            }
        } else if (kind == 1u) {
            /* TCP partial send & recv (1..32768 bytes) in active direction. */
            uint32_t si = gs_rng_range(&rng, 0u, n_socks - 1u);
            gs_sock_pair* sp = &socks[si];
            if (sp->a_open && sp->b_open) {
                rt_os_handle src = (sp->dir == 0) ? sp->a : sp->b;
                rt_os_handle dst = (sp->dir == 0) ? sp->b : sp->a;
                int src_shut = (sp->dir == 0) ? sp->a_shut_wr : sp->b_shut_wr;
                uint64_t sid = (sp->dir == 0) ? sp->ab_id : sp->ba_id;
                uint64_t* txp = (sp->dir == 0) ? &sp->ab_tx : &sp->ba_tx;
                uint64_t* rxp = (sp->dir == 0) ? &sp->ab_rx : &sp->ba_rx;
                if (!src_shut) {
                    size_t len = (size_t)gs_rng_range(&rng, 1u, 32768u);
                    size_t k;
                    for (k = 0u; k < len; k++) tx_buf[k] = gs_stream_byte(sid, (*txp)++);
                    gs_send_exact(&ring, tr_out, &sym, &seq, &next_ud, src, tx_buf, len);
                    gs_recv_exact(&ring, tr_out, &sym, &seq, &next_ud, dst, sid, rxp, len, rx_buf);
                }
            }
        } else if (kind == 2u) {
            /* Backpressure fill-to-park + drain on pipe. */
            uint32_t pi = gs_rng_range(&rng, 0u, n_pipes - 1u);
            if (pipes[pi].r_open && pipes[pi].w_open) {
                gs_op_track trk_w;
                uint64_t ud_base = next_ud++;
                uint64_t sub = 0u;
                size_t k;
                int parked = 0;
                memset(&trk_w, 0, sizeof(trk_w));
                for (i = 0u; i < 64u; i++) {
                    rt_os_err err = RT_OS_OK;
                    int n;
                    for (k = 0u; k < 32768u; k++) tx_buf[k] = gs_stream_byte(pipes[pi].stream_id, pipes[pi].tx_pos + k);
                    trk_w.ud = (ud_base << 16) | (sub++);
                    trk_w.kind = RT_OS_OP_SEND;
                    CF_CHECK_EQ(rt_os_submit_send(&ring, &trk_w.op, pipes[pi].w, tx_buf, 32768u, RT_OS_DEADLINE_NONE, trk_w.ud), RT_OS_OK);
                    if (trk_w.op.state == RT_OS_OP_ST_SUBMITTED) {
                        parked = 1;
                        break;
                    }
                    n = rt_os_ring_wait(&ring, cqes, 32u, 0, &err);
                    CF_CHECK_EQ(n, 1);
                    CF_CHECK_EQ(err, RT_OS_OK);
                    CF_CHECK_EQ(cqes[0].err_code, RT_OS_OK);
                    pipes[pi].tx_pos += (uint64_t)cqes[0].result;
                }
                CF_CHECK(parked == 1);
                {
                    int w_done = 0;
                    int r_active = 0;
                    gs_op_track trk_r;
                    memset(&trk_r, 0, sizeof(trk_r));
                    while (!w_done || pipes[pi].rx_pos < pipes[pi].tx_pos) {
                        rt_os_err err = RT_OS_OK;
                        int n, j;
                        if (!r_active && (pipes[pi].rx_pos < pipes[pi].tx_pos || !w_done)) {
                            trk_r.ud = (ud_base << 16) | (sub++);
                            trk_r.kind = RT_OS_OP_RECV;
                            CF_CHECK_EQ(rt_os_submit_recv(&ring, &trk_r.op, pipes[pi].r, rx_buf, 32768u, RT_OS_DEADLINE_NONE, trk_r.ud), RT_OS_OK);
                            r_active = 1;
                        }
                        n = rt_os_ring_wait(&ring, cqes, 32u, 5000000000LL, &err);
                        CF_CHECK(n > 0);
                        CF_CHECK_EQ(err, RT_OS_OK);
                        for (j = 0; j < n; j++) {
                            CF_CHECK_EQ(cqes[j].err_code, RT_OS_OK);
                            if (cqes[j].user_data == trk_w.ud) {
                                size_t w = (size_t)cqes[j].result;
                                pipes[pi].tx_pos += (uint64_t)w;
                                w_done = 1;
                            } else if (r_active && cqes[j].user_data == trk_r.ud) {
                                size_t r = (size_t)cqes[j].result;
                                for (k = 0u; k < r; k++) {
                                    CF_CHECK_EQ(rx_buf[k], gs_stream_byte(pipes[pi].stream_id, pipes[pi].rx_pos++));
                                }
                                r_active = 0;
                            }
                        }
                    }
                    if (r_active) {
                        rt_os_err err = RT_OS_OK;
                        int n;
                        CF_CHECK_EQ(rt_os_op_cancel(&ring, &trk_r.op), RT_OS_OK);
                        n = rt_os_ring_wait(&ring, cqes, 32u, 1000000000LL, &err);
                        CF_CHECK_EQ(n, 1);
                    }
                }
                cf_trace_step(tr_out, &sym, seq++, "BACKPRESSURE_DRAIN", pipes[pi].w, 1, RT_OS_OK);
            }
        } else if (kind == 3u) {
            /* Direction reversal on TCP pair. */
            uint32_t si = gs_rng_range(&rng, 0u, n_socks - 1u);
            socks[si].dir ^= 1;
            cf_trace_step(tr_out, &sym, seq++, "SWAP_DIR", socks[si].a, socks[si].dir, RT_OS_OK);
        } else if (kind == 4u && !shut_reopened) {
            /* tcp_shutdown(SHUT_WR) with unread data, drain to EOF, then recycle pair on shared listener. */
            uint32_t si = gs_rng_range(&rng, 0u, n_socks - 1u);
            gs_sock_pair* sp = &socks[si];
            if (sp->a_open && sp->b_open && !sp->a_shut_wr) {
                size_t len = (size_t)gs_rng_range(&rng, 16u, 128u);
                size_t k;
                for (k = 0u; k < len; k++) tx_buf[k] = gs_stream_byte(sp->ab_id, sp->ab_tx++);
                gs_send_exact(&ring, tr_out, &sym, &seq, &next_ud, sp->a, tx_buf, len);
                CF_CHECK_EQ(rt_os_tcp_shutdown(&ring, sp->a, RT_OS_SHUT_WR), RT_OS_OK);
                sp->a_shut_wr = 1;
                cf_trace_step(tr_out, &sym, seq++, "SHUT_WR", sp->a, 0, RT_OS_OK);
                gs_recv_exact(&ring, tr_out, &sym, &seq, &next_ud, sp->b, sp->ab_id, &sp->ab_rx, len, rx_buf);
                /* Drain EOF. */
                {
                    gs_op_track trk_eof;
                    trk_eof.ud = next_ud++;
                    trk_eof.kind = RT_OS_OP_RECV;
                    CF_CHECK_EQ(rt_os_submit_recv(&ring, &trk_eof.op, sp->b, rx_buf, 64u, RT_OS_DEADLINE_NONE, trk_eof.ud), RT_OS_OK);
                    gs_wait_collect(&ring, tr_out, &sym, &seq, &trk_eof, 1u, 1);
                }
                CF_CHECK_EQ(rt_os_close(&ring, sp->a), RT_OS_OK);
                CF_CHECK_EQ(rt_os_close(&ring, sp->b), RT_OS_OK);
                cf_trace_step(tr_out, &sym, seq++, "CLOSE", sp->a, 0, RT_OS_OK);
                cf_trace_step(tr_out, &sym, seq++, "CLOSE", sp->b, 0, RT_OS_OK);
                gs_accept_connect_pair(&ring, tr_out, &sym, &seq, &next_ud, lst, ip, (uint16_t)lst_port, sp, next_sid);
                next_sid += 2ULL;
                shut_reopened = 1;
            }
        } else if (kind == 5u) {
            /* timer_submit (1ms) and wait. */
            gs_op_track trk_t;
            trk_t.ud = next_ud++;
            trk_t.kind = RT_OS_OP_TIMER;
            CF_CHECK_EQ(rt_os_timer_submit(&ring, &trk_t.op, rt_os_monotonic_ns() + 1000000ULL, trk_t.ud), RT_OS_OK);
            cf_trace_step(tr_out, &sym, seq++, "TIMER_SUBMIT", RT_OS_INVALID_HANDLE, 0, RT_OS_OK);
            gs_wait_collect(&ring, tr_out, &sym, &seq, &trk_t, 1u, 1);
        } else if (kind == 6u || (kind == 4u && shut_reopened)) {
            /* op_cancel on parked recv + parked accept + timer_cancel on 5s timer. */
            uint32_t pi = gs_rng_range(&rng, 0u, n_pipes - 1u);
            gs_op_track trks[3];
            trks[0].ud = next_ud++;
            trks[0].kind = RT_OS_OP_RECV;
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &trks[0].op, pipes[pi].r, rx_buf, 64u, RT_OS_DEADLINE_NONE, trks[0].ud), RT_OS_OK);
            CF_CHECK_EQ(trks[0].op.state, RT_OS_OP_ST_SUBMITTED);
            CF_CHECK_EQ(rt_os_op_cancel(&ring, &trks[0].op), RT_OS_OK);
            cf_trace_step(tr_out, &sym, seq++, "OP_CANCEL", pipes[pi].r, 0, RT_OS_OK);

            trks[1].ud = next_ud++;
            trks[1].kind = RT_OS_OP_TIMER;
            CF_CHECK_EQ(rt_os_timer_submit(&ring, &trks[1].op, rt_os_monotonic_ns() + 5000000000ULL, trks[1].ud), RT_OS_OK);
            CF_CHECK_EQ(rt_os_timer_cancel(&ring, &trks[1].op), RT_OS_OK);
            cf_trace_step(tr_out, &sym, seq++, "TIMER_CANCEL", RT_OS_INVALID_HANDLE, 0, RT_OS_OK);

            trks[2].ud = next_ud++;
            trks[2].kind = RT_OS_OP_ACCEPT;
            CF_CHECK_EQ(rt_os_submit_accept(&ring, &trks[2].op, lst, RT_OS_DEADLINE_NONE, trks[2].ud), RT_OS_OK);
            CF_CHECK_EQ(trks[2].op.state, RT_OS_OP_ST_SUBMITTED);
            CF_CHECK_EQ(rt_os_op_cancel(&ring, &trks[2].op), RT_OS_OK);
            cf_trace_step(tr_out, &sym, seq++, "ACCEPT_CANCEL", lst, 0, RT_OS_OK);

            gs_wait_collect(&ring, tr_out, &sym, &seq, trks, 3u, 3);
        } else {
            /* close while parked, stale handle check, and reopen pipe pair. */
            uint32_t pi = gs_rng_range(&rng, 0u, n_pipes - 1u);
            gs_op_track trk_r;
            rt_os_handle old_r = pipes[pi].r;
            rt_os_err st_err;
            trk_r.ud = next_ud++;
            trk_r.kind = RT_OS_OP_RECV;
            CF_CHECK_EQ(rt_os_submit_recv(&ring, &trk_r.op, old_r, rx_buf, 64u, RT_OS_DEADLINE_NONE, trk_r.ud), RT_OS_OK);
            CF_CHECK_EQ(rt_os_close(&ring, old_r), RT_OS_OK);
            CF_CHECK_EQ(rt_os_close(&ring, pipes[pi].w), RT_OS_OK);
            cf_trace_step(tr_out, &sym, seq++, "CLOSE_PARKED", old_r, 0, RT_OS_OK);
            gs_wait_collect(&ring, tr_out, &sym, &seq, &trk_r, 1u, 1);

            CF_CHECK_EQ(rt_os_handle_valid(old_r), 0);
            st_err = rt_os_submit_recv(&ring, &trk_r.op, old_r, rx_buf, 64u, RT_OS_DEADLINE_NONE, next_ud++);
            CF_CHECK_EQ(st_err, RT_OS_ERR_STALE);
            cf_trace_step(tr_out, &sym, seq++, "STALE_RECV", old_r, -1, st_err);

            CF_CHECK_EQ(rt_os_pipe_pair(&ring, &pipes[pi].r, &pipes[pi].w), RT_OS_OK);
            pipes[pi].tx_pos = 0u;
            pipes[pi].rx_pos = 0u;
            pipes[pi].stream_id = next_sid++;
            (void)cf_sym_register(&sym, pipes[pi].r);
            (void)cf_sym_register(&sym, pipes[pi].w);
            cf_trace_step(tr_out, &sym, seq++, "PIPE_READ_END", pipes[pi].r, 0, RT_OS_OK);
            cf_trace_step(tr_out, &sym, seq++, "PIPE_WRITE_END", pipes[pi].w, 0, RT_OS_OK);
        }
    }

    for (i = 0u; i < n_pipes; i++) {
        if (pipes[i].r_open) CF_CHECK_EQ(rt_os_close(&ring, pipes[i].r), RT_OS_OK);
        if (pipes[i].w_open) CF_CHECK_EQ(rt_os_close(&ring, pipes[i].w), RT_OS_OK);
    }
    for (i = 0u; i < n_socks; i++) {
        if (socks[i].a_open) CF_CHECK_EQ(rt_os_close(&ring, socks[i].a), RT_OS_OK);
        if (socks[i].b_open) CF_CHECK_EQ(rt_os_close(&ring, socks[i].b), RT_OS_OK);
    }

    CF_CHECK_EQ(rt_os_close(&ring, lst), RT_OS_OK);
    cf_teardown_ring(&ring, base_fds);
    cf_sym_destroy(&sym);
    free(tx_buf);
    free(rx_buf);
}

#endif /* CAIMAN_RUNTIME_OS_CONFORM_GEN_SCRIPTS_H */
