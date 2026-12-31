// area: net: tcp listen, accept, connect, read, write, sendfile, and the stdin read
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* Lane 135 N4 (B-372): `net_deadline(ms)` sets the deadline of this riverflow's next socket wait, in milliseconds from the
   moment the wait starts (0 clears it); the wait is one suspend of tcp_accept, tcp_connect, tcp_read, tcp_write or
   tcp_sendfile. A wait that passes it ends and the retried call returns the IoError outcome (status 1), with a pending
   connect closed. A call that does not wait leaves the deadline set for the next wait. A deadline above 10^12 ms (about 31
   years) is 10^12 ms: the wait then adds at most 10^18 ns to the clock, which fits 64 bits (lane 369, B-1133). */
#define RT_NET_DEADLINE_MAX_MS 1000000000000
// core: id=runtime.rt_net.rt_net_deadline cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_net_deadline(int64_t ms) {
    rt_tasks[rt_cur]->dl_ms_next = ms > 0 ? (ms > RT_NET_DEADLINE_MAX_MS ? RT_NET_DEADLINE_MAX_MS : ms) : 0;
}

/* 1 when the wait this call is retrying ended by Context cancellation or deadline (flags cleared); sets ECANCELED or ETIMEDOUT. */
// core: id=runtime.rt_net.rt_net_timed_out cost=O1 alloc=no syscalls=0 hot=none tune=checks cancel_woke before timed_out
static inline int rt_net_timed_out(void) {
    rt_task* t = rt_tasks[rt_cur];
    if (t->cancel_woke) {
        t->ctx_cancel_latched = 1;
        t->cancel_woke = 0;
        t->timed_out = 0;
        if (t->pend_plus1 > 0) {
            rt_fd_close((int)(t->pend_plus1 - 1));
            t->pend_plus1 = 0;
        }
        RT_OS_SET_CANCELED();
        return 1;
    }
    if (!t->timed_out) return 0;
    t->timed_out = 0;
    if (t->pend_plus1 > 0) {
        rt_fd_close((int)(t->pend_plus1 - 1)); /* a pending connect: a descriptor, not a handle yet (lane 487) */
        t->pend_plus1 = 0;
    }
    RT_OS_SET_TIMEDOUT();
    return 1;
}

/* Suspends current riverflow on fd with upfront Context cancel/deadline checks and min_nonzero(dl_ms_next, ctx_deadline_ns). */
// core: id=runtime.rt_net.rt_net_suspend_fd cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=composes net_deadline and Context stack via min_nonzero with upfront cancel/timeout checks
static inline int rt_net_suspend_fd(int64_t fd, int write) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    int64_t top_cancel = rt_ctx_top_cancel(me);
    uint64_t ctx_ns = rt_ctx_top_deadline_ns(me);
    uint64_t now = 0, leg_ns = 0, eff_ns = 0;
    rt_fdent* ent;
    t->ctx_cancel_latched = 0;
    if (rt_cancel_is_fired(top_cancel)) {
        t->cancel_woke = 1;
        t->ctx_cancel_latched = 1;
        t->dl_ms_next = 0;
        if (t->pend_plus1 > 0) {
            rt_fd_close((int)(t->pend_plus1 - 1));
            t->pend_plus1 = 0;
        }
        RT_OS_SET_CANCELED();
        return 1;
    }
    if (t->dl_ms_next > 0 || ctx_ns > 0) {
        now = rt_dl_clock_ns();
        if (t->dl_ms_next > 0) {
            uint64_t add_ns = (uint64_t)t->dl_ms_next * 1000000ull, dl;
            leg_ns = __builtin_add_overflow(now, add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
        }
        eff_ns = rt_ctx_min_nonzero(leg_ns, ctx_ns);
        if (eff_ns > 0 && eff_ns <= now) {
            t->timed_out = 0;
            t->dl_ms_next = 0;
            if (t->pend_plus1 > 0) {
                rt_fd_close((int)(t->pend_plus1 - 1));
                t->pend_plus1 = 0;
            }
            RT_OS_SET_TIMEDOUT();
            return 1;
        }
    }
    t->status = ST_WFD;
    t->wait_arg = (int)fd;
    t->wait_write = write;
    t->fd_ready = 0;
    t->poll_only = 0;
    t->timed_out = 0;
    t->cancel_woke = 0;
    t->dl_ms_next = 0;
    if (eff_ns > 0) {
        t->wait_deadline_ns = eff_ns;
        rt_ndl++;
        rt_dl_heap_push(me);
    }
    if (top_cancel > 0) rt_cwait_attach(me, top_cancel);
    rt_nwfd++;
    ent = rt_fd_at((int)fd);
    if (ent != NULL) {
        ent->task = (int32_t)(me + 1);
        if (rt_ep_on()) {
            unsigned char want = write ? 2 : 1;
            if (ent->ep_mode != want) {
                RT_SYS(RT_SYS_OTHER);
                if (rt_os_rx_set(rt_ep_fd, (int)fd, write, ent->ep_mode != 0) != 0) {
                    rt_rx_fd_refused++;
                    if (rt_tracing()) fprintf(stderr, "trace: reactor: fd %d refused by persistent set, falling back to poll\n", (int)fd);
                    t->poll_only = 1;
                    rt_npollonly++;
                } else ent->ep_mode = want;
            }
        }
    } else {
        t->poll_only = 1;
        rt_npollonly++;
    }
    rt_dispatch(me);
    return 2;
}

