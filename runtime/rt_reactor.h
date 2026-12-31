// area: net/reactor: paged descriptor table, default persistent reactor (epoll/kqueue), 4-ary deadline min-heap, SIGTERM & io_uring hooks
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
static inline int rt_poll_fds(int nowait);
static inline void rt_host_close(int64_t h);
static inline void rt_fd_close(int fd);
static inline uint64_t rt_dl_clock_ns(void);
static inline int rt_dl_has_virtual_clock(void);
static inline int rt_term_waiting(void);
static inline void rt_term_on_ready(void);

/* Paged 12 B/entry descriptor table (B-2398): page 0 (descriptors 0..4095) lives inline in BSS for zero allocations
   on small programs and zero regression at 1,000 descriptors (R-A1); pages 1..255 (up to 2^20 = 1,048,576 descriptors,
   48 KiB/page) are allocated lazily on first touch via rt_alloc and released in rt_exit when rt_nwfd == 0.
   RT_MAXFD is retained for legacy C test constants. */
#define RT_MAXFD 16384 /* retained for legacy C test constants */
#define RT_FDPAGE_BITS 12
#define RT_FDPAGE_SIZE 4096
#define RT_FD_HARD_MAX 1048576 /* 2^20 = 256 pages */
#define RT_FD_MAX_PAGES 256
typedef struct {
    int32_t task;       /* waiting riverflow id + 1, 0 = none */
    uint32_t gen;       /* 31-bit close generation ((gen + 1) & 0x7fffffffu) */
    uint8_t ep_mode;    /* 0 not registered, 1 read, 2 write */
    uint8_t short_fd;   /* 1 when next tcp_read waits first */
    uint8_t flags;      /* reserved */
    uint8_t pad_;
} rt_fdent;
_Static_assert(sizeof(rt_fdent) == 12, "rt_fdent must be 12 bytes");

/* One global per line (split_runtime_pass requirement). */
static int rt_ep_fd = -2;              /* -2 not decided yet, -1 off, else the persistent reactor descriptor */
static int rt_nwfd = 0;                /* riverflows in ST_WFD */
static int rt_ndl = 0;                 /* riverflows in ST_WFD with a deadline (lane 135 N4) */
static int rt_npollonly = 0;           /* riverflows in ST_WFD on a descriptor refused by epoll/kqueue */
static uint64_t rt_rx_open_refused = 0;/* persistent reactor open refused (portable or kernel error, B-2405) */
static uint64_t rt_rx_fd_refused = 0;  /* descriptors refused by epoll/kqueue and degraded to poll(2) (B-1403) */
static rt_fdent rt_fd_page0[RT_FDPAGE_SIZE];
static rt_fdent* rt_fd_pages[RT_FD_MAX_PAGES];
static int rt_fd_cap = -1;             /* -1 uninitialized; effective descriptor cap in [0, RT_FD_HARD_MAX] */
static int* rt_dl_heap = NULL;
static int rt_dl_heap_n = 0;
static int rt_dl_heap_cap = 0;
static int rt_term_fd = -1;            /* >= 0 while watching SIGTERM drain descriptor (B-2412) */
static int rt_term_chan = -1;          /* 1-slot Channel[Int] created on first rt_term_signal() */
static int rt_term_ep_reg = 0;         /* 1 when rt_term_fd is registered in rt_ep_fd */
static int rt_term_delivered = 0;      /* 1 once SIGTERM (15) has been delivered to rt_term_chan */
static int64_t rt_term_drain_ms = 25000;
static int rt_uring_ep_reg = 0;        /* 1 when io_uring ring fd is registered in rt_ep_fd */
static int rt_drain_active = 0;
static int rt_drain_phase = 0;
static int rt_drain_sig = 0;
static uint64_t rt_drain_dl_ns = 0;
static int64_t rt_drain_grace_ms = 25000;
static int64_t rt_drain_accept_cancel = 0;
static int64_t rt_drain_inflight_cancel = 0;
static int rt_drain_ev_chan = -1;
static int rt_drain_guard_armed = 0;

static inline void rt_drain_to_stopped(int sig);

// core: id=runtime.rt_reactor.rt_fd_cap_get cost=O1 alloc=no syscalls=0 hot=cg-fetch,cg-produce tune=lazy one-time RLIMIT_NOFILE cap initialization
static inline int rt_fd_cap_get(void) {
    if (__builtin_expect(rt_fd_cap < 0, 0)) rt_fd_cap = rt_os_fd_cap_init(RT_FD_HARD_MAX);
    return rt_fd_cap;
}

