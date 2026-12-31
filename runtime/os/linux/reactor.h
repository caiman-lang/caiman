// area: os/linux/reactor: epoll (persistent readiness set) and poll(2) (one-shot wait over a set)
// Part of the embedded C runtime (runtime/os/linux/index.h lists the order). Lines starting with // are not embedded.
/* A persistent set: descriptors are registered once (level-triggered) and a wait returns the ready ones. Open returns
   a handle >= 0, or -1 when the platform has none (the caller then uses rt_os_poll_wait). */
static inline int rt_os_rx_open(void) { return epoll_create1(EPOLL_CLOEXEC); }
/* Registers fd for readable (write 0) or writable (write 1); modify 1 when fd is already registered. 0 ok, 1 failed. */
// core: id=runtime.reactor.rt_os_rx_set cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_rx_set(int h, int fd, int write, int modify) {
    struct epoll_event ev;
    memset(&ev, 0, sizeof ev);
    ev.events = write ? EPOLLOUT : EPOLLIN;
    ev.data.fd = fd;
    return epoll_ctl(h, modify ? EPOLL_CTL_MOD : EPOLL_CTL_ADD, fd, &ev) == 0 ? 0 : 1;
}
static inline void rt_os_rx_forget(int h, int fd) { epoll_ctl(h, EPOLL_CTL_DEL, fd, NULL); }
/* Waits without a timeout for at least one registered descriptor; stores up to max ready events in evs (the event type
   is the platform's own, as rt_os_pollitem is) and returns the count (>= 1), or -1 (RT_OS_E_INTR: the caller waits
   again). rt_os_rx_fd gives the descriptor of an event. */
typedef struct epoll_event rt_os_rxev;
static inline int rt_os_rx_wait(int h, rt_os_rxev* evs, int max) { return epoll_wait(h, evs, max, -1); }
static inline int rt_os_rx_fd(const rt_os_rxev* ev) { return ev->data.fd; }
/* Lane 135 N4: the same waits with a timeout in milliseconds (ms >= 0); the old signatures above are unchanged. A wait
   that times out returns 0 ready descriptors (rx) or 0 with no item ready (poll). */
static inline int rt_os_rx_wait_ms(int h, rt_os_rxev* evs, int max, int ms) { return epoll_wait(h, evs, max, ms); }
/* One-shot wait over a set, no registration. The item type is the platform's own (here a struct pollfd, so the wait
   needs no copy): the caller sets each item, waits, then asks which are ready. wait: 0 ok, -1 failed (RT_OS_E_INTR: the
   caller waits again). */
typedef struct pollfd rt_os_pollitem;
// core: id=runtime.reactor.rt_os_poll_set cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_os_poll_set(rt_os_pollitem* it, int fd, int write) {
    it->fd = fd;
    it->events = write ? POLLOUT : POLLIN;
    it->revents = 0;
}
static inline int rt_os_poll_ready(const rt_os_pollitem* it) { return it->revents != 0; }
static inline int rt_os_poll_wait(rt_os_pollitem* it, int n) { return poll(it, (nfds_t)n, -1) < 0 ? -1 : 0; }
static inline int rt_os_poll_wait_ms(rt_os_pollitem* it, int n, int ms) { return poll(it, (nfds_t)n, ms) < 0 ? -1 : 0; }

/* Opt-in Linux io_uring batched send fast path (B-2429, AUD-G04): raw syscalls + linux/io_uring.h, zero -luring dep.
   Probed once only when CAIMAN_IOURING=1. Each send slice is copied into a CQE-owned pool slot freed/recycled only on
   CQE completion (never reading borrowed rt_bytes after submission). On ENOSYS/EPERM/EOPNOTSUPP, disables io_uring,
   emits one stderr trace line when tracing, and falls back transparently to epoll + write(2)/writev(2). */
#include <sys/syscall.h>
#include <linux/io_uring.h>

#define RT_OS_URING_ENTRIES 256
#define RT_OS_URING_SLOTS 256
#define RT_OS_URING_FLUSH_THRESH 128
#define RT_OS_URING_MAX_COPY 65536
#define RT_OS_URING_INIT_BUF 4096