// core: id=runtime.rt_net.rt_net_suspend_uring cost=On alloc=bounded syscalls=0 hot=none tune=composes net_deadline and Context stack for io_uring with upfront cancel/timeout checks
static inline int rt_net_suspend_uring(int fd, int slot) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    int64_t top_cancel = rt_ctx_top_cancel(me);
    uint64_t ctx_ns = rt_ctx_top_deadline_ns(me);
    uint64_t now = 0, leg_ns = 0, eff_ns = 0;
    t->ctx_cancel_latched = 0;
    if (rt_cancel_is_fired(top_cancel)) {
        rt_os_uring_cancel_slot(slot);
        t->uring_slot = -1;
        t->uring_dl_ns = 0;
        t->cancel_woke = 1;
        t->ctx_cancel_latched = 1;
        t->dl_ms_next = 0;
        RT_OS_SET_CANCELED();
        return 1;
    }
    if (t->dl_ms_next > 0 || ctx_ns > 0) {
        now = rt_dl_clock_ns();
        if (t->dl_ms_next > 0) {
            uint64_t add_ns = (uint64_t)t->dl_ms_next * 1000000ull, dl;
            leg_ns = __builtin_add_overflow(now, add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
        }
        eff_ns = rt_ctx_min_nonzero(leg_ns, ctx_ns);
        if (eff_ns > 0 && eff_ns <= now) {
            rt_os_uring_cancel_slot(slot);
            t->uring_slot = -1;
            t->uring_dl_ns = 0;
            t->timed_out = 0;
            t->dl_ms_next = 0;
            RT_OS_SET_TIMEDOUT();
            return 1;
        }
    }
    t->status = ST_WFD;
    t->wait_arg = fd;
    t->wait_write = 1;
    t->fd_ready = 0;
    t->poll_only = 0;
    t->timed_out = 0;
    t->cancel_woke = 0;
    t->uring_slot = slot;
    t->uring_dl_ns = 0;
    t->dl_ms_next = 0;
    if (eff_ns > 0) {
        t->wait_deadline_ns = eff_ns;
        t->uring_dl_ns = eff_ns;
        rt_ndl++;
        rt_dl_heap_push(me);
    }
    if (top_cancel > 0) rt_cwait_attach(me, top_cancel);
    rt_nwfd++;
    if (rt_os_uring_pending_count() >= RT_OS_URING_FLUSH_THRESH) rt_uring_flush();
    rt_dispatch(me);
    return 2;
}

/* 127.0.0.1, SO_REUSEADDR, backlog 4096. */
// core: id=runtime.rt_net.rt_tcp_listen cost=syscall alloc=bounded syscalls=7 hot=none tune=rt_os_tcp_listen: socket, setsockopt, bind, listen(RT_LISTEN_BACKLOG), fcntl x3: once per listener (sys_other 7)
static inline int rt_tcp_listen(int64_t port, int64_t* out) {
    int fd;
    if (port < 0 || port > 65535) return 1;
    fd = rt_os_tcp_listen(port);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_LISTEN_CALLS);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* Dotted-quad IPv4 text to a network-order address: 0 when it parses (four decimal parts and nothing else: no name, no
   IPv6, no port, no space), else 1 (DECISIONS 117.303). The text is copied to a small buffer, so nothing is allocated. */