// core: id=runtime.rt_reactor.rt_fd_set_cap_for_test cost=O1 alloc=no syscalls=0 hot=none tune=unit-test override for descriptor table cap (< 0 restores OS limit)
static inline void rt_fd_set_cap_for_test(int cap) {
    if (cap < 0) {
        rt_fd_cap = rt_os_fd_cap_init(RT_FD_HARD_MAX);
    } else {
        if (cap > RT_FD_HARD_MAX) cap = RT_FD_HARD_MAX;
        rt_fd_cap = cap;
    }
}

/* Read-only descriptor entry lookup: never allocates a page. Returns NULL for out-of-cap or untouched page >= 1. */
// core: id=runtime.rt_reactor.rt_fd_at_ro cost=O1 alloc=no syscalls=0 hot=cg-fetch,cg-produce tune=page 0 inline in BSS; zero allocations on lookup
static inline rt_fdent* rt_fd_at_ro(int fd) {
    int cap, pg;
    if (fd < 0) return NULL;
    cap = rt_fd_cap_get();
    if (fd >= cap) return NULL;
    if (__builtin_expect(fd < RT_FDPAGE_SIZE, 1)) return &rt_fd_page0[fd];
    pg = fd >> RT_FDPAGE_BITS;
    if (rt_fd_pages[pg] == NULL) return NULL;
    return &rt_fd_pages[pg][fd & (RT_FDPAGE_SIZE - 1)];
}

/* Read-write descriptor entry lookup: allocates page 1..255 lazily on first touch (48 KiB zeroed via rt_alloc). */
// core: id=runtime.rt_reactor.rt_fd_at cost=O1 alloc=bounded syscalls=0 hot=none tune=page 0 inline in BSS; lazy 48 KiB page allocation for fd >= 4096
static inline rt_fdent* rt_fd_at(int fd) {
    int cap, pg;
    if (fd < 0) return NULL;
    cap = rt_fd_cap_get();
    if (fd >= cap) return NULL;
    if (__builtin_expect(fd < RT_FDPAGE_SIZE, 1)) return &rt_fd_page0[fd];
    pg = fd >> RT_FDPAGE_BITS;
    if (__builtin_expect(rt_fd_pages[pg] == NULL, 0)) {
        rt_fd_pages[pg] = (rt_fdent*)rt_alloc(sizeof(rt_fdent) * RT_FDPAGE_SIZE);
    }
    return &rt_fd_pages[pg][fd & (RT_FDPAGE_SIZE - 1)];
}

// core: id=runtime.rt_reactor.rt_fd_pages_allocated cost=On alloc=no syscalls=0 hot=none tune=counts allocated lazy descriptor pages 1..255
static inline int rt_fd_pages_allocated(void) {
    int pg, cnt = 0;
    for (pg = 1; pg < RT_FD_MAX_PAGES; pg++) {
        if (rt_fd_pages[pg] != NULL) cnt++;
    }
    return cnt;
}

/* Frees lazy descriptor pages 1..255 at process exit when no riverflow is parked in ST_WFD (live_allocs == 0). */
// core: id=runtime.rt_reactor.rt_fd_pages_release cost=On alloc=no syscalls=0 hot=none tune=frees lazy descriptor pages 1..255 at exit when rt_nwfd == 0
static inline void rt_fd_pages_release(void) {
    int pg;
    if (rt_nwfd != 0) return;
    for (pg = 1; pg < RT_FD_MAX_PAGES; pg++) {
        if (rt_fd_pages[pg] != NULL) {
            rt_fdent* p = rt_fd_pages[pg];
            rt_fd_pages[pg] = NULL;
            rt_free_block(p);
        }
    }
}

/* 4-ary deadline min-heap keyed by (wait_deadline_ns, slot_id) (B-2405). Replaces O(ntasks) deadline scans. */
// core: id=runtime.rt_reactor.rt_dl_less cost=O1 alloc=no syscalls=0 hot=none tune=deadline comparator with slot-id tie-break
static inline int rt_dl_less(int a, int b) {
    uint64_t da = rt_tasks[a]->wait_deadline_ns;
    uint64_t db = rt_tasks[b]->wait_deadline_ns;
    return da < db || (da == db && a < b);
}

