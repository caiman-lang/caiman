#ifndef CAIMAN_RUNTIME_OS_PORTABLE_POLL_H
#define CAIMAN_RUNTIME_OS_PORTABLE_POLL_H

/* Portable POSIX.1-2008 completion-shaped backend over poll(2), self-pipe wake, and deadline min-heap. */
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <sys/file.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>

#define RT_OS_POLL_STDIN_TAG ((rt_os_handle)-2)

struct rt_os_ring {
    rt_os_slot_table* slots;
    struct pollfd*    pfds;
    rt_os_handle*     pfd_handles;
    uint32_t          nfds;
    uint32_t          pfds_cap;
    int               wake_pipe[2];
    rt_os_op*         done_head;
    rt_os_op*         done_tail;
    rt_os_timer_heap  timers;
    rt_os_slot        stdin_slot;
    uint32_t          active_ops;
};

/* ---- Error mapping & POSIX helpers ---- */

static inline rt_os_err
rt_os_poll_errno_map(int e) {
    switch (e) {
    case 0:            return RT_OS_OK;
    case EAGAIN:
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
    case EWOULDBLOCK:
#endif
                       return RT_OS_ERR_AGAIN;
    case EINTR:        return RT_OS_ERR_INTR;
    case EINPROGRESS:  return RT_OS_ERR_INPROGRESS;
    case ECANCELED:    return RT_OS_ERR_CANCELED;
    case ENOSYS:
    case EOPNOTSUPP:
#if defined(ENOTSUP) && ENOTSUP != EOPNOTSUPP
    case ENOTSUP:
#endif
                       return RT_OS_ERR_NOTSUP;
    case ENOENT:
    case ENOTDIR:      return RT_OS_ERR_NOT_FOUND;
    case EACCES:
    case EPERM:
    case EROFS:
    case EBADF:        return RT_OS_ERR_DENIED;
    case EPIPE:
    case ECONNRESET:
    case ENOTCONN:
    case ESHUTDOWN:    return RT_OS_ERR_CLOSED;
    case ETIMEDOUT:    return RT_OS_ERR_TIMED_OUT;
    case EEXIST:       return RT_OS_ERR_EXIST;
    case EISDIR:       return RT_OS_ERR_ISDIR;
    case EADDRINUSE:   return RT_OS_ERR_ADDRINUSE;
    case ECONNREFUSED: return RT_OS_ERR_CONNREFUSED;
    case ENAMETOOLONG: return RT_OS_ERR_NAMETOOLONG;
    case EINVAL:
    case EDOM:
    case ERANGE:
    case EAFNOSUPPORT: return RT_OS_ERR_INVALID;
    case ENOMEM:
    case EMFILE:
    case ENFILE:
    case ENOBUFS:      return RT_OS_ERR_NOMEM;
    default:           return RT_OS_ERR_IO;
    }
}

static inline void
rt_os_poll_set_nonblock_cloexec(int fd) {
    int fl = fcntl(fd, F_GETFL, 0);
    if (fl >= 0) (void)fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
}

static inline void
rt_os_poll_set_sockopts(int fd, int nodelay) {
    int one = 1;
#ifdef SO_NOSIGPIPE
    (void)setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, (socklen_t)sizeof(one));
#endif
    if (nodelay) {
        (void)setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, (socklen_t)sizeof(one));
    }
}

static inline ssize_t
rt_os_poll_sock_write(int fd, uint32_t flags, const void* buf, size_t len) {
#ifdef MSG_NOSIGNAL
    if ((flags & RT_OS_HFLAG_IS_SOCKET) != 0u) {
        return send(fd, buf, len, MSG_NOSIGNAL);
    }
#endif
    (void)flags;
    return write(fd, buf, len);
}

static inline void
rt_os_poll_op_init(rt_os_op* op, uint8_t kind, rt_os_handle handle, rt_os_handle aux_handle, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    rt_os_poll_scratch* sc = rt_os_op_scratch(op);
    memset(sc, 0, sizeof(*sc));
    sc->heap_idx = -1;
    op->user_data = user_data;
    op->handle = handle;
    op->aux_handle = aux_handle;
    op->kind = kind;
    op->state = RT_OS_OP_ST_SUBMITTED;
    op->op_flags = 0u;
    op->sys_extra = 0;
    op->deadline_ns = deadline_ns;
    op->result = -1;
    op->err_code = (uint32_t)RT_OS_OK;
    op->raw_os_err = 0;
    op->cqe_flags = RT_OS_CQE_F_NONE;
}

static inline void
rt_os_poll_complete(rt_os_ring* ring, rt_os_op* op, int64_t result, rt_os_err err, int raw_os_err, uint32_t cqe_flags) {
    rt_os_poll_scratch* sc = rt_os_op_scratch(op);
    if (sc->heap_idx >= 0) rt_os_timer_heap_remove(&ring->timers, op);
    if (op->state == RT_OS_OP_ST_SUBMITTED && ring->active_ops > 0u) ring->active_ops--;
    op->result = result;
    op->err_code = (uint32_t)err;
    op->raw_os_err = raw_os_err;
    op->cqe_flags = cqe_flags;
    op->state = RT_OS_OP_ST_COMPLETED;
    sc->prev = ring->done_tail;
    sc->next = NULL;
    sc->in_completed_q = 1u;
    if (ring->done_tail != NULL) rt_os_op_scratch(ring->done_tail)->next = op;
    else ring->done_head = op;
    ring->done_tail = op;
}