typedef struct {
    uint8_t* buf;
    size_t cap;
    size_t len;
    int fd;
    int task_id;
    int32_t res;
    uint32_t sqe_idx;
    uint32_t sq_seq; /* unmasked SQ tail captured before commit; unsubmitted iff (int32_t)(sq_seq - sq_head) >= 0 */
    uint8_t state; /* 0 FREE, 1 IN_FLIGHT, 2 COMPLETED, 3 CANCELLED_IN_FLIGHT */
} rt_os_uring_slot;

/* One global per line (split_runtime_pass requirement). */
static int rt_os_uring_state = 0; /* 0 unprobed, 1 active, -1 unavailable/disabled */
static int rt_os_uring_ring_fd = -1;
static int rt_os_uring_single_mmap = 0;
static void* rt_os_uring_sq_ptr = NULL;
static size_t rt_os_uring_sq_sz = 0;
static void* rt_os_uring_cq_ptr = NULL;
static size_t rt_os_uring_cq_sz = 0;
static struct io_uring_sqe* rt_os_uring_sqes = NULL;
static size_t rt_os_uring_sqes_sz = 0;
static uint32_t* rt_os_uring_sq_head = NULL;
static uint32_t* rt_os_uring_sq_tail = NULL;
static uint32_t* rt_os_uring_sq_mask = NULL;
static uint32_t* rt_os_uring_sq_array = NULL;
static uint32_t* rt_os_uring_cq_head = NULL;
static uint32_t* rt_os_uring_cq_tail = NULL;
static uint32_t* rt_os_uring_cq_mask = NULL;
static struct io_uring_cqe* rt_os_uring_cqes = NULL;
static rt_os_uring_slot* rt_os_uring_slots = NULL;
static int rt_os_uring_pending = 0;
static int rt_os_uring_inflight = 0;
static int rt_os_uring_next_hint = 0;
static int rt_os_uring_sim_err = 0;
static uint64_t rt_os_uring_submits = 0;
static uint64_t rt_os_uring_batches = 0;
static uint64_t rt_os_uring_cancels = 0;
static uint64_t rt_os_uring_fallbacks = 0;