// core: id=runtime.rt_reactor.rt_dl_heap_sift_up cost=On alloc=no syscalls=0 hot=none tune=O(log_4 n) sift-up in 4-ary deadline min-heap
static inline void rt_dl_heap_sift_up(int idx) {
    int id = rt_dl_heap[idx];
    while (idx > 0) {
        int p = (idx - 1) >> 2;
        int pid = rt_dl_heap[p];
        if (!rt_dl_less(id, pid)) break;
        rt_dl_heap[idx] = pid;
        rt_tasks[pid]->dl_heap_idx = idx;
        idx = p;
    }
    rt_dl_heap[idx] = id;
    rt_tasks[id]->dl_heap_idx = idx;
}

// core: id=runtime.rt_reactor.rt_dl_heap_sift_down cost=On alloc=no syscalls=0 hot=none tune=O(log_4 n) sift-down in 4-ary deadline min-heap
static inline void rt_dl_heap_sift_down(int idx) {
    int id = rt_dl_heap[idx];
    int n = rt_dl_heap_n;
    for (;;) {
        int first = (idx << 2) + 1;
        int best, end, c;
        if (first >= n) break;
        best = first;
        end = first + 4;
        if (end > n) end = n;
        for (c = first + 1; c < end; c++) {
            if (rt_dl_less(rt_dl_heap[c], rt_dl_heap[best])) best = c;
        }
        if (!rt_dl_less(rt_dl_heap[best], id)) break;
        rt_dl_heap[idx] = rt_dl_heap[best];
        rt_tasks[rt_dl_heap[idx]]->dl_heap_idx = idx;
        idx = best;
    }
    rt_dl_heap[idx] = id;
    rt_tasks[id]->dl_heap_idx = idx;
}

// core: id=runtime.rt_reactor.rt_dl_heap_push cost=On alloc=bounded syscalls=0 hot=none tune=O(log_4 n) push into 4-ary deadline min-heap
static inline void rt_dl_heap_push(int id) {
    rt_task* t = rt_tasks[id];
    if (t->dl_heap_idx >= 0) {
        rt_dl_heap_sift_up(t->dl_heap_idx);
        rt_dl_heap_sift_down(t->dl_heap_idx);
        return;
    }
    if (rt_dl_heap_n == rt_dl_heap_cap) {
        int nc = rt_dl_heap_cap ? rt_dl_heap_cap * 2 : 64;
        int* nh = (int*)realloc(rt_dl_heap, sizeof(int) * (size_t)nc);
        if (nh == NULL) rt_fail_s("out of memory");
        rt_dl_heap = nh;
        rt_dl_heap_cap = nc;
    }
    rt_dl_heap[rt_dl_heap_n] = id;
    t->dl_heap_idx = rt_dl_heap_n;
    rt_dl_heap_n++;
    rt_dl_heap_sift_up(rt_dl_heap_n - 1);
}

// core: id=runtime.rt_reactor.rt_dl_heap_remove cost=On alloc=no syscalls=0 hot=none tune=O(log_4 n) remove from 4-ary deadline min-heap
static inline void rt_dl_heap_remove(int id) {
    rt_task* t = rt_tasks[id];
    int idx = t->dl_heap_idx;
    int last;
    if (idx < 0 || idx >= rt_dl_heap_n) return;
    t->dl_heap_idx = -1;
    rt_dl_heap_n--;
    if (idx == rt_dl_heap_n) return;
    last = rt_dl_heap[rt_dl_heap_n];
    rt_dl_heap[idx] = last;
    rt_tasks[last]->dl_heap_idx = idx;
    if (idx > 0 && rt_dl_less(last, rt_dl_heap[(idx - 1) >> 2])) {
        rt_dl_heap_sift_up(idx);
    } else {
        rt_dl_heap_sift_down(idx);
    }
}

// core: id=runtime.rt_reactor.rt_dl_heap_release cost=O1 alloc=no syscalls=0 hot=none tune=frees 4-ary deadline min-heap buffer at exit
static inline void rt_dl_heap_release(void) {
    if (rt_dl_heap != NULL) {
        free(rt_dl_heap);
        rt_dl_heap = NULL;
    }
    rt_dl_heap_n = 0;
    rt_dl_heap_cap = 0;
}