static inline rt_os_err
rt_os_poll_sync_slot(rt_os_ring* ring, rt_os_slot* s, rt_os_handle h) {
    short ev = 0;
    if (s->rq_head != NULL) ev |= POLLIN;
    if (s->wq_head != NULL) ev |= POLLOUT;
    if (ev == 0) {
        if (s->poll_idx >= 1) {
            uint32_t idx = (uint32_t)s->poll_idx;
            uint32_t last = ring->nfds - 1u;
            if (idx != last) {
                rt_os_handle moved_h = ring->pfd_handles[last];
                ring->pfds[idx] = ring->pfds[last];
                ring->pfd_handles[idx] = moved_h;
                if (moved_h == RT_OS_POLL_STDIN_TAG) {
                    ring->stdin_slot.poll_idx = (int32_t)idx;
                } else {
                    uint32_t m_idx = rt_os_handle_slot(moved_h);
                    if (m_idx < ring->slots->used_high) {
                        ring->slots->entries[m_idx].poll_idx = (int32_t)idx;
                    }
                }
            }
            ring->nfds = last;
            s->poll_idx = -1;
        }
        return RT_OS_OK;
    }
    if (s->poll_idx < 1) {
        if (ring->nfds >= ring->pfds_cap) {
            uint32_t nc = ring->pfds_cap > 0u ? ring->pfds_cap * 2u : 64u;
            struct pollfd* np = (struct pollfd*)realloc(ring->pfds, (size_t)nc * sizeof(struct pollfd));
            rt_os_handle* nh;
            if (np == NULL) return RT_OS_ERR_NOMEM;
            ring->pfds = np;
            nh = (rt_os_handle*)realloc(ring->pfd_handles, (size_t)nc * sizeof(rt_os_handle));
            if (nh == NULL) return RT_OS_ERR_NOMEM;
            ring->pfd_handles = nh;
            ring->pfds_cap = nc;
        }
        s->poll_idx = (int32_t)ring->nfds;
        ring->pfds[ring->nfds].fd = (int)s->os_fd;
        ring->pfds[ring->nfds].events = ev;
        ring->pfds[ring->nfds].revents = 0;
        ring->pfd_handles[ring->nfds] = h;
        ring->nfds++;
    } else {
        ring->pfds[s->poll_idx].events = ev;
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_poll_park(rt_os_ring* ring, rt_os_slot* s, rt_os_handle h, rt_os_op* op, uint8_t dir) {
    rt_os_err err;
    if (dir == 1u) rt_os_slot_q_push(&s->rq_head, &s->rq_tail, op, 1u);
    else rt_os_slot_q_push(&s->wq_head, &s->wq_tail, op, 2u);
    s->inflight++;
    err = rt_os_poll_sync_slot(ring, s, h);
    if (err != RT_OS_OK) {
        if (dir == 1u) rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
        else rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
        if (s->inflight > 0u) s->inflight--;
        return err;
    }
    if (op->deadline_ns != RT_OS_DEADLINE_NONE) {
        err = rt_os_timer_heap_push(&ring->timers, op);
        if (err != RT_OS_OK) {
            if (dir == 1u) rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
            else rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
            if (s->inflight > 0u) s->inflight--;
            (void)rt_os_poll_sync_slot(ring, s, h);
            return err;
        }
    }
    return RT_OS_OK;
}

/* ---- Ring lifecycle, wait, wake, cancellation ---- */

static inline const char*
rt_os_backend_name(const rt_os_ring* ring) {
    (void)ring;
    return "portable-poll";
}

static inline rt_os_err
rt_os_ring_init(rt_os_ring* ring, uint32_t capacity_hint) {
    rt_os_err err;
    uint32_t cap = capacity_hint > 64u ? capacity_hint : 64u;
    if (ring == NULL) return RT_OS_ERR_INVALID;
    memset(ring, 0, sizeof(*ring));
    ring->wake_pipe[0] = -1;
    ring->wake_pipe[1] = -1;
    ring->stdin_slot.os_fd = 0;
    ring->stdin_slot.gen = 1u;
    ring->stdin_slot.flags = RT_OS_HFLAG_ACTIVE | RT_OS_HFLAG_IS_STDIN;
    ring->stdin_slot.poll_idx = -1;
    ring->stdin_slot.next_free = -1;

    err = rt_os_slot_table_init(&rt_os_slots, capacity_hint);
    if (err != RT_OS_OK) return err;
    ring->slots = &rt_os_slots;

    if (pipe(ring->wake_pipe) != 0) {
        err = rt_os_poll_errno_map(errno);
        return err;
    }
    rt_os_poll_set_nonblock_cloexec(ring->wake_pipe[0]);
    rt_os_poll_set_nonblock_cloexec(ring->wake_pipe[1]);

    ring->pfds = (struct pollfd*)calloc((size_t)cap, sizeof(struct pollfd));
    ring->pfd_handles = (rt_os_handle*)calloc((size_t)cap, sizeof(rt_os_handle));
    if (ring->pfds == NULL || ring->pfd_handles == NULL) {
        free(ring->pfds);
        free(ring->pfd_handles);
        close(ring->wake_pipe[0]);
        close(ring->wake_pipe[1]);
        ring->pfds = NULL;
        ring->pfd_handles = NULL;
        ring->wake_pipe[0] = -1;
        ring->wake_pipe[1] = -1;
        return RT_OS_ERR_NOMEM;
    }
    ring->pfds_cap = cap;
    ring->pfds[0].fd = ring->wake_pipe[0];
    ring->pfds[0].events = POLLIN;
    ring->pfds[0].revents = 0;
    ring->pfd_handles[0] = RT_OS_INVALID_HANDLE;
    ring->nfds = 1u;
    return RT_OS_OK;
}

static inline void
rt_os_poll_cancel_slot_queues(rt_os_ring* ring, rt_os_slot* s) {
    while (s->rq_head != NULL) {
        rt_os_op* op = s->rq_head;
        rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
        if (s->inflight > 0u) s->inflight--;
        rt_os_poll_complete(ring, op, -1, RT_OS_ERR_CANCELED, 0, RT_OS_CQE_F_NONE);
    }
    while (s->wq_head != NULL) {
        rt_os_op* op = s->wq_head;
        rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
        if (s->inflight > 0u) s->inflight--;
        rt_os_poll_complete(ring, op, -1, RT_OS_ERR_CANCELED, 0, RT_OS_CQE_F_NONE);
    }
}

static inline void
rt_os_ring_destroy(rt_os_ring* ring) {
    uint32_t i;
    if (ring == NULL) return;
    rt_os_poll_cancel_slot_queues(ring, &ring->stdin_slot);
    if (ring->slots != NULL && ring->slots->entries != NULL) {
        for (i = 0u; i < ring->slots->used_high; i++) {
            rt_os_slot* s = &ring->slots->entries[i];
            if ((s->flags & RT_OS_HFLAG_ACTIVE) != 0u) {
                rt_os_poll_cancel_slot_queues(ring, s);
                if (s->os_fd >= 0) (void)close((int)s->os_fd);
                rt_os_slot_free(ring->slots, i);
            }
        }
        rt_os_slot_table_destroy(ring->slots);
    }
    while (ring->timers.len > 0u) {
        rt_os_op* op = rt_os_timer_heap_pop(&ring->timers);
        if (op != NULL && op->state == RT_OS_OP_ST_SUBMITTED) {
            rt_os_poll_complete(ring, op, -1, RT_OS_ERR_CANCELED, 0, RT_OS_CQE_F_NONE);
        }
    }
    free(ring->timers.items);
    free(ring->pfds);
    free(ring->pfd_handles);
    if (ring->wake_pipe[0] >= 0) (void)close(ring->wake_pipe[0]);
    if (ring->wake_pipe[1] >= 0) (void)close(ring->wake_pipe[1]);
    memset(ring, 0, sizeof(*ring));
    ring->wake_pipe[0] = -1;
    ring->wake_pipe[1] = -1;
    ring->stdin_slot.poll_idx = -1;
}

static inline rt_os_err
rt_os_ring_wake(rt_os_ring* ring) {
    char b = 'w';
    ssize_t w;
    if (ring == NULL || ring->wake_pipe[1] < 0) return RT_OS_ERR_INVALID;
    do {
        w = write(ring->wake_pipe[1], &b, 1u);
    } while (w < 0 && errno == EINTR);
    if (w < 0 && errno != EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
        && errno != EWOULDBLOCK
#endif
    ) {
        return rt_os_poll_errno_map(errno);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_op_cancel(rt_os_ring* ring, rt_os_op* op) {
    rt_os_poll_scratch* sc;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    if (op->state != RT_OS_OP_ST_SUBMITTED) return RT_OS_OK;
    sc = rt_os_op_scratch(op);
    if (op->kind == RT_OS_OP_TIMER) {
        rt_os_timer_heap_remove(&ring->timers, op);
        rt_os_poll_complete(ring, op, -1, RT_OS_ERR_CANCELED, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    if (op->kind == RT_OS_OP_STDIN_READ) {
        if (sc->dir == 1u) {
            rt_os_slot_q_unlink(&ring->stdin_slot.rq_head, &ring->stdin_slot.rq_tail, op);
            if (ring->stdin_slot.inflight > 0u) ring->stdin_slot.inflight--;
            (void)rt_os_poll_sync_slot(ring, &ring->stdin_slot, RT_OS_POLL_STDIN_TAG);
        }
        rt_os_poll_complete(ring, op, -1, RT_OS_ERR_CANCELED, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    if (ring->slots != NULL && ring->slots->entries != NULL && op->handle >= 0) {
        uint32_t idx = rt_os_handle_slot(op->handle);
        uint32_t gen = rt_os_handle_gen(op->handle);
        if (idx < ring->slots->used_high) {
            rt_os_slot* s = &ring->slots->entries[idx];
            if ((s->flags & RT_OS_HFLAG_ACTIVE) != 0u && s->gen == gen) {
                if (sc->dir == 1u) rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
                else if (sc->dir == 2u) rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
                if (s->inflight > 0u) s->inflight--;
                (void)rt_os_poll_sync_slot(ring, s, op->handle);
                if (op->kind == RT_OS_OP_CONNECT) {
                    if (s->os_fd >= 0) (void)close((int)s->os_fd);
                    rt_os_slot_free(ring->slots, idx);
                }
            }
        }
    }
    rt_os_poll_complete(ring, op, -1, RT_OS_ERR_CANCELED, 0, RT_OS_CQE_F_NONE);
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_close(rt_os_ring* ring, rt_os_handle h) {
    rt_os_slot_table* tbl = (ring != NULL && ring->slots != NULL) ? ring->slots : &rt_os_slots;
    rt_os_slot* s = rt_os_slot_lookup(tbl, h);
    uint32_t idx;
    if (s == NULL) return RT_OS_ERR_STALE;
    idx = rt_os_handle_slot(h);
    s->flags |= RT_OS_HFLAG_CLOSING;
    if (ring != NULL) {
        rt_os_poll_cancel_slot_queues(ring, s);
        (void)rt_os_poll_sync_slot(ring, s, h);
    }
    if (s->os_fd >= 0) (void)close((int)s->os_fd);
    rt_os_slot_free(tbl, idx);
    return RT_OS_OK;
}

/* ---- Step helpers for parked operations ---- */

static inline void
rt_os_poll_step_read_slot(rt_os_ring* ring, rt_os_slot* s, rt_os_handle h) {
    while (s->rq_head != NULL) {
        rt_os_op* op = s->rq_head;
        if (op->kind == RT_OS_OP_ACCEPT) {
            int cfd;
            rt_os_handle new_h = RT_OS_INVALID_HANDLE;
            rt_os_err err;
            do {
                cfd = accept((int)s->os_fd, NULL, NULL);
            } while (cfd < 0 && errno == EINTR);
            if (cfd < 0) {
                int e = errno;
                if (e == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
                    || e == EWOULDBLOCK
#endif
                ) {
                    break;
                }
                rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
                if (s->inflight > 0u) s->inflight--;
                rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
                continue;
            }
            rt_os_poll_set_nonblock_cloexec(cfd);
            rt_os_poll_set_sockopts(cfd, 1);
            err = rt_os_slot_alloc(ring->slots, (intptr_t)cfd, RT_OS_HFLAG_IS_SOCKET | RT_OS_HFLAG_NONBLOCK, &new_h);
            /* Re-lookup s because rt_os_slot_alloc may realloc ring->slots->entries. */
            s = &ring->slots->entries[rt_os_handle_slot(h)];
            rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
            if (s->inflight > 0u) s->inflight--;
            if (err != RT_OS_OK) {
                (void)close(cfd);
                rt_os_poll_complete(ring, op, -1, err, 0, RT_OS_CQE_F_NONE);
            } else {
                rt_os_poll_complete(ring, op, (int64_t)new_h, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
            }
        } else {
            ssize_t r;
            do {
                r = read((int)s->os_fd, op->u.io.buf, op->u.io.len);
            } while (r < 0 && errno == EINTR);
            if (r < 0) {
                int e = errno;
                if (e == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
                    || e == EWOULDBLOCK
#endif
                ) {
                    break;
                }
                rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
                if (s->inflight > 0u) s->inflight--;
                rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
                continue;
            }
            rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
            if (s->inflight > 0u) s->inflight--;
            rt_os_poll_complete(ring, op, (int64_t)r, RT_OS_OK, 0, r == 0 ? RT_OS_CQE_F_EOF : RT_OS_CQE_F_NONE);
        }
    }
    (void)rt_os_poll_sync_slot(ring, s, h);
}

static inline int
rt_os_poll_run_sendfile_chunks(rt_os_ring* ring, rt_os_slot* s, rt_os_slot* fs, rt_os_op* op, int* parked_out) {
    unsigned char buf[65536];
    *parked_out = 0;
    while (op->u.sendfile.transferred < op->u.sendfile.len) {
        size_t rem = op->u.sendfile.len - op->u.sendfile.transferred;
        size_t want = rem < sizeof(buf) ? rem : sizeof(buf);
        ssize_t r;
        size_t off_in_buf = 0u;
        do {
            r = pread((int)fs->os_fd, buf, want, (off_t)(op->u.sendfile.offset + (int64_t)op->u.sendfile.transferred));
        } while (r < 0 && errno == EINTR);
        if (r < 0) {
            int e = errno;
            if (op->u.sendfile.transferred > 0u) {
                rt_os_poll_complete(ring, op, (int64_t)op->u.sendfile.transferred, RT_OS_OK, 0, RT_OS_CQE_F_ZC_FALLBACK);
            } else {
                rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_ZC_FALLBACK);
            }
            return 1;
        }
        if (r == 0) {
            rt_os_poll_complete(ring, op, (int64_t)op->u.sendfile.transferred, RT_OS_OK, 0, RT_OS_CQE_F_ZC_FALLBACK);
            return 1;
        }
        while (off_in_buf < (size_t)r) {
            ssize_t w;
            do {
                w = rt_os_poll_sock_write((int)s->os_fd, s->flags, buf + off_in_buf, (size_t)r - off_in_buf);
            } while (w < 0 && errno == EINTR);
            if (w < 0) {
                int e = errno;
                if (e == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
                    || e == EWOULDBLOCK
#endif
                ) {
                    if (op->u.sendfile.transferred > 0u) {
                        rt_os_poll_complete(ring, op, (int64_t)op->u.sendfile.transferred, RT_OS_OK, 0, RT_OS_CQE_F_ZC_FALLBACK);
                        return 1;
                    }
                    *parked_out = 1;
                    return 0;
                }
                if (op->u.sendfile.transferred > 0u) {
                    rt_os_poll_complete(ring, op, (int64_t)op->u.sendfile.transferred, RT_OS_OK, 0, RT_OS_CQE_F_ZC_FALLBACK);
                } else {
                    rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_ZC_FALLBACK);
                }
                return 1;
            }
            off_in_buf += (size_t)w;
            op->u.sendfile.transferred += (size_t)w;
        }
    }
    rt_os_poll_complete(ring, op, (int64_t)op->u.sendfile.transferred, RT_OS_OK, 0, RT_OS_CQE_F_ZC_FALLBACK);
    return 1;
}

static inline void
rt_os_poll_step_write_slot(rt_os_ring* ring, rt_os_slot* s, rt_os_handle h) {
    while (s->wq_head != NULL) {
        rt_os_op* op = s->wq_head;
        if (op->kind == RT_OS_OP_CONNECT) {
            int so_err = 0;
            socklen_t el = (socklen_t)sizeof(so_err);
            int grc = getsockopt((int)s->os_fd, SOL_SOCKET, SO_ERROR, &so_err, &el);
            int real_err = (grc != 0) ? errno : so_err;
            rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
            if (s->inflight > 0u) s->inflight--;
            (void)rt_os_poll_sync_slot(ring, s, h);
            if (real_err != 0) {
                (void)close((int)s->os_fd);
                rt_os_slot_free(ring->slots, rt_os_handle_slot(h));
                rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(real_err), real_err, RT_OS_CQE_F_NONE);
            } else {
                rt_os_poll_complete(ring, op, (int64_t)h, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
            }
            return;
        } else if (op->kind == RT_OS_OP_SENDFILE) {
            rt_os_slot* fs = rt_os_slot_lookup(ring->slots, op->aux_handle);
            int parked = 0;
            if (fs == NULL) {
                rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
                if (s->inflight > 0u) s->inflight--;
                rt_os_poll_complete(ring, op, -1, RT_OS_ERR_STALE, 0, RT_OS_CQE_F_ZC_FALLBACK);
                continue;
            }
            (void)rt_os_poll_run_sendfile_chunks(ring, s, fs, op, &parked);
            if (parked) break;
            rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
            if (s->inflight > 0u) s->inflight--;
        } else {
            ssize_t w;
            do {
                w = rt_os_poll_sock_write((int)s->os_fd, s->flags, op->u.wio.buf, op->u.wio.len);
            } while (w < 0 && errno == EINTR);
            if (w < 0) {
                int e = errno;
                if (e == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
                    || e == EWOULDBLOCK
#endif
                ) {
                    break;
                }
                rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
                if (s->inflight > 0u) s->inflight--;
                rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
                continue;
            }
            rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
            if (s->inflight > 0u) s->inflight--;
            rt_os_poll_complete(ring, op, (int64_t)w, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        }
    }
    (void)rt_os_poll_sync_slot(ring, s, h);
}

static inline void
rt_os_poll_sweep_timers(rt_os_ring* ring, uint64_t now) {
    while (ring->timers.len > 0u && ring->timers.items[0]->deadline_ns <= now) {
        rt_os_op* op = rt_os_timer_heap_pop(&ring->timers);
        if (op == NULL || op->state != RT_OS_OP_ST_SUBMITTED) continue;
        if (op->kind == RT_OS_OP_TIMER) {
            rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        } else if (op->kind == RT_OS_OP_STDIN_READ) {
            rt_os_poll_scratch* sc = rt_os_op_scratch(op);
            if (sc->dir == 1u) {
                rt_os_slot_q_unlink(&ring->stdin_slot.rq_head, &ring->stdin_slot.rq_tail, op);
                if (ring->stdin_slot.inflight > 0u) ring->stdin_slot.inflight--;
                (void)rt_os_poll_sync_slot(ring, &ring->stdin_slot, RT_OS_POLL_STDIN_TAG);
            }
            rt_os_poll_complete(ring, op, -1, RT_OS_ERR_TIMED_OUT, 0, RT_OS_CQE_F_NONE);
        } else {
            rt_os_poll_scratch* sc = rt_os_op_scratch(op);
            uint32_t idx = rt_os_handle_slot(op->handle);
            if (idx < ring->slots->used_high) {
                rt_os_slot* s = &ring->slots->entries[idx];
                if ((s->flags & RT_OS_HFLAG_ACTIVE) != 0u && s->gen == rt_os_handle_gen(op->handle)) {
                    if (sc->dir == 1u) rt_os_slot_q_unlink(&s->rq_head, &s->rq_tail, op);
                    else if (sc->dir == 2u) rt_os_slot_q_unlink(&s->wq_head, &s->wq_tail, op);
                    if (s->inflight > 0u) s->inflight--;
                    (void)rt_os_poll_sync_slot(ring, s, op->handle);
                    if (op->kind == RT_OS_OP_CONNECT) {
                        if (s->os_fd >= 0) (void)close((int)s->os_fd);
                        rt_os_slot_free(ring->slots, idx);
                    }
                }
            }
            rt_os_poll_complete(ring, op, -1, RT_OS_ERR_TIMED_OUT, 0, RT_OS_CQE_F_NONE);
        }
    }
}

static inline int
rt_os_poll_drain_done(rt_os_ring* ring, rt_os_cqe* cqes_out, uint32_t max_cqes) {
    uint32_t count = 0u;
    while (count < max_cqes && ring->done_head != NULL) {
        rt_os_op* op = ring->done_head;
        rt_os_poll_scratch* sc = rt_os_op_scratch(op);
        ring->done_head = sc->next;
        if (ring->done_head != NULL) rt_os_op_scratch(ring->done_head)->prev = NULL;
        else ring->done_tail = NULL;
        sc->prev = NULL;
        sc->next = NULL;
        sc->in_completed_q = 0u;
        op->state = RT_OS_OP_ST_REAPED;
        cqes_out[count].user_data = op->user_data;
        cqes_out[count].result = op->result;
        cqes_out[count].err_code = (rt_os_err)op->err_code;
        cqes_out[count].flags = op->cqe_flags;
        count++;
    }
    return (int)count;
}

static inline void
rt_os_poll_process_ready(rt_os_ring* ring, int* woke_out) {
    uint32_t i;
    *woke_out = 0;
    if ((ring->pfds[0].revents & POLLIN) != 0) {
        char dump[64];
        while (read(ring->wake_pipe[0], dump, sizeof(dump)) > 0) {
        }
        ring->pfds[0].revents = 0;
        *woke_out = 1;
    }
    /* Iterate backwards so O(1) swap-with-last removal of pfds[i] never skips an unprocessed slot. */
    for (i = ring->nfds; i > 1u; ) {
        short rev;
        rt_os_handle h;
        i--;
        rev = ring->pfds[i].revents;
        if (rev == 0) continue;
        ring->pfds[i].revents = 0;
        h = ring->pfd_handles[i];
        if (h == RT_OS_POLL_STDIN_TAG) {
            if ((rev & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) != 0) {
                rt_os_poll_step_read_slot(ring, &ring->stdin_slot, RT_OS_POLL_STDIN_TAG);
            }
        } else {
            rt_os_slot* s = rt_os_slot_lookup(ring->slots, h);
            if (s == NULL) continue;
            if ((rev & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) != 0 && s->rq_head != NULL) {
                rt_os_poll_step_read_slot(ring, s, h);
                s = rt_os_slot_lookup(ring->slots, h);
            }
            if (s != NULL && (rev & (POLLOUT | POLLHUP | POLLERR | POLLNVAL)) != 0 && s->wq_head != NULL) {
                rt_os_poll_step_write_slot(ring, s, h);
            }
        }
    }
}

static inline int
rt_os_ring_wait(rt_os_ring* ring, rt_os_cqe* cqes_out, uint32_t max_cqes, int64_t timeout_ns, rt_os_err* err_out) {
    uint64_t now, end_ns = 0u;
    if (err_out != NULL) *err_out = RT_OS_OK;
    if (ring == NULL || (max_cqes > 0u && cqes_out == NULL)) {
        if (err_out != NULL) *err_out = RT_OS_ERR_INVALID;
        return -1;
    }
    now = rt_os_monotonic_ns();
    rt_os_poll_sweep_timers(ring, now);
    if (ring->done_head != NULL) {
        return rt_os_poll_drain_done(ring, cqes_out, max_cqes);
    }
    if (timeout_ns == 0) {
        int pr = poll(ring->pfds, (nfds_t)ring->nfds, 0);
        if (pr < 0) {
            if (err_out != NULL) *err_out = rt_os_poll_errno_map(errno);
            return -1;
        }
        if (pr > 0) {
            int woke = 0;
            rt_os_poll_process_ready(ring, &woke);
        }
        rt_os_poll_sweep_timers(ring, rt_os_monotonic_ns());
        return rt_os_poll_drain_done(ring, cqes_out, max_cqes);
    }
    if (timeout_ns > 0) {
        uint64_t add = (uint64_t)timeout_ns;
        end_ns = (UINT64_MAX - now < add) ? UINT64_MAX : (now + add);
    }
    while (ring->done_head == NULL) {
        uint64_t next_ns = (timeout_ns < 0) ? UINT64_MAX : end_ns;
        int poll_ms, pr, woke = 0;
        if (ring->timers.len > 0u && ring->timers.items[0]->deadline_ns < next_ns) {
            next_ns = ring->timers.items[0]->deadline_ns;
        }
        if (next_ns == UINT64_MAX) {
            poll_ms = -1;
        } else if (next_ns <= now) {
            poll_ms = 0;
        } else {
            uint64_t diff = next_ns - now;
            uint64_t ms = (diff + 999999ULL) / 1000000ULL;
            poll_ms = (ms > 2147483647ULL) ? 2147483647 : (int)ms;
        }
        pr = poll(ring->pfds, (nfds_t)ring->nfds, poll_ms);
        if (pr < 0) {
            if (err_out != NULL) *err_out = rt_os_poll_errno_map(errno);
            return -1;
        }
        if (pr > 0) rt_os_poll_process_ready(ring, &woke);
        now = rt_os_monotonic_ns();
        rt_os_poll_sweep_timers(ring, now);
        if (ring->done_head != NULL || woke) break;
        if (timeout_ns > 0 && now >= end_ns) break;
    }
    return rt_os_poll_drain_done(ring, cqes_out, max_cqes);
}

/* ---- TCP, socket, stdin, and pipe operations ---- */

static inline rt_os_err
rt_os_ip4_parse(const char* dotted_quad, uint32_t* addr_be_out) {
    struct in_addr in;
    if (dotted_quad == NULL || addr_be_out == NULL) return RT_OS_ERR_INVALID;
    if (inet_pton(AF_INET, dotted_quad, &in) != 1) return RT_OS_ERR_INVALID;
    *addr_be_out = in.s_addr;
    return RT_OS_OK;
}

static inline uint32_t
rt_os_ip4_loopback(void) {
    return htonl(INADDR_LOOPBACK);
}

static inline rt_os_err
rt_os_tcp_listen(rt_os_ring* ring, uint32_t addr_be, uint16_t port, uint32_t backlog, rt_os_handle* listener_out) {
    int fd, one = 1;
    struct sockaddr_in a;
    rt_os_err err;
    uint32_t bl = backlog > 0u ? backlog : 128u;
    if (ring == NULL || listener_out == NULL) return RT_OS_ERR_INVALID;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return rt_os_poll_errno_map(errno);
    (void)setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, (socklen_t)sizeof(one));
    rt_os_poll_set_sockopts(fd, 0);
    memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET;
    a.sin_port = htons(port);
    a.sin_addr.s_addr = addr_be;
    if (bind(fd, (struct sockaddr*)&a, (socklen_t)sizeof(a)) != 0 || listen(fd, (int)bl) != 0) {
        err = rt_os_poll_errno_map(errno);
        (void)close(fd);
        return err;
    }
    rt_os_poll_set_nonblock_cloexec(fd);
    err = rt_os_slot_alloc(ring->slots, (intptr_t)fd, RT_OS_HFLAG_IS_SOCKET | RT_OS_HFLAG_NONBLOCK, listener_out);
    if (err != RT_OS_OK) (void)close(fd);
    return err;
}

static inline rt_os_err
rt_os_submit_accept(rt_os_ring* ring, rt_os_op* op, rt_os_handle listener, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    rt_os_slot* s;
    int cfd;
    rt_os_err err;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, listener);
    if (s == NULL) return RT_OS_ERR_STALE;
    rt_os_poll_op_init(op, RT_OS_OP_ACCEPT, listener, RT_OS_INVALID_HANDLE, deadline_ns, user_data);
    ring->active_ops++;
    do {
        cfd = accept((int)s->os_fd, NULL, NULL);
    } while (cfd < 0 && errno == EINTR);
    if (cfd >= 0) {
        rt_os_handle new_h = RT_OS_INVALID_HANDLE;
        rt_os_poll_set_nonblock_cloexec(cfd);
        rt_os_poll_set_sockopts(cfd, 1);
        err = rt_os_slot_alloc(ring->slots, (intptr_t)cfd, RT_OS_HFLAG_IS_SOCKET | RT_OS_HFLAG_NONBLOCK, &new_h);
        /* Re-lookup s if needed after rt_os_slot_alloc (may realloc). */
        s = rt_os_slot_lookup(ring->slots, listener);
        (void)s;
        if (err != RT_OS_OK) {
            (void)close(cfd);
            rt_os_poll_complete(ring, op, -1, err, 0, RT_OS_CQE_F_NONE);
        } else {
            rt_os_poll_complete(ring, op, (int64_t)new_h, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        }
        return RT_OS_OK;
    }
    if (errno == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
        || errno == EWOULDBLOCK
#endif
    ) {
        err = rt_os_poll_park(ring, s, listener, op, 1u);
        if (err != RT_OS_OK) {
            if (ring->active_ops > 0u) ring->active_ops--;
            op->state = RT_OS_OP_ST_IDLE;
            return err;
        }
        return RT_OS_OK;
    }
    {
        int e = errno;
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_connect(rt_os_ring* ring, rt_os_op* op, uint32_t addr_be, uint16_t port, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    int fd, rc;
    struct sockaddr_in a;
    rt_os_handle h = RT_OS_INVALID_HANDLE;
    rt_os_slot* s;
    rt_os_err err;
    if (ring == NULL || op == NULL || port == 0u) return RT_OS_ERR_INVALID;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return rt_os_poll_errno_map(errno);
    rt_os_poll_set_nonblock_cloexec(fd);
    rt_os_poll_set_sockopts(fd, 1);
    err = rt_os_slot_alloc(ring->slots, (intptr_t)fd, RT_OS_HFLAG_IS_SOCKET | RT_OS_HFLAG_NONBLOCK, &h);
    if (err != RT_OS_OK) {
        (void)close(fd);
        return err;
    }
    rt_os_poll_op_init(op, RT_OS_OP_CONNECT, h, h, deadline_ns, user_data);
    op->u.connect.addr_be = addr_be;
    op->u.connect.port = port;
    ring->active_ops++;
    memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET;
    a.sin_port = htons(port);
    a.sin_addr.s_addr = addr_be;
    rc = connect(fd, (struct sockaddr*)&a, (socklen_t)sizeof(a));
    if (rc == 0) {
        rt_os_poll_complete(ring, op, (int64_t)h, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    if (errno == EINPROGRESS || errno == EINTR) {
        s = rt_os_slot_lookup(ring->slots, h);
        err = rt_os_poll_park(ring, s, h, op, 2u);
        if (err != RT_OS_OK) {
            if (ring->active_ops > 0u) ring->active_ops--;
            op->state = RT_OS_OP_ST_IDLE;
            (void)close(fd);
            rt_os_slot_free(ring->slots, rt_os_handle_slot(h));
            return err;
        }
        return RT_OS_OK;
    }
    {
        int e = errno;
        (void)close(fd);
        rt_os_slot_free(ring->slots, rt_os_handle_slot(h));
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_recv(rt_os_ring* ring, rt_os_op* op, rt_os_handle stream, uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    rt_os_slot* s;
    ssize_t r;
    rt_os_err err;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, stream);
    if (s == NULL) return RT_OS_ERR_STALE;
    if (len > 0u && buf == NULL) return RT_OS_ERR_INVALID;
    rt_os_poll_op_init(op, RT_OS_OP_RECV, stream, RT_OS_INVALID_HANDLE, deadline_ns, user_data);
    op->u.io.buf = buf;
    op->u.io.len = len;
    op->u.io.offset = 0;
    ring->active_ops++;
    if (len == 0u) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    do {
        r = read((int)s->os_fd, buf, len);
    } while (r < 0 && errno == EINTR);
    if (r >= 0) {
        rt_os_poll_complete(ring, op, (int64_t)r, RT_OS_OK, 0, r == 0 ? RT_OS_CQE_F_EOF : RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    if (errno == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
        || errno == EWOULDBLOCK
#endif
    ) {
        err = rt_os_poll_park(ring, s, stream, op, 1u);
        if (err != RT_OS_OK) {
            if (ring->active_ops > 0u) ring->active_ops--;
            op->state = RT_OS_OP_ST_IDLE;
            return err;
        }
        return RT_OS_OK;
    }
    {
        int e = errno;
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_send(rt_os_ring* ring, rt_os_op* op, rt_os_handle stream, const uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    rt_os_slot* s;
    ssize_t w;
    rt_os_err err;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, stream);
    if (s == NULL) return RT_OS_ERR_STALE;
    if (len > 0u && buf == NULL) return RT_OS_ERR_INVALID;
    rt_os_poll_op_init(op, RT_OS_OP_SEND, stream, RT_OS_INVALID_HANDLE, deadline_ns, user_data);
    op->u.wio.buf = buf;
    op->u.wio.len = len;
    op->u.wio.offset = 0;
    ring->active_ops++;
    if (len == 0u) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    do {
        w = rt_os_poll_sock_write((int)s->os_fd, s->flags, buf, len);
    } while (w < 0 && errno == EINTR);
    if (w >= 0) {
        rt_os_poll_complete(ring, op, (int64_t)w, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    if (errno == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
        || errno == EWOULDBLOCK
#endif
    ) {
        err = rt_os_poll_park(ring, s, stream, op, 2u);
        if (err != RT_OS_OK) {
            if (ring->active_ops > 0u) ring->active_ops--;
            op->state = RT_OS_OP_ST_IDLE;
            return err;
        }
        return RT_OS_OK;
    }
    {
        int e = errno;
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_sendfile(rt_os_ring* ring, rt_os_op* op, rt_os_handle sock, rt_os_handle file, int64_t offset, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    rt_os_slot* s;
    rt_os_slot* fs;
    int parked = 0;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, sock);
    fs = rt_os_slot_lookup(ring->slots, file);
    if (s == NULL || fs == NULL) return RT_OS_ERR_STALE;
    if (offset < 0) return RT_OS_ERR_INVALID;
    rt_os_poll_op_init(op, RT_OS_OP_SENDFILE, sock, file, deadline_ns, user_data);
    op->u.sendfile.offset = offset;
    op->u.sendfile.len = len;
    op->u.sendfile.transferred = 0u;
    ring->active_ops++;
    if (len == 0u) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_ZC_FALLBACK);
        return RT_OS_OK;
    }
    (void)rt_os_poll_run_sendfile_chunks(ring, s, fs, op, &parked);
    if (parked) {
        rt_os_err err = rt_os_poll_park(ring, s, sock, op, 2u);
        if (err != RT_OS_OK) {
            if (ring->active_ops > 0u) ring->active_ops--;
            op->state = RT_OS_OP_ST_IDLE;
            return err;
        }
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_tcp_shutdown(rt_os_ring* ring, rt_os_handle stream, int how) {
    rt_os_slot_table* tbl = (ring != NULL && ring->slots != NULL) ? ring->slots : &rt_os_slots;
    rt_os_slot* s = rt_os_slot_lookup(tbl, stream);
    int phow;
    if (s == NULL) return RT_OS_ERR_STALE;
    if (how == RT_OS_SHUT_RD) phow = SHUT_RD;
    else if (how == RT_OS_SHUT_WR) phow = SHUT_WR;
    else if (how == RT_OS_SHUT_RDWR) phow = SHUT_RDWR;
    else return RT_OS_ERR_INVALID;
    if (shutdown((int)s->os_fd, phow) != 0) return rt_os_poll_errno_map(errno);
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_tcp_peer_ip4(rt_os_handle stream, int64_t* ip4_out) {
    rt_os_slot* s;
    struct sockaddr_in a;
    socklen_t n = (socklen_t)sizeof(a);
    if (ip4_out == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(&rt_os_slots, stream);
    if (s == NULL) return RT_OS_ERR_STALE;
    memset(&a, 0, sizeof(a));
    if (getpeername((int)s->os_fd, (struct sockaddr*)&a, &n) != 0) return rt_os_poll_errno_map(errno);
    if (a.sin_family != AF_INET) return RT_OS_ERR_INVALID;
    *ip4_out = (int64_t)ntohl(a.sin_addr.s_addr);
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_tcp_local_port(rt_os_handle sock, int64_t* port_out) {
    rt_os_slot* s;
    struct sockaddr_in a;
    socklen_t n = (socklen_t)sizeof(a);
    if (port_out == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(&rt_os_slots, sock);
    if (s == NULL) return RT_OS_ERR_STALE;
    memset(&a, 0, sizeof(a));
    if (getsockname((int)s->os_fd, (struct sockaddr*)&a, &n) != 0) return rt_os_poll_errno_map(errno);
    if (a.sin_family != AF_INET) return RT_OS_ERR_INVALID;
    *port_out = (int64_t)ntohs(a.sin_port);
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_stdin_read(rt_os_ring* ring, rt_os_op* op, uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    struct pollfd p;
    int pr;
    rt_os_err err;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    if (len > 0u && buf == NULL) return RT_OS_ERR_INVALID;
    /* Never set O_NONBLOCK on fd 0 (shared with parent shell). */
    rt_os_poll_op_init(op, RT_OS_OP_STDIN_READ, RT_OS_INVALID_HANDLE, RT_OS_INVALID_HANDLE, deadline_ns, user_data);
    op->u.io.buf = buf;
    op->u.io.len = len;
    op->u.io.offset = 0;
    ring->active_ops++;
    if (len == 0u) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    p.fd = 0;
    p.events = POLLIN;
    p.revents = 0;
    do {
        pr = poll(&p, 1, 0);
    } while (pr < 0 && errno == EINTR);
    if (pr == 0) {
        int fl = fcntl(0, F_GETFL);
        if (fl >= 0 && (fl & O_ACCMODE) == O_WRONLY) pr = 1;
    }
    if (pr != 0) {
        ssize_t r;
        do {
            r = read(0, buf, len);
        } while (r < 0 && errno == EINTR);
        if (r >= 0) {
            rt_os_poll_complete(ring, op, (int64_t)r, RT_OS_OK, 0, r == 0 ? RT_OS_CQE_F_EOF : RT_OS_CQE_F_NONE);
            return RT_OS_OK;
        }
        if (errno != EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
            && errno != EWOULDBLOCK
#endif
        ) {
            int e = errno;
            rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
            return RT_OS_OK;
        }
    }
    err = rt_os_poll_park(ring, &ring->stdin_slot, RT_OS_POLL_STDIN_TAG, op, 1u);
    if (err != RT_OS_OK) {
        if (ring->active_ops > 0u) ring->active_ops--;
        op->state = RT_OS_OP_ST_IDLE;
        return err;
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_pipe_pair(rt_os_ring* ring, rt_os_handle* read_out, rt_os_handle* write_out) {
    int fds[2];
    rt_os_err err;
    rt_os_handle rh = RT_OS_INVALID_HANDLE, wh = RT_OS_INVALID_HANDLE;
    if (ring == NULL || read_out == NULL || write_out == NULL) return RT_OS_ERR_INVALID;
    if (pipe(fds) != 0) return rt_os_poll_errno_map(errno);
    rt_os_poll_set_nonblock_cloexec(fds[0]);
    rt_os_poll_set_nonblock_cloexec(fds[1]);
    err = rt_os_slot_alloc(ring->slots, (intptr_t)fds[0], RT_OS_HFLAG_IS_PIPE | RT_OS_HFLAG_NONBLOCK | RT_OS_HFLAG_READ_ONLY, &rh);
    if (err != RT_OS_OK) {
        (void)close(fds[0]);
        (void)close(fds[1]);
        return err;
    }
    err = rt_os_slot_alloc(ring->slots, (intptr_t)fds[1], RT_OS_HFLAG_IS_PIPE | RT_OS_HFLAG_NONBLOCK, &wh);
    if (err != RT_OS_OK) {
        (void)rt_os_close(ring, rh);
        (void)close(fds[1]);
        return err;
    }
    *read_out = rh;
    *write_out = wh;
    return RT_OS_OK;
}

/* ---- File and directory operations ---- */

static inline rt_os_err
rt_os_file_open(rt_os_ring* ring, const char* path, int mode, rt_os_handle* file_out) {
    int fd;
    uint32_t flags = RT_OS_HFLAG_IS_FILE;
    rt_os_err err;
    if (ring == NULL || path == NULL || path[0] == 0 || file_out == NULL) return RT_OS_ERR_INVALID;
    switch (mode) {
    case RT_OS_OPEN_APPEND:
        fd = open(path, O_RDWR | O_CREAT | O_APPEND, 0644);
        flags |= RT_OS_HFLAG_APPEND;
        break;
    case RT_OS_OPEN_CREATE:
        fd = open(path, O_RDWR | O_CREAT | O_TRUNC | O_APPEND, 0644);
        flags |= RT_OS_HFLAG_APPEND;
        break;
    case RT_OS_OPEN_READ:
        fd = open(path, O_RDONLY);
        flags |= RT_OS_HFLAG_READ_ONLY;
        break;
    case RT_OS_OPEN_WRITE_TRUNC:
        fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        break;
    default:
        return RT_OS_ERR_INVALID;
    }
    if (fd < 0) return rt_os_poll_errno_map(errno);
    (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
    err = rt_os_slot_alloc(ring->slots, (intptr_t)fd, flags, file_out);
    if (err != RT_OS_OK) (void)close(fd);
    return err;
}

static inline rt_os_err
rt_os_submit_pread(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, uint8_t* buf, size_t len, int64_t offset, uint64_t user_data) {
    rt_os_slot* s;
    ssize_t r;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, file);
    if (s == NULL) return RT_OS_ERR_STALE;
    if (offset < 0 || (len > 0u && buf == NULL)) return RT_OS_ERR_INVALID;
    rt_os_poll_op_init(op, RT_OS_OP_PREAD, file, RT_OS_INVALID_HANDLE, RT_OS_DEADLINE_NONE, user_data);
    op->u.io.buf = buf;
    op->u.io.len = len;
    op->u.io.offset = offset;
    ring->active_ops++;
    if (len == 0u) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    do {
        r = pread((int)s->os_fd, buf, len, (off_t)offset);
    } while (r < 0 && errno == EINTR);
    if (r >= 0) {
        rt_os_poll_complete(ring, op, (int64_t)r, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
    } else {
        int e = errno;
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_pwrite(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, const uint8_t* buf, size_t len, int64_t offset, uint64_t user_data) {
    rt_os_slot* s;
    ssize_t w;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, file);
    if (s == NULL) return RT_OS_ERR_STALE;
    if ((s->flags & RT_OS_HFLAG_READ_ONLY) != 0u) return RT_OS_ERR_DENIED;
    if (offset < 0 && offset != RT_OS_OFFSET_APPEND) return RT_OS_ERR_INVALID;
    if (len > 0u && buf == NULL) return RT_OS_ERR_INVALID;
    rt_os_poll_op_init(op, RT_OS_OP_PWRITE, file, RT_OS_INVALID_HANDLE, RT_OS_DEADLINE_NONE, user_data);
    op->u.wio.buf = buf;
    op->u.wio.len = len;
    op->u.wio.offset = offset;
    ring->active_ops++;
    if (len == 0u) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
        return RT_OS_OK;
    }
    do {
        if (offset == RT_OS_OFFSET_APPEND) w = write((int)s->os_fd, buf, len);
        else w = pwrite((int)s->os_fd, buf, len, (off_t)offset);
    } while (w < 0 && errno == EINTR);
    if (w >= 0) {
        rt_os_poll_complete(ring, op, (int64_t)w, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
    } else {
        int e = errno;
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_submit_fsync(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, uint64_t user_data) {
    rt_os_slot* s;
    int rc;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(ring->slots, file);
    if (s == NULL) return RT_OS_ERR_STALE;
    rt_os_poll_op_init(op, RT_OS_OP_FSYNC, file, RT_OS_INVALID_HANDLE, RT_OS_DEADLINE_NONE, user_data);
    ring->active_ops++;
    do {
        rc = fsync((int)s->os_fd);
    } while (rc != 0 && errno == EINTR);
    if (rc == 0) {
        rt_os_poll_complete(ring, op, 0, RT_OS_OK, 0, RT_OS_CQE_F_NONE);
    } else {
        int e = errno;
        rt_os_poll_complete(ring, op, -1, rt_os_poll_errno_map(e), e, RT_OS_CQE_F_NONE);
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_file_size(rt_os_handle file, int64_t* size_out) {
    rt_os_slot* s;
    struct stat st;
    if (size_out == NULL) return RT_OS_ERR_INVALID;
    s = rt_os_slot_lookup(&rt_os_slots, file);
    if (s == NULL) return RT_OS_ERR_STALE;
    if (fstat((int)s->os_fd, &st) != 0) return rt_os_poll_errno_map(errno);
    *size_out = (int64_t)st.st_size;
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_file_truncate(rt_os_handle file, int64_t size) {
    rt_os_slot* s = rt_os_slot_lookup(&rt_os_slots, file);
    if (s == NULL) return RT_OS_ERR_STALE;
    if (size < 0) return RT_OS_ERR_INVALID;
    if ((s->flags & RT_OS_HFLAG_READ_ONLY) != 0u) return RT_OS_ERR_DENIED;
    if (ftruncate((int)s->os_fd, (off_t)size) != 0) return rt_os_poll_errno_map(errno);
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_dir_sync(const char* path) {
    int fd, r, e;
    if (path == NULL || path[0] == 0) return RT_OS_ERR_INVALID;
    fd = open(path, O_RDONLY | O_DIRECTORY);
    if (fd < 0) return rt_os_poll_errno_map(errno);
    (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
    do {
        r = fsync(fd);
    } while (r != 0 && errno == EINTR);
    e = (r == 0) ? 0 : errno;
    (void)close(fd);
    return e == 0 ? RT_OS_OK : rt_os_poll_errno_map(e);
}

static inline rt_os_err
rt_os_file_unlink(const char* path) {
    if (path == NULL || path[0] == 0) return RT_OS_ERR_INVALID;
    if (unlink(path) == 0 || errno == ENOENT) return RT_OS_OK;
    if (errno == EPERM) {
        struct stat st;
        int e = errno;
        if (lstat(path, &st) == 0 && S_ISDIR(st.st_mode)) return RT_OS_ERR_ISDIR;
        return rt_os_poll_errno_map(e);
    }
    return rt_os_poll_errno_map(errno);
}

static inline const char*
rt_os_poll_parent_slice(const char* p, size_t* len_out) {
    size_t n = strlen(p);
    size_t i = n;
    while (i > 0u && p[i - 1u] != '/') i--;
    if (i == 0u) {
        *len_out = 1u;
        return ".";
    }
    if (i == 1u) {
        *len_out = 1u;
        return "/";
    }
    *len_out = i - 1u;
    return p;
}

static inline rt_os_err
rt_os_file_rename(const char* from_path, const char* to_path) {
    size_t pfl = 0u, ptl = 0u;
    const char* pf;
    const char* pt;
    char* dir_buf;
    rt_os_err err;
    if (from_path == NULL || from_path[0] == 0 || to_path == NULL || to_path[0] == 0) return RT_OS_ERR_INVALID;
    pf = rt_os_poll_parent_slice(from_path, &pfl);
    pt = rt_os_poll_parent_slice(to_path, &ptl);
    if (pfl != ptl || memcmp(pf, pt, pfl) != 0) return RT_OS_ERR_INVALID;
    if (rename(from_path, to_path) != 0) return rt_os_poll_errno_map(errno);
    dir_buf = (char*)malloc(pfl + 1u);
    if (dir_buf == NULL) return RT_OS_ERR_NOMEM;
    memcpy(dir_buf, pf, pfl);
    dir_buf[pfl] = 0;
    err = rt_os_dir_sync(dir_buf);
    free(dir_buf);
    return err;
}

static inline rt_os_err
rt_os_file_replace(const char* path, const uint8_t* buf, size_t len) {
    size_t plen, dlen;
    const char* pdir;
    char* tmp;
    char* dir_buf;
    int fd;
    size_t done = 0u;
    rt_os_err err = RT_OS_OK;
    if (path == NULL || path[0] == 0 || (len > 0u && buf == NULL)) return RT_OS_ERR_INVALID;
    plen = strlen(path);
    tmp = (char*)malloc(plen + 5u);
    if (tmp == NULL) return RT_OS_ERR_NOMEM;
    memcpy(tmp, path, plen);
    memcpy(tmp + plen, ".tmp", 5u);
    fd = open(tmp, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        err = rt_os_poll_errno_map(errno);
        free(tmp);
        return err;
    }
    (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
    while (done < len) {
        ssize_t w = write(fd, buf + done, len - done);
        if (w < 0) {
            if (errno == EINTR) continue;
            err = rt_os_poll_errno_map(errno);
            (void)close(fd);
            free(tmp);
            return err;
        }
        done += (size_t)w;
    }
    for (;;) {
        if (fsync(fd) == 0) break;
        if (errno != EINTR) {
            err = rt_os_poll_errno_map(errno);
            (void)close(fd);
            free(tmp);
            return err;
        }
    }
    if (close(fd) != 0) {
        err = rt_os_poll_errno_map(errno);
        free(tmp);
        return err;
    }
    if (rename(tmp, path) != 0) {
        err = rt_os_poll_errno_map(errno);
        free(tmp);
        return err;
    }
    free(tmp);
    pdir = rt_os_poll_parent_slice(path, &dlen);
    dir_buf = (char*)malloc(dlen + 1u);
    if (dir_buf == NULL) return RT_OS_ERR_NOMEM;
    memcpy(dir_buf, pdir, dlen);
    dir_buf[dlen] = 0;
    err = rt_os_dir_sync(dir_buf);
    free(dir_buf);
    return err;
}

static inline rt_os_err
rt_os_dir_create(const char* path) {
    size_t n, i;
    char* cp;
    struct stat st;
    if (path == NULL || path[0] == 0) return RT_OS_ERR_INVALID;
    n = strlen(path);
    cp = (char*)malloc(n + 1u);
    if (cp == NULL) return RT_OS_ERR_NOMEM;
    memcpy(cp, path, n + 1u);
    for (i = 1u; i < n; i++) {
        if (cp[i] != '/') continue;
        cp[i] = 0;
        if (mkdir(cp, 0755) != 0) {
            int e = errno;
            if (e != EEXIST || stat(cp, &st) != 0 || !S_ISDIR(st.st_mode)) {
                free(cp);
                return e == EEXIST ? RT_OS_ERR_NOT_FOUND : rt_os_poll_errno_map(e);
            }
        }
        cp[i] = '/';
    }
    if (mkdir(cp, 0755) != 0) {
        int e = errno;
        if (e != EEXIST || stat(cp, &st) != 0 || !S_ISDIR(st.st_mode)) {
            free(cp);
            return rt_os_poll_errno_map(e);
        }
    }
    free(cp);
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_dir_lock(rt_os_ring* ring, const char* path, rt_os_handle* lock_out) {
    int fd;
    rt_os_err err;
    if (ring == NULL || path == NULL || path[0] == 0 || lock_out == NULL) return RT_OS_ERR_INVALID;
    fd = open(path, O_RDONLY | O_DIRECTORY);
    if (fd < 0) return rt_os_poll_errno_map(errno);
    (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
    if (flock(fd, LOCK_EX | LOCK_NB) != 0) {
        int e = errno;
        (void)close(fd);
        if (e == EAGAIN
#if defined(EWOULDBLOCK) && EWOULDBLOCK != EAGAIN
            || e == EWOULDBLOCK
#endif
        ) {
            return RT_OS_ERR_BUSY;
        }
        return rt_os_poll_errno_map(e);
    }
    err = rt_os_slot_alloc(ring->slots, (intptr_t)fd, RT_OS_HFLAG_IS_FILE | RT_OS_HFLAG_READ_ONLY, lock_out);
    if (err != RT_OS_OK) (void)close(fd);
    return err;
}

static inline rt_os_err
rt_os_dir_list(const char* path, void* ctx, int (*emit_entry)(void* ctx, const char* name, size_t len)) {
    DIR* d;
    rt_os_err err = RT_OS_OK;
    if (path == NULL || path[0] == 0 || emit_entry == NULL) return RT_OS_ERR_INVALID;
    d = opendir(path);
    if (d == NULL) return rt_os_poll_errno_map(errno);
    for (;;) {
        struct dirent* e;
        errno = 0;
        e = readdir(d);
        if (e == NULL) {
            if (errno != 0) err = rt_os_poll_errno_map(errno);
            break;
        }
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
        if (emit_entry(ctx, e->d_name, strlen(e->d_name)) != 0) {
            err = RT_OS_ERR_INVALID;
            break;
        }
    }
    (void)closedir(d);
    return err;
}

static inline rt_os_err
rt_os_poll_timespec_to_ms(int64_t sec, int64_t nsec, int64_t* out) {
    int64_t ms;
    if (__builtin_mul_overflow(sec, (int64_t)1000, &ms) ||
        __builtin_add_overflow(ms, nsec / 1000000, out)) {
        return RT_OS_ERR_INVALID;
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_file_mtime_ms(const char* path, int64_t* mtime_ms_out) {
    struct stat st;
    if (path == NULL || path[0] == 0 || mtime_ms_out == NULL) return RT_OS_ERR_INVALID;
    if (stat(path, &st) != 0) return rt_os_poll_errno_map(errno);
#ifdef __APPLE__
    return rt_os_poll_timespec_to_ms((int64_t)st.st_mtimespec.tv_sec, (int64_t)st.st_mtimespec.tv_nsec, mtime_ms_out);
#else
    return rt_os_poll_timespec_to_ms((int64_t)st.st_mtim.tv_sec, (int64_t)st.st_mtim.tv_nsec, mtime_ms_out);
#endif
}

/* Async-signal-safe diagnostic output (no slot table lock, no heap allocation). */
static inline int64_t
rt_os_diag_chunk(intptr_t raw_h, const void* buf, size_t len) {
    const unsigned char* p = (const unsigned char*)buf;
    size_t done = 0u;
    if (buf == NULL || len == 0u) return 0;
    while (done < len) {
        ssize_t w = write((int)raw_h, p + done, len - done);
        if (w < 0) {
            if (errno == EINTR) continue;
            return done > 0u ? (int64_t)done : -1;
        }
        if (w == 0) break;
        done += (size_t)w;
    }
    return (int64_t)done;
}

static inline int64_t
rt_os_stderr_write(const void* buf, size_t len) {
    return rt_os_diag_chunk((intptr_t)2, buf, len);
}

static inline rt_os_err
rt_os_diag_atomic_write(const char* final_path, const char* tmp_path, int (*write_fn)(intptr_t raw_h, void* ctx), void* ctx) {
    int fd, rc;
    if (final_path == NULL || final_path[0] == 0 || tmp_path == NULL || tmp_path[0] == 0 || write_fn == NULL) {
        return RT_OS_ERR_INVALID;
    }
    fd = open(tmp_path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) return rt_os_poll_errno_map(errno);
    (void)fcntl(fd, F_SETFD, FD_CLOEXEC);
    rc = write_fn((intptr_t)fd, ctx);
    if (rc != 0) {
        (void)close(fd);
        (void)unlink(tmp_path);
        return RT_OS_ERR_IO;
    }
    if (close(fd) != 0) {
        int e = errno;
        (void)unlink(tmp_path);
        return rt_os_poll_errno_map(e);
    }
    if (rename(tmp_path, final_path) != 0) {
        int e = errno;
        (void)unlink(tmp_path);
        return rt_os_poll_errno_map(e);
    }
    return RT_OS_OK;
}

/* ---- Timers and clocks ---- */

static inline uint64_t
rt_os_monotonic_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static inline uint64_t
rt_os_wall_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static inline int64_t
rt_os_wall_ms(void) {
    struct timespec ts;
    int64_t out = 0;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (rt_os_poll_timespec_to_ms((int64_t)ts.tv_sec, (int64_t)ts.tv_nsec, &out) != RT_OS_OK) {
        return ts.tv_sec < 0 ? INT64_MIN : INT64_MAX;
    }
    return out;
}

static inline void
rt_os_cpu_ns(uint64_t* user_ns_out, uint64_t* sys_ns_out) {
    struct rusage ru;
    if (user_ns_out == NULL || sys_ns_out == NULL) return;
    if (getrusage(RUSAGE_SELF, &ru) != 0) {
        *user_ns_out = 0u;
        *sys_ns_out = 0u;
        return;
    }
    *user_ns_out = (uint64_t)ru.ru_utime.tv_sec * 1000000000ULL + (uint64_t)ru.ru_utime.tv_usec * 1000ULL;
    *sys_ns_out = (uint64_t)ru.ru_stime.tv_sec * 1000000000ULL + (uint64_t)ru.ru_stime.tv_usec * 1000ULL;
}

static inline rt_os_err
rt_os_timer_submit(rt_os_ring* ring, rt_os_op* op, rt_os_deadline_ns deadline_ns, uint64_t user_data) {
    rt_os_err err;
    if (ring == NULL || op == NULL) return RT_OS_ERR_INVALID;
    rt_os_poll_op_init(op, RT_OS_OP_TIMER, RT_OS_INVALID_HANDLE, RT_OS_INVALID_HANDLE, deadline_ns, user_data);
    rt_os_op_scratch(op)->dir = 3u;
    ring->active_ops++;
    err = rt_os_timer_heap_push(&ring->timers, op);
    if (err != RT_OS_OK) {
        if (ring->active_ops > 0u) ring->active_ops--;
        op->state = RT_OS_OP_ST_IDLE;
        return err;
    }
    return RT_OS_OK;
}

static inline rt_os_err
rt_os_timer_cancel(rt_os_ring* ring, rt_os_op* op) {
    return rt_os_op_cancel(ring, op);
}

/* ---- Counters, process stack, signals, and profiler stubs ---- */

static inline int rt_os_counters_open(int set) { (void)set; return RT_OS_CTR_SRC_NONE; }
static inline void rt_os_counters_start(void) { (void)0; }
static inline void
rt_os_counters_stop(uint64_t out[RT_OS_CTR_N]) {
    int i;
    for (i = 0; i < RT_OS_CTR_N; i++) out[i] = 0u;
}
static inline void rt_os_counters_close(void) { (void)0; }

static void (*rt_os_stack_fn)(void*);
static void* rt_os_stack_arg;
static sigset_t rt_os_unmask;

static inline void*
rt_os_stack_tramp(void* unused) {
    (void)unused;
    pthread_sigmask(SIG_UNBLOCK, &rt_os_unmask, NULL);
    rt_os_stack_fn(rt_os_stack_arg);
    return NULL;
}

static inline int
rt_os_run_on_stack(size_t stack_bytes, void (*fn)(void*), void* arg) {
    pthread_attr_t at;
    pthread_t th;
    int ok;
    sigset_t blk, old;
    if (pthread_attr_init(&at) != 0) return -1;
    if (pthread_attr_setstacksize(&at, stack_bytes) != 0) {
        pthread_attr_destroy(&at);
        return -1;
    }
    rt_os_stack_fn = fn;
    rt_os_stack_arg = arg;
    sigemptyset(&blk);
    sigaddset(&blk, SIGTERM);
    sigaddset(&blk, SIGUSR1);
    pthread_sigmask(SIG_BLOCK, &blk, &old);
    sigemptyset(&rt_os_unmask);
    if (!sigismember(&old, SIGTERM)) sigaddset(&rt_os_unmask, SIGTERM);
    if (!sigismember(&old, SIGUSR1)) sigaddset(&rt_os_unmask, SIGUSR1);
    ok = pthread_create(&th, &at, rt_os_stack_tramp, NULL) == 0;
    pthread_attr_destroy(&at);
    if (ok) pthread_join(th, NULL);
    pthread_sigmask(SIG_SETMASK, &old, NULL);
    return ok ? 0 : -1;
}

static inline void
rt_os_install_sig(int sig, rt_os_sig_fn h) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = h;
    sa.sa_flags = SA_RESTART;
    sigemptyset(&sa.sa_mask);
    sigaddset(&sa.sa_mask, SIGTERM);
    sigaddset(&sa.sa_mask, SIGUSR1);
    sigaction(sig, &sa, NULL);
}

static inline void rt_os_on_term(rt_os_sig_fn handler) { rt_os_install_sig(SIGTERM, handler); }
static inline void rt_os_on_usr1(rt_os_sig_fn handler) { rt_os_install_sig(SIGUSR1, handler); }
static inline void rt_os_ignore_broken_pipe(void) { (void)signal(SIGPIPE, SIG_IGN); }
static inline _Noreturn void rt_os_exit_now(int code) { _exit(code); }

static inline void
rt_os_arm_exit_guard(unsigned ms, rt_os_sig_fn on_fire) {
    sigset_t alrm;
    sigemptyset(&alrm);
    sigaddset(&alrm, SIGALRM);
    sigprocmask(SIG_UNBLOCK, &alrm, NULL);
    (void)signal(SIGALRM, on_fire);
    (void)alarm((ms + 999u) / 1000u);
}

static inline int rt_os_sample_start(uint32_t hz, rt_os_sig_fn h) { (void)hz; (void)h; return 1; }
static inline void rt_os_sample_stop(void) { (void)0; }

#ifdef RT_PROFILER
static inline int rt_os_prof_start(uint32_t hz, rt_os_ctx_fn h) { (void)hz; (void)h; return 1; }
static inline void rt_os_prof_stop(void) { (void)0; }
static inline int rt_os_wall_start(uint32_t hz, rt_os_ctx_fn h) { (void)hz; (void)h; return 1; }
static inline void rt_os_wall_stop(void) { (void)0; }
static inline uint64_t rt_os_ctx_pc(void* ctx) { (void)ctx; return 0u; }
static inline int rt_os_ctx_walk(void* ctx, uint64_t* out, int max) { (void)ctx; (void)out; (void)max; return 0; }
static inline int rt_os_here_walk(uint64_t* out, int max) { (void)out; (void)max; return 0; }
#endif

#if defined(__APPLE__) && defined(__SANITIZE_ADDRESS__)
#if defined(__GNUC__) || defined(__clang__)
#define RT_PORTABLE_SAN_HOOK_ATTR __attribute__((weak, visibility("default")))
#else
#define RT_PORTABLE_SAN_HOOK_ATTR
#endif
RT_PORTABLE_SAN_HOOK_ATTR const char* __lsan_default_suppressions(void);
RT_PORTABLE_SAN_HOOK_ATTR const char* __lsan_default_suppressions(void) { return "leak:^_tlv_get_addr$\nleak:^gmtime$\nleak:^__Balloc_D2A$\nleak:^libSystem_atfork_child$\n"; }
RT_PORTABLE_SAN_HOOK_ATTR const char* __lsan_default_options(void);
RT_PORTABLE_SAN_HOOK_ATTR const char* __lsan_default_options(void) { return "print_suppressions=0"; }
#endif

#endif /* CAIMAN_RUNTIME_OS_PORTABLE_POLL_H */