// core: id=runtime.rt_net.rt_ip4_of cost=O1 alloc=no syscalls=0 hot=none tune=inet_pton
static inline int rt_ip4_of(rt_str host, uint32_t* addr_be) {
    char z[16];
    if (host.n < 7 || host.n > 15 || memchr(host.p, 0, host.n) != NULL) return 1;
    memcpy(z, host.p, host.n);
    z[host.n] = 0;
    return rt_os_ip4_parse(z, addr_be);
}

/* tcp_listen_at: a listener on the IPv4 address `host` (dotted-quad text), as rt_tcp_listen otherwise. A host that does not
   parse, or a port out of 0 to 65535, fails (status 1) with no descriptor opened. */
// core: id=runtime.rt_net.rt_tcp_listen_at cost=syscall alloc=bounded syscalls=7 hot=none tune=rt_os_tcp_listen_at: socket, setsockopt, bind, listen(RT_LISTEN_BACKLOG), fcntl x3: once per listener (sys_other 7)
static inline int rt_tcp_listen_at(rt_str host, int64_t port, int64_t* out) {
    uint32_t a;
    int fd;
    if (port < 0 || port > 65535) return 1;
    if (rt_ip4_of(host, &a) != 0) return 1;
    fd = rt_os_tcp_listen_at(a, port);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_LISTEN_CALLS);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

// core: id=runtime.rt_net.rt_tcp_accept cost=syscall alloc=bounded syscalls=2 hot=none tune=rt_os_tcp_accept: accept4 and setsockopt(TCP_NODELAY) on linux
static inline int rt_tcp_accept(int64_t lh, int64_t* out) {
    int lfd;
    if (rt_net_timed_out()) return 1;
    lfd = rt_h_fd(lh);
    if (lfd < 0) { RT_OS_SET_STALE(); return 1; } /* a closed listener (lane 487): Failed, before any system call */
    for (;;) {
        int c = rt_os_tcp_accept(lfd);
        RT_SYS(RT_SYS_ACCEPT);
        if (c >= 0) {
            int64_t h;
            RT_SYS_ADD(RT_SYS_OTHER, RT_OS_ACCEPT_EXTRA);
            h = rt_h_make(c);
            if (h < 0) { rt_os_close(c); RT_OS_SET_STALE(); return 1; }
            *out = h;
            return 0;
        }
        {
            int k = rt_os_err();
            if (k == RT_OS_E_INTR) continue;
            if (k == RT_OS_E_AGAIN) return rt_net_suspend_fd(lfd, 0);
        }
        return 1;
    }
}

/* tcp_peer_ip4: the IPv4 address of the peer of the connection `cfd` as an Int (127.0.0.1 is 2130706433). One system call,
   never waits; a failing call (ENOTCONN is the Closed cause) is status 1, with errno left for the IoError cause (lane 372).
   The call is counted whether or not it succeeds. */
// core: id=runtime.rt_net.rt_tcp_peer_ip4 cost=syscall alloc=no syscalls=1 hot=none tune=rt_os_sock_peer_ip4: getpeername (sys_other 1)
static inline int rt_tcp_peer_ip4(int64_t ch, int64_t* out) {
    int cfd = rt_h_fd(ch);
    int st;
    if (cfd < 0) { RT_OS_SET_STALE(); return 1; }
    st = rt_os_sock_peer_ip4(cfd, out);
    RT_SYS(RT_SYS_OTHER);
    return st != 0;
}

/* tcp_listener_port: the bound port of the listener `lfd` (0 to 65535; never 0 for a bound listener). As rt_tcp_peer_ip4. */
// core: id=runtime.rt_net.rt_tcp_listener_port cost=syscall alloc=no syscalls=1 hot=none tune=rt_os_sock_port: getsockname (sys_other 1)
static inline int rt_tcp_listener_port(int64_t lh, int64_t* out) {
    int lfd = rt_h_fd(lh);
    int st;
    if (lfd < 0) { RT_OS_SET_STALE(); return 1; }
    st = rt_os_sock_port(lfd, out);
    RT_SYS(RT_SYS_OTHER);
    return st != 0;
}

/* A connection to the IPv4 address `addr_be` (network order) in two steps: the first call starts it and waits for it to
   complete (the descriptor is kept in the riverflow); the retry reads SO_ERROR (and ignores `addr_be`). */