// core: id=runtime.rt_reactor.rt_wfd_detach cost=On alloc=no syscalls=0 hot=none tune=detaches riverflow from descriptor table, deadline heap, cancel waiter list, and cancels in-flight io_uring op non-blockingly
static inline void rt_wfd_detach(int h) {
    rt_task* t = rt_tasks[h];
    rt_nwfd--;
    rt_cwait_detach(h);
    if (t->wait_deadline_ns != 0) {
        rt_dl_heap_remove(h);
        t->wait_deadline_ns = 0;
        rt_ndl--;
    }
    if (t->uring_slot >= 0) {
        rt_os_uring_cancel_slot(t->uring_slot);
        t->uring_slot = -1;
        t->uring_dl_ns = 0;
    } else {
        rt_fdent* ent = rt_fd_at_ro(t->wait_arg);
        if (ent != NULL) {
            if (ent->task == h + 1) ent->task = 0;
            if (t->poll_only) {
                t->poll_only = 0;
                rt_npollonly--;
            }
        } else if (t->poll_only) {
            t->poll_only = 0;
            rt_npollonly--;
        }
    }
}

/* Host handles carry a 31-bit close generation in the high half: ((int64_t)gen << 32) | fd. Any descriptor < 0 or
   >= rt_fd_cap is refused with RT_OS_SET_STALE() (-> Err(IoError::Failed)) and returns -1. */
// core: id=runtime.rt_reactor.rt_h_make cost=O1 alloc=bounded syscalls=0 hot=none tune=page 0 inline in BSS; refuses fd < 0 or fd >= rt_fd_cap
static inline int64_t rt_h_make(int fd) {
    rt_fdent* ent;
    if (fd < 0) { RT_OS_SET_STALE(); return -1; }
    ent = rt_fd_at(fd);
    if (ent == NULL) { RT_OS_SET_STALE(); return -1; }
    return ((int64_t)ent->gen << 32) | (int64_t)fd;
}

/* The descriptor a handle names, or -1 when the handle is stale, negative, or at/above rt_fd_cap. Zero allocations. */
// core: id=runtime.rt_reactor.rt_h_fd cost=O1 alloc=no syscalls=0 hot=cg-fetch,cg-produce tune=page 0 inline in BSS; one compare on fast path
static inline int rt_h_fd(int64_t h) {
    uint32_t lo = (uint32_t)h, hi = (uint32_t)((uint64_t)h >> 32);
    int cap;
    rt_fdent* pg;
    if (h < 0 || lo > 0x7fffffffu) return -1;
    cap = rt_fd_cap_get();
    if ((int)lo >= cap) return -1;
    if (__builtin_expect(lo < RT_FDPAGE_SIZE, 1)) return hi == rt_fd_page0[lo].gen ? (int)lo : -1;
    pg = rt_fd_pages[lo >> RT_FDPAGE_BITS];
    if (pg == NULL) return hi == 0u ? (int)lo : -1;
    return hi == pg[lo & (RT_FDPAGE_SIZE - 1)].gen ? (int)lo : -1;
}

/* Persistent reactor (epoll on Linux, kqueue on macOS) is ON by default unless CAIMAN_EPOLL=0 (B-2405). */
// core: id=runtime.rt_reactor.rt_ep_on cost=O1 alloc=no syscalls=0 hot=none tune=persistent reactor on by default unless CAIMAN_EPOLL=0; one rt_os_rx_open per process
static inline int rt_ep_on(void) {
    if (rt_ep_fd == -2) {
        const char* e = getenv("CAIMAN_EPOLL");
        rt_ep_fd = -1;
        if (e == NULL || e[0] != '0') {
            rt_ep_fd = rt_os_rx_open(); /* -1: this platform has none */
            if (rt_ep_fd >= 0) {
                RT_SYS(RT_SYS_OTHER);
            } else {
                rt_rx_open_refused++;
                if (rt_tracing()) fprintf(stderr, "trace: reactor: persistent set unavailable (portable), using poll\n");
            }
        }
    }
    return rt_ep_fd >= 0;
}

// core: id=runtime.rt_reactor.rt_uring_on cost=O1 alloc=bounded syscalls=0 hot=none tune=opt-in CAIMAN_IOURING=1 probe wrapper
static inline int rt_uring_on(void) {
    return rt_os_uring_on(rt_tracing());
}