// core: id=runtime.reactor.rt_os_uring_on cost=syscall alloc=bounded syscalls=1 hot=none tune=probes io_uring once when CAIMAN_IOURING=1; falls back cleanly on ENOSYS/EPERM/EOPNOTSUPP
static inline int rt_os_uring_on(int tracing) {
    if (__builtin_expect(rt_os_uring_state != 0, 1)) return rt_os_uring_state == 1;
    {
        const char* env = getenv("CAIMAN_IOURING");
        if (env == NULL || env[0] != '1') {
            rt_os_uring_state = -1;
            return 0;
        }
    }
#if defined(__NR_io_uring_setup) && defined(__NR_io_uring_enter)
    {
        struct io_uring_params p;
        int fd, e = 0;
        size_t sq_sz, cq_sz, sqes_sz;
        void* sqp = MAP_FAILED;
        void* cqp = MAP_FAILED;
        void* sqesp = MAP_FAILED;
        if (rt_os_uring_sim_err != 0) {
            e = rt_os_uring_sim_err;
            fd = -1;
        } else {
            memset(&p, 0, sizeof p);
            fd = (int)syscall(__NR_io_uring_setup, (unsigned)RT_OS_URING_ENTRIES, &p);
            if (fd < 0) e = errno;
        }
        if (fd < 0) {
            rt_os_uring_state = -1;
            rt_os_uring_fallbacks++;
            if (tracing) fprintf(stderr, "trace: reactor: io_uring unavailable (errno=%d), falling back to epoll\n", e);
            return 0;
        }
        fcntl(fd, F_SETFD, FD_CLOEXEC);
        sq_sz = (size_t)p.sq_off.array + (size_t)p.sq_entries * sizeof(uint32_t);
        cq_sz = (size_t)p.cq_off.cqes + (size_t)p.cq_entries * sizeof(struct io_uring_cqe);
        if ((p.features & IORING_FEAT_SINGLE_MMAP) != 0) {
            if (cq_sz > sq_sz) sq_sz = cq_sz;
            cq_sz = sq_sz;
        }
        sqes_sz = (size_t)p.sq_entries * sizeof(struct io_uring_sqe);
        sqp = mmap(NULL, sq_sz, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, fd, (off_t)IORING_OFF_SQ_RING);
        if (sqp == MAP_FAILED) {
            e = errno;
            close(fd);
            rt_os_uring_state = -1;
            rt_os_uring_fallbacks++;
            if (tracing) fprintf(stderr, "trace: reactor: io_uring mmap failed (errno=%d), falling back to epoll\n", e);
            return 0;
        }
        if ((p.features & IORING_FEAT_SINGLE_MMAP) != 0) {
            cqp = sqp;
        } else {
            cqp = mmap(NULL, cq_sz, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, fd, (off_t)IORING_OFF_CQ_RING);
            if (cqp == MAP_FAILED) {
                e = errno;
                munmap(sqp, sq_sz);
                close(fd);
                rt_os_uring_state = -1;
                rt_os_uring_fallbacks++;
                if (tracing) fprintf(stderr, "trace: reactor: io_uring cq mmap failed (errno=%d), falling back to epoll\n", e);
                return 0;
            }
        }
        sqesp = mmap(NULL, sqes_sz, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_POPULATE, fd, (off_t)IORING_OFF_SQES);
        if (sqesp == MAP_FAILED) {
            e = errno;
            if ((p.features & IORING_FEAT_SINGLE_MMAP) == 0) munmap(cqp, cq_sz);
            munmap(sqp, sq_sz);
            close(fd);
            rt_os_uring_state = -1;
            rt_os_uring_fallbacks++;
            if (tracing) fprintf(stderr, "trace: reactor: io_uring sqes mmap failed (errno=%d), falling back to epoll\n", e);
            return 0;
        }
        rt_os_uring_slots = (rt_os_uring_slot*)calloc(RT_OS_URING_SLOTS, sizeof(rt_os_uring_slot));
        if (rt_os_uring_slots == NULL) {
            munmap(sqesp, sqes_sz);
            if ((p.features & IORING_FEAT_SINGLE_MMAP) == 0) munmap(cqp, cq_sz);
            munmap(sqp, sq_sz);
            close(fd);
            rt_os_uring_state = -1;
            rt_os_uring_fallbacks++;
            return 0;
        }
        rt_os_uring_ring_fd = fd;
        rt_os_uring_single_mmap = (p.features & IORING_FEAT_SINGLE_MMAP) != 0 ? 1 : 0;
        rt_os_uring_sq_ptr = sqp;
        rt_os_uring_sq_sz = sq_sz;
        rt_os_uring_cq_ptr = cqp;
        rt_os_uring_cq_sz = cq_sz;
        rt_os_uring_sqes = (struct io_uring_sqe*)sqesp;
        rt_os_uring_sqes_sz = sqes_sz;
        rt_os_uring_sq_head = (uint32_t*)((char*)sqp + p.sq_off.head);
        rt_os_uring_sq_tail = (uint32_t*)((char*)sqp + p.sq_off.tail);
        rt_os_uring_sq_mask = (uint32_t*)((char*)sqp + p.sq_off.ring_mask);
        rt_os_uring_sq_array = (uint32_t*)((char*)sqp + p.sq_off.array);
        rt_os_uring_cq_head = (uint32_t*)((char*)cqp + p.cq_off.head);
        rt_os_uring_cq_tail = (uint32_t*)((char*)cqp + p.cq_off.tail);
        rt_os_uring_cq_mask = (uint32_t*)((char*)cqp + p.cq_off.ring_mask);
        rt_os_uring_cqes = (struct io_uring_cqe*)((char*)cqp + p.cq_off.cqes);
        rt_os_uring_pending = 0;
        rt_os_uring_inflight = 0;
        rt_os_uring_next_hint = 0;
        rt_os_uring_state = 1;
        return 1;
    }
#else
    rt_os_uring_state = -1;
    rt_os_uring_fallbacks++;
    if (tracing) fprintf(stderr, "trace: reactor: io_uring unsupported by headers, falling back to epoll\n");
    return 0;
#endif
}

static inline int rt_os_uring_fd(void) { return rt_os_uring_ring_fd; }
static inline int rt_os_uring_has_work(void) { return rt_os_uring_state == 1 && (rt_os_uring_pending > 0 || rt_os_uring_inflight > 0); }
static inline int rt_os_uring_pending_count(void) { return rt_os_uring_pending; }
static inline int rt_os_uring_inflight_count(void) { return rt_os_uring_inflight; }