// core: id=runtime.rt_net.rt_tcp_connect_at cost=syscall alloc=bounded syscalls=2 hot=none tune=rt_os_tcp_socket + rt_os_tcp_connect_at, then rt_os_tcp_connect_error on the retry
static inline int rt_tcp_connect_at(uint32_t addr_be, int64_t port, int64_t* out) {
    rt_task* t = rt_tasks[rt_cur];
    int fd;
    int st;
    if (rt_net_timed_out()) return 1;
    if (port < 0 || port > 65535) return 1;
    if (t->pend_plus1 > 0) {
        fd = (int)(t->pend_plus1 - 1);
        t->pend_plus1 = 0;
        RT_SYS(RT_SYS_OTHER);
        if (rt_os_tcp_connect_error(fd) != 0) {
            int e = errno;
            rt_fd_close(fd); /* registered for EPOLLOUT: rt_ep_mode must be cleared */
            errno = e;
            return 1;
        }
        /* Connected: the descriptor was registered for writing to wait for completion; register it for reading again,
           so the level-triggered reactor does not report it writable once more (lane 135 N2). */
        {
            rt_fdent* ent = rt_fd_at_ro(fd);
            if (ent != NULL && ent->ep_mode == 2 && rt_ep_on()) {
                RT_SYS(RT_SYS_OTHER);
                if (rt_os_rx_set(rt_ep_fd, fd, 0, 1) != 0) {
                    rt_rx_fd_refused++;
                    if (rt_tracing()) fprintf(stderr, "trace: reactor: fd %d refused by persistent set, falling back to poll\n", fd);
                    rt_os_rx_forget(rt_ep_fd, fd);
                    ent->ep_mode = 0;
                } else ent->ep_mode = 1;
            }
        }
        {
            int64_t h = rt_h_make(fd);
            if (h < 0) { rt_fd_close(fd); RT_OS_SET_STALE(); return 1; }
            *out = h;
        }
        return 0;
    }
    fd = rt_os_tcp_socket();
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_SOCKET_CALLS + 1); /* the socket's calls and the connect */
    if (fd >= rt_fd_cap_get()) {
        rt_os_close(fd);
        RT_OS_SET_STALE();
        return 1;
    }
    st = rt_os_tcp_connect_at(fd, addr_be, port);
    if (st == 0) {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_fd_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
        return 0;
    }
    if (st == 1) {
        t->pend_plus1 = (int64_t)fd + 1;
        return rt_net_suspend_fd(fd, 1);
    }
    {
        int e = errno;
        rt_fd_close(fd);
        errno = e;
    }
    return 1;
}

/* tcp_connect: 127.0.0.1. */
// core: id=runtime.rt_net.rt_tcp_connect cost=syscall alloc=bounded syscalls=2 hot=none tune=rt_tcp_connect_at on the loopback address
static inline int rt_tcp_connect(int64_t port, int64_t* out) {
    return rt_tcp_connect_at(rt_os_ip4_loopback(), port, out);
}

/* tcp_connect_to: as rt_tcp_connect_at, to the dotted-quad text `host`. The text is read on the first step only (the retry
   has the pending descriptor); a host that does not parse fails with no descriptor opened. */
// core: id=runtime.rt_net.rt_tcp_connect_to cost=syscall alloc=bounded syscalls=2 hot=none tune=rt_ip4_of, then rt_tcp_connect_at
static inline int rt_tcp_connect_to(rt_str host, int64_t port, int64_t* out) {
    uint32_t a = 0;
    if (rt_tasks[rt_cur]->pend_plus1 <= 0 && rt_ip4_of(host, &a) != 0) return 1;
    return rt_tcp_connect_at(a, port, out);
}

/* 0 bytes read; 0 from the peer means it closed the connection. */
/* Per descriptor (below RT_MAXFD), declared in rt_reactor.h: 1 when the next read should wait for readability first instead of trying a read that
   may return EAGAIN. It is set when the last read returned fewer bytes than asked (the socket was drained then) and
   after a write (a request/response peer sends its next message after the reply). A wait is always safe: readability
   is reported at once when data is there. The wait is taken once, then the read runs. */