// core: id=runtime.rt_reactor.rt_uring_reap cost=On alloc=bounded syscalls=0 hot=none tune=drains completed io_uring CQEs and enqueues waiting riverflows
static inline void rt_uring_reap(void) {
    int tid = -1;
    while (rt_os_uring_reap_one(&tid)) {
        if (tid >= 0 && tid < rt_ntasks && rt_tasks[tid] != &rt_dead_task && rt_tasks[tid]->status == ST_WFD) {
            rt_tasks[tid]->fd_ready = 1;
            rt_enqueue(tid);
        }
    }
}

// core: id=runtime.rt_reactor.rt_uring_flush cost=syscall alloc=bounded syscalls=1 hot=none tune=submits staged io_uring SQEs in one batch and reaps ready CQEs
static inline void rt_uring_flush(void) {
    if (rt_os_uring_pending_count() > 0) {
        if (rt_os_uring_submit(0) > 0) RT_SYS(RT_SYS_WRITE);
    }
    rt_uring_reap();
}

// core: id=runtime.rt_reactor.rt_uring_cleanup cost=syscall alloc=no syscalls=1 hot=none tune=unregisters and releases io_uring resources at exit
static inline void rt_uring_cleanup(void) {
    if (rt_uring_ep_reg && rt_ep_fd >= 0 && rt_os_uring_fd() >= 0) {
        rt_os_rx_forget(rt_ep_fd, rt_os_uring_fd());
        rt_uring_ep_reg = 0;
    }
    rt_os_uring_cleanup();
}

// core: id=runtime.rt_reactor.rt_sel_try_claim_raw cost=On alloc=bounded syscalls=0 hot=none tune=atomically claims ST_WSELECT winner, detaches select/cancel/deadline links, and enqueues
static inline int rt_sel_try_claim_raw(int tid, int arm_idx) {
    rt_task* t = rt_tasks[tid];
    if (t == &rt_dead_task || t->status != ST_WSELECT || t->sel_winner >= 0) return 0;
    t->sel_winner = arm_idx;
    t->sel_ctx_dl_ns = 0;
    rt_sel_detach_all(tid);
    rt_cwait_detach(tid);
    if (t->wait_deadline_ns != 0) {
        rt_dl_heap_remove(tid);
        t->wait_deadline_ns = 0;
        rt_ndl--;
    }
    t->status = ST_READY;
    rt_enqueue(tid);
    return 1;
}

// core: id=runtime.rt_reactor.rt_sel_cancel_cleanup cost=On alloc=bounded syscalls=0 hot=none tune=detaches cancelled ST_WSELECT riverflow before transitioning to ST_READY
static inline void rt_sel_cancel_cleanup(int tid) {
    rt_task* t = rt_tasks[tid];
    if (t == &rt_dead_task || t->status != ST_WSELECT) return;
    rt_sel_detach_all(tid);
    rt_cwait_detach(tid);
    if (t->wait_deadline_ns != 0) {
        rt_dl_heap_remove(tid);
        t->wait_deadline_ns = 0;
        rt_ndl--;
    }
    t->sel_winner = -1;
    t->sel_nodes = NULL;
    t->sel_n = 0;
    t->sel_after_arm = -1;
    t->sel_ctx_arm = -1;
    t->sel_ctx_dl_ns = 0;
    t->status = ST_READY;
    rt_enqueue(tid);
}

/* Clock source for net_deadline: real monotonic time in production builds; virtual in --test-clock and seeded builds. */
static uint64_t (*rt_dl_virt_clock)(void) = NULL;

// core: id=runtime.rt_reactor.rt_sim_dl_clock_ns cost=O1 alloc=no syscalls=0 hot=none tune=seeded virtual monotonic nanoseconds matching interp/MIR
static inline uint64_t rt_sim_dl_clock_ns(void) {
    return (uint64_t)(rt_sim_mono0 + (int64_t)rt_sim_tick) * 1000000ull;
}

/* O(1) peek of the nearest deadline in the 4-ary min-heap (B-2405) or B-2395 drain timer. Returns ms (>= 0), or -1 when none. */
// core: id=runtime.rt_reactor.rt_dl_wait_ms cost=O1 alloc=no syscalls=1 hot=none tune=O(1) peek of 4-ary deadline min-heap root and active drain deadline
static inline int rt_dl_wait_ms(void) {
    uint64_t now, best = 0;
    if (rt_dl_heap_n > 0) best = rt_tasks[rt_dl_heap[0]]->wait_deadline_ns;
    if (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0) {
        best = rt_ctx_min_nonzero(best, rt_drain_dl_ns);
    }
    if (best == 0) return -1;
    now = rt_dl_clock_ns();
    if (best <= now) return 0;
    if (rt_dl_has_virtual_clock()) return -1;
    if ((best - now) / 1000000ull > 2000000000ull) return 2000000000;
    return (int)((best - now + 999999ull) / 1000000ull);
}