// core: id=runtime.reactor.rt_os_uring_submit cost=syscall alloc=no syscalls=1 hot=none tune=flushes staged SQEs with one io_uring_enter syscall
static inline int rt_os_uring_submit(int min_complete) {
#if defined(__NR_io_uring_setup) && defined(__NR_io_uring_enter)
    int to_sub;
    unsigned flags;
    long r;
    if (rt_os_uring_state != 1) return 0;
    to_sub = rt_os_uring_pending;
    if (to_sub <= 0 && min_complete <= 0) return 0;
    flags = min_complete > 0 ? IORING_ENTER_GETEVENTS : 0u;
    do {
        r = syscall(__NR_io_uring_enter, rt_os_uring_ring_fd, (unsigned)to_sub, (unsigned)min_complete, flags, NULL, (size_t)0);
    } while (r < 0 && errno == EINTR);
    if (r < 0) return -1;
    if (to_sub > 0) {
        if ((int)r >= rt_os_uring_pending) rt_os_uring_pending = 0;
        else rt_os_uring_pending -= (int)r;
        rt_os_uring_batches++;
    }
    return 1;
#else
    (void)min_complete;
    return 0;
#endif
}

// core: id=runtime.reactor.rt_os_uring_alloc_slot cost=O1 alloc=bounded syscalls=0 hot=none tune=allocates a free CQE-owned buffer pool slot
static inline int rt_os_uring_alloc_slot(size_t need) {
    int k;
    for (k = 0; k < RT_OS_URING_SLOTS; k++) {
        int idx = (rt_os_uring_next_hint + k) & (RT_OS_URING_SLOTS - 1);
        rt_os_uring_slot* s = &rt_os_uring_slots[idx];
        if (s->state == 0) {
            if (s->cap < need) {
                size_t ncap = s->cap ? s->cap : RT_OS_URING_INIT_BUF;
                uint8_t* nb;
                while (ncap < need) ncap *= 2;
                nb = (uint8_t*)realloc(s->buf, ncap);
                if (nb == NULL) return -1;
                s->buf = nb;
                s->cap = ncap;
            }
            rt_os_uring_next_hint = (idx + 1) & (RT_OS_URING_SLOTS - 1);
            return idx;
        }
    }
    return -1;
}

// core: id=runtime.reactor.rt_os_uring_sqe_next cost=O1 alloc=no syscalls=0 hot=none tune=acquires next user-space SQE slot if ring has room
static inline struct io_uring_sqe* rt_os_uring_sqe_next(uint32_t* idx_out) {
    uint32_t head = __atomic_load_n(rt_os_uring_sq_head, __ATOMIC_ACQUIRE);
    uint32_t tail = *rt_os_uring_sq_tail;
    uint32_t mask = *rt_os_uring_sq_mask;
    if ((tail - head) > mask) return NULL;
    *idx_out = tail & mask;
    return &rt_os_uring_sqes[*idx_out];
}

// core: id=runtime.reactor.rt_os_uring_sqe_commit cost=O1 alloc=no syscalls=0 hot=none tune=publishes SQE into SQ ring with release barrier
static inline void rt_os_uring_sqe_commit(uint32_t idx) {
    uint32_t tail = *rt_os_uring_sq_tail;
    uint32_t mask = *rt_os_uring_sq_mask;
    rt_os_uring_sq_array[tail & mask] = idx;
    __atomic_store_n(rt_os_uring_sq_tail, tail + 1u, __ATOMIC_RELEASE);
    rt_os_uring_pending++;
}