// core: id=runtime.rt_net.rt_tcp_read cost=syscall alloc=bounded syscalls=1 hot=cg-fetch,cg-produce tune=short_fd in paged descriptor table makes the read after a short read or a write wait first; one read per call otherwise
static inline int rt_tcp_read(int64_t h, rt_bytes* b, int64_t off, int64_t n, int64_t* out) {
    int fd;
    rt_fdent* ent;
    if (rt_net_timed_out()) return 1;
    rt_bytes_wchk(*b, off, n);
    fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; } /* a closed handle (lane 487): Failed, before any system call */
    if (n == 0) {
        *out = 0;
        return 0;
    }
    ent = rt_fd_at_ro(fd);
    if (ent != NULL && ent->short_fd) {
        /* The wait returns 2 to the caller, which re-runs this read when the fd is readable (the state machine
           re-enters the call); the flag is cleared here, so that second entry reads. */
        ent->short_fd = 0;
        return rt_net_suspend_fd(fd, 0);
    }
    for (;;) {
        int64_t r = rt_os_sock_read(fd, b->p + off, (size_t)n);
        RT_SYS(RT_SYS_READ);
        if (r >= 0) {
            rt_stat_copy((uint64_t)r);
            rt_bytes_wext(b, off, (int64_t)r);
            *out = r;
            if (ent == NULL) ent = rt_fd_at(fd);
            if (ent != NULL) ent->short_fd = (unsigned char)(r < n ? 1 : 0);
            return 0;
        }
        {
            int k = rt_os_err();
            if (k == RT_OS_E_INTR) continue;
            if (k == RT_OS_E_AGAIN) return rt_net_suspend_fd(fd, 0);
        }
        return 1;
    }
}

/* Helper: restores any remaining io_uring deadline into dl_ms_next before falling back to rt_suspend_fd on EAGAIN. */
// core: id=runtime.rt_net.rt_uring_restore_dl cost=O1 alloc=no syscalls=0 hot=none tune=preserves remaining net_deadline across io_uring EAGAIN fallback
static inline int rt_uring_restore_dl(rt_task* t) {
    uint64_t dl = t->uring_dl_ns;
    t->uring_dl_ns = 0;
    if (dl != 0) {
        uint64_t now = rt_dl_clock_ns();
        uint64_t rem_ms;
        if (now >= dl) {
            RT_OS_SET_TIMEDOUT();
            return 1;
        }
        rem_ms = (dl - now + 999999ull) / 1000000ull;
        t->dl_ms_next = (int64_t)(rem_ms > 0 ? rem_ms : 1);
    }
    return 0;
}

/* One send of up to n bytes (rt_os_sock_send; routes through Linux opt-in CAIMAN_IOURING=1 batched send when enabled). */
// core: id=runtime.rt_net.rt_tcp_write cost=syscall alloc=bounded syscalls=1 hot=none tune=one rt_os_sock_send, or batched io_uring SQE when CAIMAN_IOURING=1
static inline int rt_tcp_write(int64_t h, rt_bytes b, int64_t off, int64_t n, int64_t* out) {
    rt_task* t = rt_tasks[rt_cur];
    int fd;
    rt_fdent* ent;
    if (t->uring_slot >= 0) {
        int32_t res = 0;
        fd = rt_h_fd(h);
        if (rt_os_uring_poll_slot(t->uring_slot, &res)) {
            t->timed_out = 0;
            rt_os_uring_release_slot(t->uring_slot);
            t->uring_slot = -1;
            if (res >= 0) {
                t->uring_dl_ns = 0;
                rt_stat_copy((uint64_t)res);
                *out = (int64_t)res;
                ent = fd >= 0 ? rt_fd_at_ro(fd) : NULL;
                if (ent != NULL) ent->short_fd = 1;
                return 0;
            }
            {
                int k = rt_os_uring_set_errno_from_res(res);
                if (k == RT_OS_E_AGAIN) {
                    if (rt_uring_restore_dl(t) != 0) return 1;
                    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
                    return rt_net_suspend_fd(fd, 1);
                }
                if (k == RT_OS_E_INTR) {
                    if (rt_uring_restore_dl(t) != 0) return 1;
                } else {
                    t->uring_dl_ns = 0;
                    return 1;
                }
            }
        } else {
            if (rt_net_timed_out() || rt_uring_restore_dl(t) != 0) {
                rt_os_uring_cancel_slot(t->uring_slot);
                t->uring_slot = -1;
                t->uring_dl_ns = 0;
                return 1;
            }
            return rt_net_suspend_uring(fd >= 0 ? fd : t->wait_arg, t->uring_slot);
        }
    }
    if (rt_net_timed_out()) return 1;
    rt_bytes_chk(b, off, n);
    fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; } /* a closed handle (lane 487): Failed, before any system call */
    if (n == 0) {
        *out = 0;
        return 0;
    }
    if (rt_uring_on()) {
        int slot = rt_os_uring_stage_send(fd, b.p + off, (size_t)n, rt_cur);
        if (slot < 0 && rt_os_uring_has_work()) {
            rt_uring_flush();
            slot = rt_os_uring_stage_send(fd, b.p + off, (size_t)n, rt_cur);
        }
        if (slot >= 0) return rt_net_suspend_uring(fd, slot);
    }
    for (;;) {
        int64_t w = rt_os_sock_send(fd, b.p + off, (size_t)n);
        RT_SYS(RT_SYS_WRITE);
        if (w >= 0) {
            rt_stat_copy((uint64_t)w);
            *out = w;
            /* A request/response peer sends its next message after this reply, so the next read waits first
               (see short_fd): the read that would return EAGAIN is not made. */
            ent = rt_fd_at_ro(fd);
            if (ent == NULL) ent = rt_fd_at(fd);
            if (ent != NULL) ent->short_fd = 1;
            return 0;
        }
        {
            int k = rt_os_err();
            if (k == RT_OS_E_INTR) continue;
            if (k == RT_OS_E_AGAIN) return rt_net_suspend_fd(fd, 1);
        }
        return 1;
    }
}