/* Pops every riverflow whose deadline has passed from the 4-ary min-heap and enqueues it (or claims ST_WSELECT). */
// core: id=runtime.rt_reactor.rt_dl_expire cost=On alloc=bounded syscalls=1 hot=none tune=pops expired entries from 4-ary deadline min-heap and handles drain grace expiry
static inline void rt_dl_expire(void) {
    uint64_t now;
    int has_drain = (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0);
    if (rt_dl_heap_n == 0 && !has_drain) return;
    now = rt_dl_clock_ns();
    if (has_drain && now >= rt_drain_dl_ns) {
        rt_drain_to_stopped(rt_drain_sig);
    }
    while (rt_dl_heap_n > 0) {
        int id = rt_dl_heap[0];
        rt_task* t = rt_tasks[id];
        if (t->wait_deadline_ns > now) break;
        if (t->status == ST_WSELECT) {
            if (!t->queued) {
                int arm = -1;
                uint64_t ctx_dl = t->sel_ctx_dl_ns > 0 ? t->sel_ctx_dl_ns : rt_ctx_top_deadline_ns(id);
                if (t->sel_ctx_arm >= 0 && (t->sel_after_arm < 0 || (ctx_dl > 0 && ctx_dl <= now))) {
                    arm = t->sel_ctx_arm;
                } else if (t->sel_after_arm >= 0) {
                    arm = t->sel_after_arm;
                } else if (t->sel_ctx_arm >= 0) {
                    arm = t->sel_ctx_arm;
                }
                if (arm >= 0) {
                    (void)rt_sel_try_claim_raw(id, arm);
                    continue;
                }
            }
            rt_dl_heap_remove(id);
            t->wait_deadline_ns = 0;
            t->sel_ctx_dl_ns = 0;
            rt_ndl--;
            continue;
        }
        rt_dl_heap_remove(id);
        if (t->status == ST_WFD && !t->queued) {
            t->timed_out = 1;
            rt_enqueue(id);
        }
    }
}

/* B-1147 (lane 393): a safe point for the SIGTERM leak check of an AddressSanitizer build (rt_term_safe_point, rt_main.h): ordinary
   code, with no allocator lock held. Empty in every other build, where the SIGTERM handler ends the process itself. */
#if RT_ASAN
static inline void rt_term_safe_point(void);
#define RT_TERM_POINT() rt_term_safe_point()
#else
#define RT_TERM_POINT() ((void)0)
#endif