// core: id=runtime.reactor.rt_os_uring_stage_send cost=On alloc=bounded syscalls=0 hot=none tune=copies send bytes into CQE-owned pool slot and stages IORING_OP_SEND SQE
static inline int rt_os_uring_stage_send(int fd, const void* buf, size_t len, int task_id) {
#if defined(__NR_io_uring_setup) && defined(__NR_io_uring_enter)
    int slot_idx;
    uint32_t sqe_idx;
    struct io_uring_sqe* sqe;
    rt_os_uring_slot* s;
    if (rt_os_uring_state != 1 || len == 0 || len > RT_OS_URING_MAX_COPY) return -1;
    sqe = rt_os_uring_sqe_next(&sqe_idx);
    if (sqe == NULL) return -1;
    slot_idx = rt_os_uring_alloc_slot(len);
    if (slot_idx < 0) return -1;
    s = &rt_os_uring_slots[slot_idx];
    memcpy(s->buf, buf, len);
    s->len = len;
    s->fd = fd;
    s->task_id = task_id;
    s->res = 0;
    s->sqe_idx = sqe_idx;
    s->sq_seq = *rt_os_uring_sq_tail;
    s->state = 1;
    memset(sqe, 0, sizeof *sqe);
    sqe->opcode = IORING_OP_SEND;
    sqe->fd = fd;
    sqe->addr = (uint64_t)(uintptr_t)s->buf;
    sqe->len = (uint32_t)len;
    sqe->msg_flags = MSG_NOSIGNAL;
    sqe->user_data = (uint64_t)(slot_idx + 1);
    rt_os_uring_sqe_commit(sqe_idx);
    rt_os_uring_inflight++;
    rt_os_uring_submits++;
    return slot_idx;
#else
    (void)fd; (void)buf; (void)len; (void)task_id;
    return -1;
#endif
}

// core: id=runtime.reactor.rt_os_uring_stage_iov cost=On alloc=bounded syscalls=0 hot=none tune=coalesces iov slices into CQE-owned pool slot and stages IORING_OP_SEND SQE
static inline int rt_os_uring_stage_iov(int fd, const rt_os_iov* iov, int niov, size_t total_len, int task_id) {
#if defined(__NR_io_uring_setup) && defined(__NR_io_uring_enter)
    int slot_idx, i;
    uint32_t sqe_idx;
    struct io_uring_sqe* sqe;
    rt_os_uring_slot* s;
    size_t pos = 0;
    if (rt_os_uring_state != 1 || total_len == 0 || total_len > RT_OS_URING_MAX_COPY) return -1;
    sqe = rt_os_uring_sqe_next(&sqe_idx);
    if (sqe == NULL) return -1;
    slot_idx = rt_os_uring_alloc_slot(total_len);
    if (slot_idx < 0) return -1;
    s = &rt_os_uring_slots[slot_idx];
    for (i = 0; i < niov; i++) {
        if (iov[i].iov_len > 0) {
            memcpy(s->buf + pos, iov[i].iov_base, iov[i].iov_len);
            pos += iov[i].iov_len;
        }
    }
    s->len = pos;
    s->fd = fd;
    s->task_id = task_id;
    s->res = 0;
    s->sqe_idx = sqe_idx;
    s->sq_seq = *rt_os_uring_sq_tail;
    s->state = 1;
    memset(sqe, 0, sizeof *sqe);
    sqe->opcode = IORING_OP_SEND;
    sqe->fd = fd;
    sqe->addr = (uint64_t)(uintptr_t)s->buf;
    sqe->len = (uint32_t)pos;
    sqe->msg_flags = MSG_NOSIGNAL;
    sqe->user_data = (uint64_t)(slot_idx + 1);
    rt_os_uring_sqe_commit(sqe_idx);
    rt_os_uring_inflight++;
    rt_os_uring_submits++;
    return slot_idx;
#else
    (void)fd; (void)iov; (void)niov; (void)total_len; (void)task_id;
    return -1;
#endif
}

