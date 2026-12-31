// area: os/portable/reactor: no persistent set; poll(2) over the waiting descriptors
// Part of the embedded C runtime (runtime/os/portable/index.h lists the order). Lines starting with // are not embedded.
/* No persistent readiness set on this platform: open reports -1 and the reactor stays on the one-shot wait. The other
   three entry points exist so the code compiles; the reactor never calls them after a failed open. */
static inline int rt_os_rx_open(void) { return -1; }
static inline int rt_os_rx_set(int h, int fd, int write, int modify) {
    (void)h; (void)fd; (void)write; (void)modify;
    return 1;
}
static inline void rt_os_rx_forget(int h, int fd) {
    (void)h; (void)fd;
}
typedef struct { int fd; } rt_os_rxev;
static inline int rt_os_rx_wait(int h, rt_os_rxev* evs, int max) {
    (void)h; (void)evs; (void)max;
    return -1;
}
static inline int rt_os_rx_wait_ms(int h, rt_os_rxev* evs, int max, int ms) {
    (void)h; (void)evs; (void)max; (void)ms;
    return -1;
}
static inline int rt_os_rx_fd(const rt_os_rxev* ev) { return ev->fd; }
typedef struct pollfd rt_os_pollitem;
static inline void rt_os_poll_set(rt_os_pollitem* it, int fd, int write) {
    it->fd = fd;
    it->events = write ? POLLOUT : POLLIN;
    it->revents = 0;
}
static inline int rt_os_poll_ready(const rt_os_pollitem* it) { return it->revents != 0; }
static inline int rt_os_poll_wait(rt_os_pollitem* it, int n) { return poll(it, (nfds_t)n, -1) < 0 ? -1 : 0; }
static inline int rt_os_poll_wait_ms(rt_os_pollitem* it, int n, int ms) { return poll(it, (nfds_t)n, ms) < 0 ? -1 : 0; }

/* io_uring is Linux-only (DECISIONS 118.64, B-2429): no-op fallback stubs on portable. */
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