/* Waits until a descriptor of a waiting riverflow, SIGTERM drain fd, or io_uring CQ is ready. False when none waits. */
// core: id=runtime.rt_reactor.rt_poll_fds cost=syscall alloc=bounded syscalls=1 hot=cg-produce,cg-fetch tune=persistent reactor (epoll/kqueue) by default; batches io_uring SQEs and watches SIGTERM fd without polling
static inline int rt_poll_fds(int nowait) {
    int n = 0;
    int k;
    int j = 0;
    int r;
    int watch_term;
    int term_wait;
    int watch_uring;
    int has_dl;
    rt_os_pollitem* pf;
    int* who;
    if (rt_os_uring_has_work()) {
        rt_uring_flush();
        if (rt_qn > 0) {
            rt_dl_expire();
            return 1;
        }
    }
    watch_term = (rt_term_fd >= 0 && (!rt_term_delivered || (rt_drain_active && rt_drain_phase < 2)));
    term_wait = rt_term_waiting();
    watch_uring = rt_os_uring_has_work() && rt_os_uring_fd() >= 0;
    has_dl = (rt_dl_heap_n > 0) || (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0);
    if (rt_ep_on() && rt_npollonly == 0) {
        rt_os_rxev ready[128];
        if (rt_nwfd == 0 && !term_wait && !watch_uring && !has_dl) return 0;
        if (watch_term && !rt_term_ep_reg) {
            if (rt_os_rx_set(rt_ep_fd, rt_term_fd, 0, 0) == 0) rt_term_ep_reg = 1;
        }
        if (watch_uring && !rt_uring_ep_reg) {
            if (rt_os_rx_set(rt_ep_fd, rt_os_uring_fd(), 0, 0) == 0) rt_uring_ep_reg = 1;
        }
        do {
            int ms = nowait ? 0 : rt_dl_wait_ms();
#ifdef RT_PROFILER
            rt_sample_wait(1);
#endif
            r = ms < 0 ? rt_os_rx_wait(rt_ep_fd, ready, 128) : rt_os_rx_wait_ms(rt_ep_fd, ready, 128, ms);
#ifdef RT_PROFILER
            rt_sample_wait(0);
#endif
            RT_SYS(RT_SYS_POLL);
            if (r < 0) RT_TERM_POINT(); /* an idle program takes SIGTERM inside the wait, which returns EINTR (B-1147) */
        } while (r < 0 && rt_os_err() == RT_OS_E_INTR);
        if (r < 0) rt_fail_s("reactor wait failed");
        for (j = 0; j < r; j++) {
            int fd = rt_os_rx_fd(&ready[j]);
            rt_fdent* ent;
            int w;
            if (rt_term_fd >= 0 && fd == rt_term_fd) {
                rt_term_on_ready();
                continue;
            }
            if (rt_os_uring_fd() >= 0 && fd == rt_os_uring_fd()) {
                rt_uring_reap();
                continue;
            }
            ent = rt_fd_at_ro(fd);
            w = ent != NULL ? (int)ent->task : 0;
            if (w != 0) {
                rt_tasks[w - 1]->fd_ready = 1;
                rt_enqueue(w - 1);
            } else {
                /* Ready but nobody waits on it (level-triggered: it would report again at once): unregister. */
                rt_os_rx_forget(rt_ep_fd, fd);
                RT_SYS(RT_SYS_OTHER);
                if (ent != NULL) ent->ep_mode = 0;
            }
        }
        rt_dl_expire();
        return 1;
    }
    for (k = 0; k < rt_ntasks; k++)
        if (rt_tasks[k]->status == ST_WFD && rt_tasks[k]->uring_slot < 0) n++;
    if (n == 0 && !term_wait && !watch_uring && !has_dl) return 0;
    {
        int total_pf = n + (watch_term ? 1 : 0) + (watch_uring ? 1 : 0);
        int term_idx = -1, uring_idx = -1;
        pf = (rt_os_pollitem*)malloc(sizeof(rt_os_pollitem) * (size_t)(total_pf > 0 ? total_pf : 1));
        who = (int*)malloc(sizeof(int) * (size_t)(n > 0 ? n : 1));
        if (pf == NULL || who == NULL) rt_fail_s("out of memory");
        for (k = 0; k < rt_ntasks; k++) {
            rt_task* t = rt_tasks[k];
            if (t->status != ST_WFD || t->uring_slot >= 0) continue;
            rt_os_poll_set(&pf[j], t->wait_arg, t->wait_write);
            who[j] = k;
            j++;
        }
        if (watch_term) {
            term_idx = j;
            rt_os_poll_set(&pf[j++], rt_term_fd, 0);
        }
        if (watch_uring) {
            uring_idx = j;
            rt_os_poll_set(&pf[j++], rt_os_uring_fd(), 0);
        }
        do {
            {
                int ms = nowait ? 0 : rt_dl_wait_ms();
#ifdef RT_PROFILER
                rt_sample_wait(1);
#endif
                r = ms < 0 ? rt_os_poll_wait(pf, total_pf) : rt_os_poll_wait_ms(pf, total_pf, ms);
#ifdef RT_PROFILER
                rt_sample_wait(0);
#endif
            }
            RT_SYS(RT_SYS_POLL);
            if (r < 0) RT_TERM_POINT(); /* as above (B-1147) */
        } while (r < 0 && rt_os_err() == RT_OS_E_INTR);
        if (r < 0) rt_fail_s("wait failed");
        for (j = 0; j < n; j++)
            if (rt_os_poll_ready(&pf[j])) { rt_tasks[who[j]]->fd_ready = 1; rt_enqueue(who[j]); }
        if (term_idx >= 0 && rt_os_poll_ready(&pf[term_idx])) rt_term_on_ready();
        if (uring_idx >= 0 && rt_os_poll_ready(&pf[uring_idx])) rt_uring_reap();
        rt_dl_expire();
        free(pf);
        free(who);
    }
    return 1;
}