// core: id=runtime.reactor.rt_os_uring_reap_one cost=O1 alloc=no syscalls=0 hot=none tune=reaps one CQE; recycles cancelled CQE-owned slots on completion
static inline int rt_os_uring_reap_one(int* task_id_out) {
#if defined(__NR_io_uring_setup) && defined(__NR_io_uring_enter)
    uint32_t head, tail;
    struct io_uring_cqe* cqe;
    uint64_t ud;
    int32_t res;
    if (rt_os_uring_state != 1) return 0;
    head = *rt_os_uring_cq_head;
    tail = __atomic_load_n(rt_os_uring_cq_tail, __ATOMIC_ACQUIRE);
    if (head == tail) return 0;
    cqe = &rt_os_uring_cqes[head & *rt_os_uring_cq_mask];
    ud = cqe->user_data;
    res = cqe->res;
    __atomic_store_n(rt_os_uring_cq_head, head + 1u, __ATOMIC_RELEASE);
    *task_id_out = -1;
    if ((ud >> 63) != 0 || ud == 0) return 1; /* cancel CQE or internal */
    {
        int idx = (int)(ud - 1u);
        if (idx >= 0 && idx < RT_OS_URING_SLOTS) {
            rt_os_uring_slot* s = &rt_os_uring_slots[idx];
            if (s->state == 3) {
                /* Cancelled in-flight op completed: CQE-owned buffer is now safe to recycle (AUD-G04). */
                s->state = 0;
                s->task_id = -1;
                if (rt_os_uring_inflight > 0) rt_os_uring_inflight--;
            } else if (s->state == 1) {
                s->res = res;
                s->state = 2;
                *task_id_out = s->task_id;
            }
        }
    }
    return 1;
#else
    (void)task_id_out;
    return 0;
#endif
}

// core: id=runtime.reactor.rt_os_uring_poll_slot cost=O1 alloc=no syscalls=0 hot=none tune=checks if a riverflow's CQE slot has completed
static inline int rt_os_uring_poll_slot(int slot_idx, int32_t* res_out) {
    if (rt_os_uring_state != 1 || slot_idx < 0 || slot_idx >= RT_OS_URING_SLOTS) return 0;
    if (rt_os_uring_slots[slot_idx].state == 2) {
        *res_out = rt_os_uring_slots[slot_idx].res;
        return 1;
    }
    return 0;
}

// core: id=runtime.reactor.rt_os_uring_release_slot cost=O1 alloc=no syscalls=0 hot=none tune=releases a completed CQE slot back to the pool
static inline void rt_os_uring_release_slot(int slot_idx) {
    if (rt_os_uring_state != 1 || slot_idx < 0 || slot_idx >= RT_OS_URING_SLOTS) return;
    if (rt_os_uring_slots[slot_idx].state == 2) {
        rt_os_uring_slots[slot_idx].state = 0;
        rt_os_uring_slots[slot_idx].task_id = -1;
        if (rt_os_uring_inflight > 0) rt_os_uring_inflight--;
    }
}

// core: id=runtime.reactor.rt_os_uring_cancel_slot cost=syscall alloc=no syscalls=1 hot=none tune=non-blocking IORING_OP_ASYNC_CANCEL; retains CQE-owned buffer until CQE arrives (G1, G7)
static inline void rt_os_uring_cancel_slot(int slot_idx) {
#if defined(__NR_io_uring_setup) && defined(__NR_io_uring_enter)
    rt_os_uring_slot* s;
    uint32_t sqe_idx;
    struct io_uring_sqe* sqe;
    if (rt_os_uring_state != 1 || slot_idx < 0 || slot_idx >= RT_OS_URING_SLOTS) return;
    s = &rt_os_uring_slots[slot_idx];
    if (s->state == 2) {
        s->state = 0;
        s->task_id = -1;
        if (rt_os_uring_inflight > 0) rt_os_uring_inflight--;
        return;
    }
    if (s->state != 1) return;
    s->state = 3; /* CANCELLED_IN_FLIGHT: buffer stays alive until CQE arrives */
    s->task_id = -1;
    rt_os_uring_cancels++;
    if (rt_os_uring_sq_head != NULL && rt_os_uring_sqes != NULL &&
        (int32_t)(s->sq_seq - __atomic_load_n(rt_os_uring_sq_head, __ATOMIC_ACQUIRE)) >= 0) {
        /* SQE is still staged in user space and not yet consumed by the kernel: overwrite in place with NOP
           so zero cancelled bytes are transmitted while keeping SQ indices contiguous and recycling on CQE. */
        sqe = &rt_os_uring_sqes[s->sqe_idx];
        memset(sqe, 0, sizeof *sqe);
        sqe->opcode = IORING_OP_NOP;
        sqe->user_data = (uint64_t)(slot_idx + 1);
        return;
    }
    sqe = rt_os_uring_sqe_next(&sqe_idx);
    if (sqe == NULL) {
        (void)rt_os_uring_submit(0);
        sqe = rt_os_uring_sqe_next(&sqe_idx);
    }
    if (sqe != NULL) {
        memset(sqe, 0, sizeof *sqe);
        sqe->opcode = IORING_OP_ASYNC_CANCEL;
        sqe->addr = (uint64_t)(slot_idx + 1);
        sqe->user_data = (UINT64_C(1) << 63) | (uint64_t)(slot_idx + 1);
        rt_os_uring_sqe_commit(sqe_idx);
        (void)rt_os_uring_submit(0); /* non-blocking submit (G7) */
    }
#else
    (void)slot_idx;
#endif
}

