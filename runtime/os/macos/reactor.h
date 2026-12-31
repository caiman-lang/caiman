// area: os/macos/reactor: kqueue (persistent readiness set), poll(2) (one-shot wait), and io_uring no-op stubs
// Part of the embedded C runtime (runtime/os/macos/index.h lists the order). Lines starting with // are not embedded.
/* Persistent kqueue readiness set (B-2405). Open returns a kqueue descriptor >= 0 with FD_CLOEXEC, or -1 on failure. */
static inline int rt_os_rx_open(void) {
    int kq = kqueue();
    if (kq >= 0) fcntl(kq, F_SETFD, FD_CLOEXEC);
    return kq;
}
/* Registers fd for readable (write 0) or writable (write 1); on modify != 0 deletes the opposite filter first so a
   two-step connect never leaves EVFILT_WRITE armed. 0 ok, 1 failed. */
static inline int rt_os_rx_set(int h, int fd, int write, int modify) {
    struct kevent kev;
    if (modify) {
        EV_SET(&kev, (uintptr_t)fd, write ? EVFILT_READ : EVFILT_WRITE, EV_DELETE, 0, 0, NULL);
        (void)kevent(h, &kev, 1, NULL, 0, NULL);
    }
    EV_SET(&kev, (uintptr_t)fd, write ? EVFILT_WRITE : EVFILT_READ, EV_ADD | EV_ENABLE, 0, 0, NULL);
    return kevent(h, &kev, 1, NULL, 0, NULL) == 0 ? 0 : 1;
}
/* Removes both read and write filters for fd from kqueue h (separate calls so ENOENT on one does not skip the other). */
static inline void rt_os_rx_forget(int h, int fd) {
    struct kevent kev;
    EV_SET(&kev, (uintptr_t)fd, EVFILT_READ, EV_DELETE, 0, 0, NULL);
    (void)kevent(h, &kev, 1, NULL, 0, NULL);
    EV_SET(&kev, (uintptr_t)fd, EVFILT_WRITE, EV_DELETE, 0, 0, NULL);
    (void)kevent(h, &kev, 1, NULL, 0, NULL);
}
typedef struct kevent rt_os_rxev;
static inline int rt_os_rx_wait(int h, rt_os_rxev* evs, int max) {
    return kevent(h, NULL, 0, evs, max, NULL);
}
static inline int rt_os_rx_wait_ms(int h, rt_os_rxev* evs, int max, int ms) {
    struct timespec ts;
    ts.tv_sec = ms / 1000;
    ts.tv_nsec = (long)(ms % 1000) * 1000000L;
    return kevent(h, NULL, 0, evs, max, &ts);
}
static inline int rt_os_rx_fd(const rt_os_rxev* ev) { return (int)ev->ident; }
/* One-shot wait over a set (poll fallback when CAIMAN_EPOLL=0 or a descriptor is refused by kqueue). */
typedef struct pollfd rt_os_pollitem;
static inline void rt_os_poll_set(rt_os_pollitem* it, int fd, int write) {
    it->fd = fd;
    it->events = write ? POLLOUT : POLLIN;
    it->revents = 0;
}
static inline int rt_os_poll_ready(const rt_os_pollitem* it) { return it->revents != 0; }
static inline int rt_os_poll_wait(rt_os_pollitem* it, int n) { return poll(it, (nfds_t)n, -1) < 0 ? -1 : 0; }
static inline int rt_os_poll_wait_ms(rt_os_pollitem* it, int n, int ms) { return poll(it, (nfds_t)n, ms) < 0 ? -1 : 0; }

/* io_uring is Linux-only (DECISIONS 118.64, B-2429): no-op fallback stubs on macOS. */
#define RT_OS_URING_FLUSH_THRESH 128
static inline int rt_os_uring_on(int tracing) { (void)tracing; return 0; }
static inline int rt_os_uring_fd(void) { return -1; }
static inline int rt_os_uring_has_work(void) { return 0; }
static inline int rt_os_uring_pending_count(void) { return 0; }
static inline int rt_os_uring_inflight_count(void) { return 0; }
static inline int rt_os_uring_submit(int min_complete) { (void)min_complete; return 0; }
static inline int rt_os_uring_stage_send(int fd, const void* buf, size_t len, int task_id) { (void)fd; (void)buf; (void)len; (void)task_id; return -1; }
static inline int rt_os_uring_stage_iov(int fd, const rt_os_iov* iov, int niov, size_t total_len, int task_id) { (void)fd; (void)iov; (void)niov; (void)total_len; (void)task_id; return -1; }
static inline int rt_os_uring_reap_one(int* task_id_out) { (void)task_id_out; return 0; }
static inline int rt_os_uring_poll_slot(int slot_idx, int32_t* res_out) { (void)slot_idx; (void)res_out; return 0; }
static inline void rt_os_uring_release_slot(int slot_idx) { (void)slot_idx; }
static inline void rt_os_uring_cancel_slot(int slot_idx) { (void)slot_idx; }
static inline int rt_os_uring_set_errno_from_res(int32_t res) { errno = res < 0 ? (int)(-res) : 0; return rt_os_err(); }
static inline void rt_os_uring_cleanup(void) {}
static inline void rt_os_uring_reset_for_test(int sim_err) { (void)sim_err; }
static inline uint64_t rt_os_uring_stat_submits(void) { return 0; }
static inline uint64_t rt_os_uring_stat_batches(void) { return 0; }
static inline uint64_t rt_os_uring_stat_cancels(void) { return 0; }
static inline uint64_t rt_os_uring_stat_fallbacks(void) { return 0; }