/* Vectored TCP write (B-2426): sends parts[0..nparts) in batches of up to RT_OS_IOV_MAX via writev(2) (or batched
   io_uring when CAIMAN_IOURING=1), advancing *sent_inout across partial writes and EAGAIN suspension. */
// core: id=runtime.rt_net.rt_tcp_writev cost=syscall alloc=bounded syscalls=1 hot=none tune=one writev(2) per batch of up to RT_OS_IOV_MAX parts, or batched io_uring when CAIMAN_IOURING=1
static inline int rt_tcp_writev(int64_t h, const rt_bytes* parts, int nparts, int64_t* sent_inout, int64_t* out) {
    rt_task* t = rt_tasks[rt_cur];
    int fd, i, idx = 0, dl_expired = 0, uring_done = 0;
    int64_t skip, off = 0, total = 0, sent;
    rt_fdent* ent;
    rt_os_iov iov[RT_WRITEV_BATCH];
    if (sent_inout == NULL || out == NULL) {
        if (t->uring_slot >= 0) {
            rt_os_uring_cancel_slot(t->uring_slot);
            t->uring_slot = -1;
            t->uring_dl_ns = 0;
        }
        rt_os_clear_err();
        return 1;
    }
    if (t->uring_slot >= 0) {
        int32_t res = 0;
        fd = rt_h_fd(h);
        if (rt_os_uring_poll_slot(t->uring_slot, &res)) {
            t->timed_out = 0;
            rt_os_uring_release_slot(t->uring_slot);
            t->uring_slot = -1;
            if (res > 0) {
                uring_done = 1;
                rt_stat_copy((uint64_t)res);
                *sent_inout += (int64_t)res;
                ent = fd >= 0 ? rt_fd_at_ro(fd) : NULL;
                if (ent != NULL) ent->short_fd = 1;
                dl_expired = (rt_uring_restore_dl(t) != 0);
            } else if (res == 0) {
                t->uring_dl_ns = 0;
                rt_os_clear_err();
                return 1;
            } else {
                int k = rt_os_uring_set_errno_from_res(res);
                if (k == RT_OS_E_AGAIN) {
                    if (rt_uring_restore_dl(t) != 0) return 1;
                    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
                    return rt_net_suspend_fd(fd, 1);
                }
                if (k == RT_OS_E_INTR) {
                    if (rt_uring_restore_dl(t) != 0) return 1;
                } else {
                    t->uring_dl_ns = 0;
                    return 1;
                }
            }
        } else {
            if (rt_net_timed_out() || rt_uring_restore_dl(t) != 0) {
                rt_os_uring_cancel_slot(t->uring_slot);
                t->uring_slot = -1;
                t->uring_dl_ns = 0;
                return 1;
            }
            return rt_net_suspend_uring(fd >= 0 ? fd : t->wait_arg, t->uring_slot);
        }
    }
    if (!dl_expired && rt_net_timed_out()) return 1;
    fd = rt_h_fd(h);
    if (!uring_done && fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (nparts < 0 || (nparts > 0 && parts == NULL)) { rt_os_clear_err(); return 1; }
    sent = *sent_inout;
    if (sent < 0) { rt_os_clear_err(); return 1; }
    for (i = 0; i < nparts; i++) {
        if (parts[i].n < 0 || (parts[i].n > 0 && parts[i].p == NULL)) { rt_os_clear_err(); return 1; }
        if (__builtin_add_overflow(total, parts[i].n, &total)) { rt_os_clear_err(); return 1; }
    }
    if (sent >= total) {
        rt_os_clear_err();
        t->uring_dl_ns = 0;
        t->dl_ms_next = 0;
        *out = sent;
        return 0;
    }
    if (dl_expired) {
        RT_OS_SET_TIMEDOUT();
        return 1;
    }
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    skip = sent;
    while (idx < nparts && skip >= parts[idx].n) {
        skip -= parts[idx].n;
        idx++;
    }
    off = idx < nparts ? skip : 0;
    if (rt_uring_on()) {
        int niov = 0, k;
        size_t batch_len = 0;
        while (idx < nparts && off >= parts[idx].n) { idx++; off = 0; }
        if (idx < nparts) {
            size_t fl = (size_t)(parts[idx].n - off);
            rt_os_iov_set(&iov[niov++], parts[idx].p + off, fl);
            batch_len += fl;
            for (k = idx + 1; k < nparts && niov < RT_WRITEV_BATCH; k++) {
                if (parts[k].n > 0) {
                    rt_os_iov_set(&iov[niov++], parts[k].p, (size_t)parts[k].n);
                    batch_len += (size_t)parts[k].n;
                }
            }
            {
                int slot = rt_os_uring_stage_iov(fd, iov, niov, batch_len, rt_cur);
                if (slot < 0 && rt_os_uring_has_work()) {
                    rt_uring_flush();
                    slot = rt_os_uring_stage_iov(fd, iov, niov, batch_len, rt_cur);
                }
                if (slot >= 0) return rt_net_suspend_uring(fd, slot);
            }
        }
    }
    while (idx < nparts) {
        int niov = 0, k;
        int64_t w;
        while (idx < nparts && off >= parts[idx].n) {
            idx++;
            off = 0;
        }
        if (idx >= nparts) break;
        rt_os_iov_set(&iov[niov++], parts[idx].p + off, (size_t)(parts[idx].n - off));
        for (k = idx + 1; k < nparts && niov < RT_WRITEV_BATCH; k++) {
            if (parts[k].n > 0) rt_os_iov_set(&iov[niov++], parts[k].p, (size_t)parts[k].n);
        }
        w = rt_os_sock_sendv(fd, iov, niov);
        RT_SYS(RT_SYS_WRITE);
        if (w > 0) {
            int64_t rem = w;
            rt_stat_copy((uint64_t)w);
            sent += w;
            if (sent_inout != NULL) *sent_inout = sent;
            ent = rt_fd_at_ro(fd);
            if (ent == NULL) ent = rt_fd_at(fd);
            if (ent != NULL) ent->short_fd = 1;
            while (rem > 0 && idx < nparts) {
                int64_t avail = parts[idx].n - off;
                if (avail <= 0) { idx++; off = 0; continue; }
                if (rem < avail) { off += rem; rem = 0; }
                else { rem -= avail; idx++; off = 0; }
            }
            continue;
        }
        if (w == 0) return 1;
        {
            int ek = rt_os_err();
            if (ek == RT_OS_E_INTR) continue;
            if (ek == RT_OS_E_AGAIN) return rt_net_suspend_fd(fd, 1);
        }
        return 1;
    }
    *out = sent;
    return 0;
}

/* One rt_os_sendfile of up to n bytes of file `ffd` from `off` to the socket (lane 012): no copy through user space.
   Returns the count sent in *out (0 only at end of file, which the caller treats as an error); a full socket
   suspends the riverflow like tcp_write. */
// core: id=runtime.rt_net.rt_tcp_sendfile cost=syscall alloc=bounded syscalls=1 hot=none tune=one rt_os_sendfile; where it reports NOTSUP (and always on the portable platform) the fallback is pread + send = 2
static inline int rt_tcp_sendfile(int64_t h, int64_t fh, int64_t off, int64_t n, int64_t* out) {
    int fd, ffd;
    if (rt_net_timed_out()) return 1;
    fd = rt_h_fd(h);
    ffd = rt_h_fd(fh);
    if (fd < 0 || ffd < 0) { RT_OS_SET_STALE(); return 1; } /* either handle closed (lane 487): Failed, before any system call */
    if (n < 0 || off < 0) return 1;
    if (n == 0) {
        *out = 0;
        return 0;
    }
    for (;;) {
        int64_t w;
        w = rt_os_sendfile(fd, ffd, off, (size_t)n);
#if RT_OS_SENDFILE_ZC
        RT_SYS(RT_SYS_WRITE);
#endif
        if (w >= 0) {
            rt_fdent* ent = rt_fd_at_ro(fd);
            *out = w;
            if (ent == NULL) ent = rt_fd_at(fd);
            if (ent != NULL) ent->short_fd = 1;
            return 0;
        }
        {
            int k = rt_os_err();
            if (k == RT_OS_E_INTR) continue;
            if (k == RT_OS_E_AGAIN) return rt_net_suspend_fd(fd, 1);
            if (k == RT_OS_E_NOTSUP) {
                /* No zero-copy send for this pair (or on this platform): read a chunk and send it. The caller
                   offsets by the count returned, so bytes read but not sent are read again. */
                static unsigned char fb[65536];
                size_t want = (size_t)n < sizeof fb ? (size_t)n : sizeof fb;
                int64_t r;
                do {
                    r = rt_os_pread(ffd, fb, want, off);
                    RT_SYS(RT_SYS_PREAD);
                } while (r < 0 && rt_os_err() == RT_OS_E_INTR);
                if (r < 0) return 1;
                if (r == 0) {
                    *out = 0;
                    return 0;
                }
                do {
                    w = rt_os_sock_send(fd, fb, (size_t)r);
                    RT_SYS(RT_SYS_WRITE);
                } while (w < 0 && rt_os_err() == RT_OS_E_INTR);
                if (w >= 0) {
                    rt_fdent* ent = rt_fd_at_ro(fd);
                    rt_stat_copy((uint64_t)r + (uint64_t)w);
                    *out = w;
                    if (ent == NULL) ent = rt_fd_at(fd);
                    if (ent != NULL) ent->short_fd = 1;
                    return 0;
                }
                if (rt_os_err() == RT_OS_E_AGAIN) return rt_net_suspend_fd(fd, 1);
            }
        }
        return 1;
    }
}

/* stdin_read: the next up to n bytes of standard input into `b` at `off`, like rt_tcp_read: the count in *out, 0 at end of
   input (every time it is asked). Descriptor 0 is shared with the parent shell, so it is never made non-blocking: poll
   first; if a read would wait, the riverflow suspends on descriptor 0 and the read is retried when the reactor wakes it
   (a regular file, /dev/null and a pipe at end of input are ready at once and read directly). A pending net_deadline
   bounds that wait too. Only one riverflow can wait for descriptor 0 at a time (the reactor keeps one waiter per descriptor):
   a read that would have to wait while another riverflow already does fails (status 1, Err(IoError)). Another process reading
   the same descriptor between the poll and the read can make the read wait. */
static int rt_stdin_ok = 1;

// core: id=runtime.rt_net.rt_stdin_read cost=syscall alloc=bounded syscalls=2 hot=none tune=poll then one read; a wait is rt_suspend_fd on descriptor 0
static inline int rt_stdin_read(rt_bytes* b, int64_t off, int64_t n, int64_t* out) {
    if (rt_net_timed_out()) return 1;
    rt_bytes_wchk(*b, off, n);
    if (!rt_stdin_ok) { RT_OS_SET_BADF(); return 1; }
    if (n == 0) {
        *out = 0;
        return 0;
    }
    RT_SYS(RT_SYS_OTHER);
    if (!rt_os_fd_ready(0)) return rt_fd_page0[0].task != 0 ? 1 : rt_net_suspend_fd(0, 0);
    for (;;) {
        int64_t r = rt_os_sock_read(0, b->p + off, (size_t)n); /* read(2) on descriptor 0 */
        RT_SYS(RT_SYS_READ);
        if (r >= 0) {
            rt_stat_copy((uint64_t)r);
            rt_bytes_wext(b, off, (int64_t)r);
            *out = r;
            return 0;
        }
        {
            int k = rt_os_err();
            if (k == RT_OS_E_INTR) continue;
            if (k == RT_OS_E_AGAIN) return rt_fd_page0[0].task != 0 ? 1 : rt_net_suspend_fd(0, 0);
        }
        return 1;
    }
}