// core: id=runtime.reactor.rt_os_uring_cleanup cost=On alloc=no syscalls=1 hot=none tune=cancels and drains in-flight SQEs, closes io_uring fd, unmaps rings, frees CQE-owned pool buffers at exit
static inline void rt_os_uring_cleanup(void) {
    int i;
    if (rt_os_uring_state == 1 && rt_os_uring_ring_fd >= 0 && rt_os_uring_slots != NULL) {
        int tries = 0, tid = -1;
        for (i = 0; i < RT_OS_URING_SLOTS; i++) {
            if (rt_os_uring_slots[i].state == 1 || rt_os_uring_slots[i].state == 2) {
                rt_os_uring_cancel_slot(i);
            }
        }
        (void)rt_os_uring_submit(0);
        while ((rt_os_uring_inflight > 0 || rt_os_uring_pending > 0) && tries < 64) {
            while (rt_os_uring_reap_one(&tid)) {}
            if (rt_os_uring_inflight <= 0 && rt_os_uring_pending <= 0) break;
            if (rt_os_uring_submit(1) < 0) break;
            tries++;
        }
        while (rt_os_uring_reap_one(&tid)) {}
    }
    if (rt_os_uring_ring_fd >= 0) {
        close(rt_os_uring_ring_fd);
        rt_os_uring_ring_fd = -1;
    }
    if (rt_os_uring_sqes != NULL) {
        munmap(rt_os_uring_sqes, rt_os_uring_sqes_sz);
        rt_os_uring_sqes = NULL;
        rt_os_uring_sqes_sz = 0;
    }
    if (rt_os_uring_cq_ptr != NULL && !rt_os_uring_single_mmap) {
        munmap(rt_os_uring_cq_ptr, rt_os_uring_cq_sz);
    }
    if (rt_os_uring_sq_ptr != NULL) {
        munmap(rt_os_uring_sq_ptr, rt_os_uring_sq_sz);
    }
    rt_os_uring_sq_ptr = NULL;
    rt_os_uring_cq_ptr = NULL;
    rt_os_uring_sq_sz = 0;
    rt_os_uring_cq_sz = 0;
    rt_os_uring_single_mmap = 0;
    rt_os_uring_sq_head = NULL;
    rt_os_uring_sq_tail = NULL;
    rt_os_uring_sq_mask = NULL;
    rt_os_uring_sq_array = NULL;
    rt_os_uring_cq_head = NULL;
    rt_os_uring_cq_tail = NULL;
    rt_os_uring_cq_mask = NULL;
    rt_os_uring_cqes = NULL;
    if (rt_os_uring_slots != NULL) {
        for (i = 0; i < RT_OS_URING_SLOTS; i++) {
            if (rt_os_uring_slots[i].buf != NULL) free(rt_os_uring_slots[i].buf);
        }
        free(rt_os_uring_slots);
        rt_os_uring_slots = NULL;
    }
    rt_os_uring_pending = 0;
    rt_os_uring_inflight = 0;
    rt_os_uring_next_hint = 0;
    rt_os_uring_state = 0;
}

static inline int rt_os_uring_set_errno_from_res(int32_t res) { errno = res < 0 ? (int)(-res) : 0; return rt_os_err(); }
static inline void rt_os_uring_reset_for_test(int sim_err) { rt_os_uring_cleanup(); rt_os_uring_sim_err = sim_err; }
static inline uint64_t rt_os_uring_stat_submits(void) { return rt_os_uring_submits; }
static inline uint64_t rt_os_uring_stat_batches(void) { return rt_os_uring_batches; }
static inline uint64_t rt_os_uring_stat_cancels(void) { return rt_os_uring_cancels; }
static inline uint64_t rt_os_uring_stat_fallbacks(void) { return rt_os_uring_fallbacks; }
