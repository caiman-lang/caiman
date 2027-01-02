#ifndef _GNU_SOURCE
#define _GNU_SOURCE 1
#endif
/* caiman C backend: generated file. The runtime mirrors prototype/src/interp.rs. */
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <setjmp.h>

typedef unsigned char rt_unit;
/* The count header of a heap block (VALUE_LAYOUT L1, L2): word 0 is a 32-bit count and 32-bit flags, word 1 points at the
   type's descriptor. Flag bit 0 is the shared bit (counts are atomic from then on), bit 1 the immortal bit (never counted, never
   freed: a pinned Str, a static nullary variant). Its functions are in rt_hdr.h; the counted nodes of a recursive group
   (rt_rc.h) and a heap Str share it. */
#pragma GCC diagnostic ignored "-Wattributes"
typedef struct rt_desc { const char* name; size_t size; void (*drop)(void* node, void** wl); void (*share)(void* node, void*** stk, size_t* n, size_t* cap); } rt_desc;
typedef struct rt_hdr { uint32_t count; uint32_t flags; const rt_desc* desc; } rt_hdr;
enum { RT_F_SHARED = 1, RT_F_IMMORTAL = 2 };
/* A Str is text and a count header: `h` is NULL for a literal, argv text or any other static text, and for a view into other
   text; a heap Str is a block (header, then the text) that `h` points at. A compound literal (rt_str){ p, n } is static text. */
typedef struct { const char* p; size_t n; rt_hdr* h; } rt_str;
typedef struct { uint8_t* p; int64_t n; } rt_bytes;
typedef struct rt_fhdr { int fn; int state; void* ret; size_t retsz; struct rt_fhdr* child; } rt_fhdr;
typedef struct { char* p; size_t n; size_t cap; } rt_buf;

enum { RT_RET = 0, RT_CALL = 1, RT_SUSP = 2, RT_UNWOUND = 3 };
enum { POL_BLOCK = 0, POL_DROPNEWEST = 1, POL_DROPOLDEST = 2, POL_FAIL = 3 };
enum { ST_READY, ST_WSEND, ST_WRECV, ST_WJOIN, ST_WRACE, ST_WALL, ST_WFD, ST_DONE };
enum { STEP_SUSPENDED = 0, STEP_FINISHED = 1 };

int rt_step_dispatch(rt_fhdr* h);
void rt_frame_drop(rt_fhdr* h);
void rt_frame_enter(rt_fhdr* h); /* lane 522: registers a never-stepped frame's resource parameters for unwinding */

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <sys/mman.h>
#include <ucontext.h>
#include <signal.h>
#include <time.h>
#include <unistd.h>
#include <sys/time.h>
#include <sys/resource.h>
#include <sys/types.h>
#include <sys/stat.h>
#include <dirent.h>
#include <sys/socket.h>
#include <sys/epoll.h>
#include <sys/signalfd.h>
#include <sys/sendfile.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#define RT_OS_NAME "linux"
typedef void (*rt_os_sig_fn)(int);
/* What a failed rt_os call reports (rt_os_err, read right after the call). */
enum { RT_OS_E_OTHER = 0, RT_OS_E_INTR = 1, RT_OS_E_AGAIN = 2, RT_OS_E_NOTSUP = 3, RT_OS_E_INPROGRESS = 4 };
static inline int rt_os_err(void) {
    if (errno == EINTR) return RT_OS_E_INTR;
    if (errno == EAGAIN || errno == EWOULDBLOCK) return RT_OS_E_AGAIN;
    if (errno == EINVAL || errno == ENOSYS || errno == EOPNOTSUPP) return RT_OS_E_NOTSUP;
    if (errno == EINPROGRESS) return RT_OS_E_INPROGRESS;
    return RT_OS_E_OTHER;
}
/* Why a failed host call failed (lane 192, B-091): the IoError cause for an errno value (not 0), in the order of its
   variants: 1 NotFound, 2 Denied, 3 Closed, 4 TimedOut, 0 Failed (any other). The C backend reads errno right after the call. */
static inline int rt_os_cause_of(int e) {
    if (e == ENOENT || e == ENOTDIR) return 1;
    if (e == EACCES || e == EPERM || e == EROFS || e == EBADF) return 2;
    if (e == EPIPE || e == ECONNRESET || e == ENOTCONN) return 3;
    if (e == ETIMEDOUT) return 4;
    return 0;
}
/* A socket wait that ended by its net_deadline fails with the cause TimedOut (lane 369, B-1132): the runtime stores this
   in errno as the last thing before the failing call returns, and the C backend maps it with rt_os_cause_of. */
#define RT_OS_SET_TIMEDOUT() (errno = ETIMEDOUT)
#define RT_OS_SET_CANCELED() (errno = ECANCELED)
static inline int rt_os_is_canceled_err(int e) {
    return e == ECANCELED;
}
/* A call on a host handle that is not the current one of its descriptor number (closed, or the number was given to another
   file) fails with the cause Failed, before any system call (lane 487, DECISIONS 117.487): the runtime stores EIO, which
   rt_os_cause_of maps to Failed, and the C backend reads it as for any failed call. EBADF is not used: it means Denied. */
#define RT_OS_SET_STALE() (errno = EIO)
#define RT_OS_SET_BADF() (errno = EBADF)
static inline int rt_os_sanitize_stdin(void) {
    int fd;
    if (fcntl(0, F_GETFD) >= 0 || errno != EBADF) return 1;
    fd = open("/dev/null", O_RDONLY);
    if (fd > 0) {
        dup2(fd, 0);
        close(fd);
    }
    return 0;
}
/* Runs fn(arg) on a new stack of `bytes` bytes (its pages are committed as they are touched; the lowest page is a guard) and
   returns 0 when fn has returned, or -1 when no such stack could be made (nothing ran: the caller runs fn itself).
   Normal builds switch stacks on the same thread (makecontext), so the C library keeps its single-thread fast paths for read,
   write, send and poll (a second thread costs about 17 instructions on each: +1.4% on broker Fetch, lane 063). A build under
   AddressSanitizer runs fn on a thread instead, because ASan reports false positives on a swapped stack and prints a warning. */
static void (*rt_os_stack_fn)(void*);
static void* rt_os_stack_arg;
#ifdef __SANITIZE_ADDRESS__
/* Why the caller blocks SIGTERM, SIGUSR1, SIGPROF and SIGALRM (lane 461, RT2-02): Thread 0 sleeps in pthread_join and
   must not take process-directed profiler/dump/termination signals while the worker runs rt_main. */
static sigset_t rt_os_unmask;
static inline void* rt_os_stack_tramp(void* unused) {
    (void)unused;
    pthread_sigmask(SIG_UNBLOCK, &rt_os_unmask, NULL);
    rt_os_stack_fn(rt_os_stack_arg);
    return NULL;
}
static inline int rt_os_run_on_stack(size_t bytes, void (*fn)(void*), void* arg) {
    pthread_attr_t at;
    pthread_t th;
    sigset_t blk, old;
    int ok;
    if (pthread_attr_init(&at) != 0) return -1;
    if (pthread_attr_setstacksize(&at, bytes) != 0) {
        pthread_attr_destroy(&at);
        return -1;
    }
    rt_os_stack_fn = fn;
    rt_os_stack_arg = arg;
    sigemptyset(&blk);
    sigaddset(&blk, SIGTERM);
    sigaddset(&blk, SIGINT);
    sigaddset(&blk, SIGUSR1);
    sigaddset(&blk, SIGPROF);
    sigaddset(&blk, SIGALRM);
    pthread_sigmask(SIG_BLOCK, &blk, &old);
    sigemptyset(&rt_os_unmask);
    if (!sigismember(&old, SIGTERM)) sigaddset(&rt_os_unmask, SIGTERM);
    if (!sigismember(&old, SIGINT)) sigaddset(&rt_os_unmask, SIGINT);
    if (!sigismember(&old, SIGUSR1)) sigaddset(&rt_os_unmask, SIGUSR1);
    if (!sigismember(&old, SIGPROF)) sigaddset(&rt_os_unmask, SIGPROF);
    if (!sigismember(&old, SIGALRM)) sigaddset(&rt_os_unmask, SIGALRM);
    ok = pthread_create(&th, &at, rt_os_stack_tramp, NULL) == 0;
    pthread_attr_destroy(&at);
    if (ok) pthread_join(th, NULL);
    pthread_sigmask(SIG_SETMASK, &old, NULL); /* also on a failed create: the caller runs fn itself, with signals as they were */
    return ok ? 0 : -1;
}
#else
static ucontext_t rt_os_ctx_main, rt_os_ctx_big;
static inline void rt_os_stack_tramp(void) { rt_os_stack_fn(rt_os_stack_arg); }
static inline int rt_os_run_on_stack(size_t bytes, void (*fn)(void*), void* arg) {
    void* stk = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE | MAP_STACK, -1, 0);
    if (stk == MAP_FAILED) return -1;
    if (mprotect(stk, 4096, PROT_NONE) != 0 || getcontext(&rt_os_ctx_big) != 0) {
        munmap(stk, bytes);
        return -1;
    }
    rt_os_stack_fn = fn;
    rt_os_stack_arg = arg;
    rt_os_ctx_big.uc_stack.ss_sp = stk;
    rt_os_ctx_big.uc_stack.ss_size = bytes;
    rt_os_ctx_big.uc_link = &rt_os_ctx_main;
    makecontext(&rt_os_ctx_big, rt_os_stack_tramp, 0);
    swapcontext(&rt_os_ctx_main, &rt_os_ctx_big);
    munmap(stk, bytes);
    return 0;
}
#endif
static inline void rt_os_install_sig(int sig, rt_os_sig_fn h) {
    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = h;
    sa.sa_flags = SA_RESTART;
    sigemptyset(&sa.sa_mask);
    sigaddset(&sa.sa_mask, SIGTERM);
    sigaddset(&sa.sa_mask, SIGUSR1);
    sigaction(sig, &sa, NULL);
}
static inline void rt_os_on_term(rt_os_sig_fn h) { rt_os_install_sig(SIGTERM, h); }
static inline void rt_os_on_usr1(rt_os_sig_fn h) { rt_os_install_sig(SIGUSR1, h); }
/* A write to a closed peer must be an error return, not a signal that ends the process. */
static inline void rt_os_ignore_broken_pipe(void) { signal(SIGPIPE, SIG_IGN); }
/* Ends the process now: async-signal-safe, no atexit work. */
static inline void rt_os_exit_now(int code) { _exit(code); }
/* Raises RLIMIT_NOFILE soft limit up to min(rlim_max, max_cap) and returns the effective descriptor cap clamped to [64, max_cap]. */
static inline int rt_os_fd_cap_init(int max_cap) {
    struct rlimit rl;
    rlim_t cap_u = (rlim_t)(max_cap > 64 ? max_cap : 64);
    rlim_t target, eff;
    if (getrlimit(RLIMIT_NOFILE, &rl) != 0) return cap_u < 1024 ? (int)cap_u : 1024;
    target = cap_u;
    if (rl.rlim_max != RLIM_INFINITY && rl.rlim_max < target) target = rl.rlim_max;
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur < target) {
        struct rlimit nr = rl;
        nr.rlim_cur = target;
        if (setrlimit(RLIMIT_NOFILE, &nr) == 0) (void)getrlimit(RLIMIT_NOFILE, &rl);
    }
    eff = rl.rlim_cur;
    if (eff == RLIM_INFINITY || eff > cap_u) eff = cap_u;
    if (eff < 64) eff = 64;
    return (int)eff;
}
/* Non-polling SIGTERM/SIGINT descriptor (B-2412, B-2395): blocks SIGTERM and SIGINT on the scheduler thread and opens a non-blocking signalfd. */
static inline int rt_os_term_open(void) {
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGTERM);
    sigaddset(&mask, SIGINT);
    if (pthread_sigmask(SIG_BLOCK, &mask, NULL) != 0) return -1;
    return signalfd(-1, &mask, SFD_NONBLOCK | SFD_CLOEXEC);
}
static inline int rt_os_term_consume(int fd) {
    struct signalfd_siginfo si;
    for (;;) {
        ssize_t r = read(fd, &si, sizeof si);
        if (r == (ssize_t)sizeof si) return (si.ssi_signo == SIGINT) ? 2 : 15;
        if (r < 0 && errno == EINTR) continue;
        return 0;
    }
}
static inline void rt_os_term_close(int fd) {
    if (fd >= 0) close(fd);
}
static inline void rt_os_disarm_exit_guard(void) {
    struct itimerval guard;
    memset(&guard, 0, sizeof guard);
    signal(SIGALRM, SIG_IGN);
    setitimer(ITIMER_REAL, &guard, NULL);
}
/* Arms a one-shot guard that calls on_fire(SIGALRM) once after `ms` milliseconds (B-472, lane 328: the exit guard of the
   SIGTERM leak check under AddressSanitizer). The caller may itself be running inside a SIGALRM handler (the profiler's wall
   timer), and the profiler's repeating ITIMER_REAL tick may be running, so the order matters (B-1148, lane 393): first
   SIGALRM is ignored (POSIX discards a pending SIGALRM when its action becomes SIG_IGN, blocked or not, so a tick that waited
   behind the block cannot reach on_fire); then the one-shot timer replaces the repeating one (no tick of it can arrive
   after this); then on_fire is installed; last SIGALRM is unblocked, so the guard fires even when this call came out of the
   profiler's handler. Four system calls, no allocation and no lock, so a signal handler may call it. */
static inline void rt_os_arm_exit_guard(unsigned ms, rt_os_sig_fn on_fire) {
    struct itimerval guard;
    sigset_t alrm;
    memset(&guard, 0, sizeof guard);
    sigemptyset(&alrm);
    sigaddset(&alrm, SIGALRM);
    guard.it_value.tv_sec = (time_t)(ms / 1000u);
    guard.it_value.tv_usec = (suseconds_t)(ms % 1000u) * 1000;
    signal(SIGALRM, SIG_IGN);
    setitimer(ITIMER_REAL, &guard, NULL);
    signal(SIGALRM, on_fire);
    sigprocmask(SIG_UNBLOCK, &alrm, NULL);
}
/* User and system CPU time of the process so far, in nanoseconds (getrusage(RUSAGE_SELF), microsecond resolution; lane
   209). One system call with no lock and no allocation, so the SIGTERM path may call it; 0 and 0 if it fails. */
static inline void rt_os_cpu_ns(uint64_t* user_ns, uint64_t* sys_ns) {
    struct rusage ru;
    if (getrusage(RUSAGE_SELF, &ru) != 0) {
        *user_ns = 0;
        *sys_ns = 0;
        return;
    }
    *user_ns = (uint64_t)ru.ru_utime.tv_sec * 1000000000ULL + (uint64_t)ru.ru_utime.tv_usec * 1000ULL;
    *sys_ns = (uint64_t)ru.ru_stime.tv_sec * 1000000000ULL + (uint64_t)ru.ru_stime.tv_usec * 1000ULL;
}
/* Monotonic nanoseconds. */
static inline uint64_t rt_os_clock_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}
static inline int rt_os_timespec_to_ms(int64_t sec, int64_t nsec, int64_t* out) {
    int64_t ms;
    if (__builtin_mul_overflow(sec, (int64_t)1000, &ms) ||
        __builtin_add_overflow(ms, nsec / 1000000, out)) {
        errno = EOVERFLOW;
        return 1;
    }
    return 0;
}
/* Wall-clock nanoseconds since the Unix epoch (lane 078: `wall_clock_ms`). */
static inline uint64_t rt_os_wall_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}
static inline int64_t rt_os_wall_ms(void) {
    struct timespec ts;
    int64_t out = 0;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (rt_os_timespec_to_ms((int64_t)ts.tv_sec, (int64_t)ts.tv_nsec, &out) != 0)
        return ts.tv_sec < 0 ? INT64_MIN : INT64_MAX;
    return out;
}
/* Starts a CPU-time sampling timer that calls h about hz times a second (the profiler of lane 024). 0 started, 1 not
   available on this platform. */
static inline int rt_os_sample_start(uint32_t hz, rt_os_sig_fn h) {
    struct itimerval it;
    if (hz == 0 || hz > 10000) return 1;
    it.it_interval.tv_sec = 0;
    it.it_interval.tv_usec = (suseconds_t)(1000000u / hz);
    if (it.it_interval.tv_usec == 0) it.it_interval.tv_usec = 1;
    it.it_value = it.it_interval;
    signal(SIGPROF, h);
    return setitimer(ITIMER_PROF, &it, NULL) == 0 ? 0 : 1;
}
static inline void rt_os_sample_stop(void) {
    struct itimerval it;
    memset(&it, 0, sizeof it);
    setitimer(ITIMER_PROF, &it, NULL);
    signal(SIGPROF, SIG_IGN);
}
#include <sys/file.h>
#include <sys/uio.h>
#include <limits.h>
#ifndef RT_LISTEN_BACKLOG
#define RT_LISTEN_BACKLOG 4096
#endif
typedef struct iovec rt_os_iov;
#ifdef IOV_MAX
#define RT_OS_IOV_MAX IOV_MAX
#else
#define RT_OS_IOV_MAX 1024
#endif
static inline void rt_os_iov_set(rt_os_iov* v, const void* p, size_t n) { v->iov_base = (void*)(uintptr_t)p; v->iov_len = n; }
static inline int64_t rt_os_sock_sendv(int fd, const rt_os_iov* iov, int n) {
    return (int64_t)writev(fd, iov, n);
}
static inline int64_t rt_os_file_writev(int fd, const rt_os_iov* iov, int n) {
    return (int64_t)writev(fd, iov, n);
}
/* Descriptors are small ints. Every call below makes one attempt and returns -1 (or 1) on failure; rt_os_err gives the
   kind. Open modes of rt_os_open. */
enum { RT_OS_OPEN_APPEND = 0, RT_OS_OPEN_CREATE = 1, RT_OS_OPEN_READ = 2, RT_OS_OPEN_WRITE_TRUNC = 3, RT_OS_OPEN_CREATE_PRIVATE = 4 };
/* System calls an operation makes besides the one its caller counts (the stats count them as sys_other; lane 209): an
   open is one call; accept4 is followed by setsockopt(TCP_NODELAY); a listener is socket, setsockopt, bind, listen and
   the three fcntl calls of rt_os_fd_nonblock; a client socket is socket and those three fcntl calls. */
enum { RT_OS_OPEN_EXTRA = 0, RT_OS_ACCEPT_EXTRA = 1, RT_OS_LISTEN_CALLS = 7, RT_OS_SOCKET_CALLS = 4 };
/* 1 when this platform sends file bytes to a socket without a copy through user space (a call of rt_os_sendfile is
   then one system call that the stats count). */
#ifdef RT_SF_FORCE_FALLBACK
#define RT_OS_SENDFILE_ZC 0
#else
#define RT_OS_SENDFILE_ZC 1
#endif
static inline int rt_os_open(const char* path, int mode) {
    switch (mode) {
    case RT_OS_OPEN_APPEND: return open(path, O_RDWR | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
    case RT_OS_OPEN_CREATE: return open(path, O_RDWR | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644);
    case RT_OS_OPEN_READ: return open(path, O_RDONLY | O_CLOEXEC);
    default: {
        int fl = (mode == RT_OS_OPEN_CREATE_PRIVATE)
            ? (O_RDWR | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC | O_NOFOLLOW)
            : (O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC);
        return open(path, fl, mode == RT_OS_OPEN_CREATE_PRIVATE ? 0600 : 0644);
    }
    }
}
static inline void rt_os_close(int fd) { close(fd); }
/* Non-blocking and close-on-exec. */
static inline void rt_os_fd_nonblock(int fd) {
    int fl = fcntl(fd, F_GETFL, 0);
    if (fl >= 0) fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
}
/* True when fd was opened for reading only. */
static inline int rt_os_fd_read_only(int fd) {
    int fl = fcntl(fd, F_GETFL);
    return fl >= 0 && (fl & O_ACCMODE) == O_RDONLY;
}
/* File write at the end (the file was opened with RT_OS_OPEN_APPEND or CREATE), file read at a position. */
static inline int64_t rt_os_write(int fd, const void* p, size_t n) { return (int64_t)write(fd, p, n); }
static inline int64_t rt_os_pread(int fd, void* p, size_t n, int64_t pos) { return (int64_t)pread(fd, p, n, (off_t)pos); }
/* Data (not metadata) of the file to stable storage. */
static inline int rt_os_sync(int fd) { return fdatasync(fd) == 0 ? 0 : 1; }
static inline int rt_os_file_size(int fd, int64_t* out) {
    struct stat st;
    if (fstat(fd, &st) != 0) return 1;
    *out = (int64_t)st.st_size;
    return 0;
}
static inline int rt_os_truncate(int fd, int64_t size) { return ftruncate(fd, (off_t)size) == 0 ? 0 : 1; }
/* Replaces `to` with `from` in one step. */
static inline int rt_os_rename(const char* from, const char* to) { return rename(from, to) == 0 ? 0 : 1; }
/* Directories, names and metadata (lane 074). One attempt per call; a failure returns 1 (or -1 from rt_os_dir_next) and
   leaves errno as the failing call set it. */
static inline void rt_os_clear_err(void) { errno = 0; }
/* One directory level, mode 0755. 0 when it was made or already is a directory; else 1 with the errno of mkdir. */
static inline int rt_os_mkdir(const char* path) {
    struct stat st;
    int e;
    if (mkdir(path, 0755) == 0) return 0;
    e = errno;
    if (e == EEXIST && stat(path, &st) == 0 && S_ISDIR(st.st_mode)) return 0;
    errno = e;
    return 1;
}
/* A parent level of a path: as rt_os_mkdir, but a file in the way is ENOTDIR (the path below it cannot exist), not EEXIST. */
static inline int rt_os_mkdir_parent(const char* path) {
    if (rt_os_mkdir(path) == 0) return 0;
    if (errno == EEXIST) errno = ENOTDIR;
    return 1;
}
/* Opens the directory read-only (O_DIRECTORY, close-on-exec), fsyncs it, closes it. 0 or 1 (errno of the failing call). */
static inline int rt_os_dir_sync(const char* path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int r, e;
    if (fd < 0) return 1;
    r = fsync(fd);
    e = errno;
    close(fd);
    errno = e;
    return r == 0 ? 0 : 1;
}
/* An exclusive, non-blocking lock on a directory (lane 075): opens it read-only (O_DIRECTORY, close-on-exec) and takes
   flock(LOCK_EX | LOCK_NB) on the descriptor. The lock belongs to the open file description: a second open of the same
   directory, in this process or another, is refused with EWOULDBLOCK; closing the descriptor, or the death of the
   process, releases it. Returns the descriptor, or -1 with the errno of the failing call. */
enum { RT_OS_DIR_LOCK_EXTRA = 1 };
static inline int rt_os_dir_lock(const char* path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int e;
    if (fd < 0) return -1;
    if (flock(fd, LOCK_EX | LOCK_NB) != 0) {
        e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    return fd;
}
/* unlink(2). A file that does not exist is done (0). */
static inline int rt_os_unlink(const char* path) {
    if (unlink(path) == 0 || errno == ENOENT) return 0;
    return 1;
}
/* opendir(3): the directory stream, or NULL (errno set). */
static inline void* rt_os_dir_open(const char* path) {
    return opendir(path);
}
/* The next entry (its name is valid until the next call): 1 with *name, 0 at the end, -1 on a failure (errno set). */
static inline int rt_os_dir_next(void* d, const char** name) {
    struct dirent* e;
    errno = 0;
    e = readdir((DIR*)d);
    if (e == NULL) return errno == 0 ? 0 : -1;
    *name = e->d_name;
    return 1;
}
/* closedir(3). errno is kept, so a caller can close on its failure path. */
static inline void rt_os_dir_close(void* d) {
    int e = errno;
    closedir((DIR*)d);
    errno = e;
}
/* stat(2): the modification time in milliseconds since the epoch (sec * 1000 + nsec / 1000000). 0 or 1. */
static inline int rt_os_mtime_ms(const char* path, int64_t* out) {
    struct stat st;
    if (stat(path, &st) != 0) return 1;
    return rt_os_timespec_to_ms((int64_t)st.st_mtim.tv_sec, (int64_t)st.st_mtim.tv_nsec, out);
}
/* Sockets (TCP over IPv4; the tcp_listen and tcp_connect calls use 127.0.0.1). A socket call that cannot finish now fails with RT_OS_E_AGAIN. */
static inline int64_t rt_os_sock_read(int fd, void* p, size_t n) { return (int64_t)read(fd, p, n); }
/* A send to a closed peer fails; it never raises a signal (MSG_NOSIGNAL). */
static inline int64_t rt_os_sock_send(int fd, const void* p, size_t n) { return (int64_t)send(fd, p, n, MSG_NOSIGNAL); }
/* 127.0.0.1 as a network-order address. */
static inline uint32_t rt_os_ip4_loopback(void) { return htonl(INADDR_LOOPBACK); }
/* 1 when a read on `fd` would not wait: data, end of input, an error, a regular file (poll reports those at once), or a
   descriptor open for writing only (the read fails at once, EBADF). 0 when it would wait. Never changes the descriptor's
   flags (stdin is shared with the parent shell). */
static inline int rt_os_fd_ready(int fd) {
    struct pollfd p;
    int r;
    p.fd = fd;
    p.events = POLLIN;
    p.revents = 0;
    do r = poll(&p, 1, 0); while (r < 0 && errno == EINTR);
    if (r == 0) {
        int fl = fcntl(fd, F_GETFL); /* poll(POLLIN) on the write end of a pipe never reports */
        if (fl >= 0 && (fl & O_ACCMODE) == O_WRONLY) return 1;
    }
    return r != 0;
}
/* Dotted-quad IPv4 text (four decimal parts, nothing else: no name, no IPv6, no port) to a network-order address.
   0 when it parses, else 1. `z` is NUL-terminated. */
static inline int rt_os_ip4_parse(const char* z, uint32_t* addr_be) {
    struct in_addr in;
    if (inet_pton(AF_INET, z, &in) != 1) return 1;
    *addr_be = in.s_addr;
    return 0;
}
/* A listening socket on the IPv4 address `addr_be` (network order): reuse-address, backlog 4096, non-blocking. fd, or -1. */
static inline int rt_os_tcp_listen_at(uint32_t addr_be, int64_t port) {
    int fd;
    int one = 1;
    struct sockaddr_in a;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = addr_be;
    if (bind(fd, (struct sockaddr*)&a, sizeof a) != 0 || listen(fd, RT_LISTEN_BACKLOG) != 0) {
        int e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    rt_os_fd_nonblock(fd);
    return fd;
}
/* The same on 127.0.0.1 (tcp_listen). It keeps its own body, a copy of rt_os_tcp_listen_at with the loopback address: a
   wrapper changed the gcc -O2 code of broker/broker_std.cm (303a R3, DECISIONS 117.33). */
static inline int rt_os_tcp_listen(int64_t port) {
    int fd;
    int one = 1;
    struct sockaddr_in a;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(fd, (struct sockaddr*)&a, sizeof a) != 0 || listen(fd, RT_LISTEN_BACKLOG) != 0) {
        int e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    rt_os_fd_nonblock(fd);
    return fd;
}
/* The next connection: non-blocking, close-on-exec, no Nagle delay. fd, or -1 (RT_OS_E_AGAIN when none waits). */
static inline int rt_os_tcp_accept(int lfd) {
    int c = accept4(lfd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
    if (c >= 0) {
        int one = 1;
        setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    }
    return c;
}
/* A new non-blocking socket for rt_os_tcp_connect. fd, or -1. */
static inline int rt_os_tcp_socket(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    rt_os_fd_nonblock(fd);
    return fd;
}
/* Starts a connection to the IPv4 address `addr_be` (network order) and `port`. 0 connected, 1 in progress (wait until
   writable, then rt_os_tcp_connect_error), 2 failed. */
static inline int rt_os_tcp_connect_at(int fd, uint32_t addr_be, int64_t port) {
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = addr_be;
    if (connect(fd, (struct sockaddr*)&a, sizeof a) == 0) return 0;
    {
        int k = rt_os_err();
        return (k == RT_OS_E_INPROGRESS || k == RT_OS_E_INTR) ? 1 : 2;
    }
}
/* The same to 127.0.0.1 (tcp_connect). */
static inline int rt_os_tcp_connect(int fd, int64_t port) {
    return rt_os_tcp_connect_at(fd, rt_os_ip4_loopback(), port);
}
/* After the wait: 0 when the connection was made, else 1. */
static inline int rt_os_tcp_connect_error(int fd) {
    int err = 0;
    socklen_t el = sizeof err;
    if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &el) != 0) return 1;
    if (err != 0) { errno = err; return 1; }
    return 0;
}
/* The IPv4 address of the peer of socket `fd` as a value (a.b.c.d is a*16777216 + b*65536 + c*256 + d), in *out. 0, or 1 when
   getpeername fails (errno is its) or the peer is not IPv4 (errno is EAFNOSUPPORT; the runtime opens IPv4 sockets only). */
static inline int rt_os_sock_peer_ip4(int fd, int64_t* out) {
    struct sockaddr_in a;
    socklen_t n = sizeof a;
    memset(&a, 0, sizeof a);
    if (getpeername(fd, (struct sockaddr*)&a, &n) != 0) return 1;
    if (a.sin_family != AF_INET) {
        errno = EAFNOSUPPORT;
        return 1;
    }
    *out = (int64_t)ntohl(a.sin_addr.s_addr);
    return 0;
}
/* The local port of socket `fd` (0 to 65535), in *out. 0, or 1 when getsockname fails (errno is its) or the family is not IPv4. */
static inline int rt_os_sock_port(int fd, int64_t* out) {
    struct sockaddr_in a;
    socklen_t n = sizeof a;
    memset(&a, 0, sizeof a);
    if (getsockname(fd, (struct sockaddr*)&a, &n) != 0) return 1;
    if (a.sin_family != AF_INET) {
        errno = EAFNOSUPPORT;
        return 1;
    }
    *out = (int64_t)ntohs(a.sin_port);
    return 0;
}
/* Sends up to n bytes of file `ffd` from `off` to the socket without a copy through user space. Bytes sent, or -1; on a
   platform or file system that cannot do it for this pair the error kind is RT_OS_E_NOTSUP and the caller reads and
   sends instead (rt_tcp_sendfile). */
static inline int64_t rt_os_sendfile(int sock, int ffd, int64_t off, size_t n) {
#ifdef RT_SF_FORCE_FALLBACK
    (void)sock; (void)ffd; (void)off; (void)n;
    errno = EINVAL;
    return -1;
#else
    off_t o = (off_t)off;
    return (int64_t)sendfile(sock, ffd, &o, n);
#endif
}
/* A persistent set: descriptors are registered once (level-triggered) and a wait returns the ready ones. Open returns
   a handle >= 0, or -1 when the platform has none (the caller then uses rt_os_poll_wait). */
static inline int rt_os_rx_open(void) { return epoll_create1(EPOLL_CLOEXEC); }
/* Registers fd for readable (write 0) or writable (write 1); modify 1 when fd is already registered. 0 ok, 1 failed. */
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

static inline struct io_uring_sqe* rt_os_uring_sqe_next(uint32_t* idx_out) {
    uint32_t head = __atomic_load_n(rt_os_uring_sq_head, __ATOMIC_ACQUIRE);
    uint32_t tail = *rt_os_uring_sq_tail;
    uint32_t mask = *rt_os_uring_sq_mask;
    if ((tail - head) > mask) return NULL;
    *idx_out = tail & mask;
    return &rt_os_uring_sqes[*idx_out];
}

static inline void rt_os_uring_sqe_commit(uint32_t idx) {
    uint32_t tail = *rt_os_uring_sq_tail;
    uint32_t mask = *rt_os_uring_sq_mask;
    rt_os_uring_sq_array[tail & mask] = idx;
    __atomic_store_n(rt_os_uring_sq_tail, tail + 1u, __ATOMIC_RELEASE);
    rt_os_uring_pending++;
}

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

static inline int rt_os_uring_poll_slot(int slot_idx, int32_t* res_out) {
    if (rt_os_uring_state != 1 || slot_idx < 0 || slot_idx >= RT_OS_URING_SLOTS) return 0;
    if (rt_os_uring_slots[slot_idx].state == 2) {
        *res_out = rt_os_uring_slots[slot_idx].res;
        return 1;
    }
    return 0;
}

static inline void rt_os_uring_release_slot(int slot_idx) {
    if (rt_os_uring_state != 1 || slot_idx < 0 || slot_idx >= RT_OS_URING_SLOTS) return;
    if (rt_os_uring_slots[slot_idx].state == 2) {
        rt_os_uring_slots[slot_idx].state = 0;
        rt_os_uring_slots[slot_idx].task_id = -1;
        if (rt_os_uring_inflight > 0) rt_os_uring_inflight--;
    }
}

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
#if defined(__x86_64__) && defined(__GNUC__) && defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__
#include <nmmintrin.h>
/* Defined only where a hardware CRC-32C exists: the runtime then picks it at start-up when rt_os_cpu_has_crc32c says
   the CPU has it, and uses the table otherwise. */
#define RT_OS_CRC32C_HW 1
#define RT_OS_CRC32C_TARGET __attribute__((target("sse4.2")))
static inline int rt_os_cpu_has_crc32c(void) {
    __builtin_cpu_init();
    return __builtin_cpu_supports("sse4.2");
}
/* One step of the CRC-32C state over 8 bytes, or over 1 byte. Must be called from a function marked RT_OS_CRC32C_TARGET. */
RT_OS_CRC32C_TARGET static inline __attribute__((always_inline)) uint64_t rt_os_crc32c_u64(uint64_t c, uint64_t v) { return _mm_crc32_u64(c, v); }
RT_OS_CRC32C_TARGET static inline __attribute__((always_inline)) uint32_t rt_os_crc32c_u8(uint32_t c, uint8_t v) { return _mm_crc32_u8(c, v); }
#endif
#include <linux/perf_event.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#if defined(__has_include)
#if __has_include(<valgrind/callgrind.h>)
#include <valgrind/callgrind.h>
#define RT_OS_HAVE_CALLGRIND 1
#endif
#endif
/* Counter slots of rt_os_counters_stop(out[RT_OS_CTR_N]); a slot that was not counted holds 0. */
enum { RT_OS_CTR_INSTR = 0, RT_OS_CTR_CYCLES = 1, RT_OS_CTR_BRANCH_MISS = 2, RT_OS_CTR_CACHE_MISS = 3, RT_OS_CTR_CACHE_REF = 4, RT_OS_CTR_N = 5 };
/* Sets: basic is instructions and cycles; full adds branch misses, cache misses and cache references (a member the PMU
   cannot add to the group is left out, never multiplexed). */
enum { RT_OS_CTRS_BASIC = 0, RT_OS_CTRS_FULL = 1, RT_OS_CTRS_NOHW = 2 };
/* Where the numbers come from (rt_os_counters_open returns it): 0 hardware counters in this process, 1 none here
   (wall time only), 2 callgrind (the process runs under valgrind --tool=callgrind --collect-atstart=no; the Ir total is
   read from its output by the runner, not by this process). */
enum { RT_OS_CTR_SRC_HW = 0, RT_OS_CTR_SRC_NONE = 1, RT_OS_CTR_SRC_CALLGRIND = 2 };
static int rt_os_ctr_fd[RT_OS_CTR_N] = {-1, -1, -1, -1, -1};
static int rt_os_ctr_src = RT_OS_CTR_SRC_NONE;
static inline int rt_os_ctr_one(uint32_t type, uint64_t config, int leader) {
    struct perf_event_attr a;
    memset(&a, 0, sizeof a);
    a.type = type; a.size = sizeof a; a.config = config;
    a.exclude_kernel = 1; a.exclude_hv = 1; a.read_format = PERF_FORMAT_GROUP;
    a.disabled = leader < 0;
    return (int)syscall(SYS_perf_event_open, &a, 0, -1, leader, 0);
}
/* Opens the set, disabled. Returns the source: RT_OS_CTR_SRC_HW, _CALLGRIND or _NONE (never fatal). Kernel instructions are
   never counted (DECISIONS 81.4). */
static inline int rt_os_counters_open(int set) {
    static const uint64_t cfg[RT_OS_CTR_N] = {PERF_COUNT_HW_INSTRUCTIONS, PERF_COUNT_HW_CPU_CYCLES, PERF_COUNT_HW_BRANCH_MISSES,
                                              PERF_COUNT_HW_CACHE_MISSES, PERF_COUNT_HW_CACHE_REFERENCES};
    int n = set == RT_OS_CTRS_FULL ? RT_OS_CTR_N : 2, i;
    rt_os_ctr_src = RT_OS_CTR_SRC_NONE;
#ifdef RT_OS_HAVE_CALLGRIND
    /* under valgrind the PMU syscall is passed through and counts valgrind's own work: callgrind is the only source there */
    if (RUNNING_ON_VALGRIND) { rt_os_ctr_src = RT_OS_CTR_SRC_CALLGRIND; return rt_os_ctr_src; }
#endif
    /* NOHW: act as a host without a PMU (tests of the fallbacks; a container without CAP_PERFMON answers the same way) */
    rt_os_ctr_fd[0] = set == RT_OS_CTRS_NOHW ? -1 : rt_os_ctr_one(PERF_TYPE_HARDWARE, cfg[0], -1);
    if (rt_os_ctr_fd[0] >= 0) {
        for (i = 1; i < n; i++) rt_os_ctr_fd[i] = rt_os_ctr_one(PERF_TYPE_HARDWARE, cfg[i], rt_os_ctr_fd[0]);
        if (rt_os_ctr_fd[1] >= 0) {
            rt_os_ctr_src = RT_OS_CTR_SRC_HW;
            return rt_os_ctr_src;
        }
        for (i = 0; i < RT_OS_CTR_N; i++) { if (rt_os_ctr_fd[i] >= 0) close(rt_os_ctr_fd[i]); rt_os_ctr_fd[i] = -1; }
    }
    return rt_os_ctr_src;
}
static inline void rt_os_counters_start(void) {
    if (rt_os_ctr_src == RT_OS_CTR_SRC_HW) {
        ioctl(rt_os_ctr_fd[0], PERF_EVENT_IOC_RESET, PERF_IOC_FLAG_GROUP);
        ioctl(rt_os_ctr_fd[0], PERF_EVENT_IOC_ENABLE, PERF_IOC_FLAG_GROUP);
    }
#ifdef RT_OS_HAVE_CALLGRIND
    else if (rt_os_ctr_src == RT_OS_CTR_SRC_CALLGRIND) { CALLGRIND_ZERO_STATS; CALLGRIND_TOGGLE_COLLECT; }
#endif
}
/* Stops and reads the group atomically into out[RT_OS_CTR_N]. */
static inline void rt_os_counters_stop(uint64_t* out) {
    int i, k = 0;
    uint64_t b[1 + RT_OS_CTR_N];
    for (i = 0; i < RT_OS_CTR_N; i++) out[i] = 0;
    if (rt_os_ctr_src == RT_OS_CTR_SRC_HW) {
        ioctl(rt_os_ctr_fd[0], PERF_EVENT_IOC_DISABLE, PERF_IOC_FLAG_GROUP);
        if (read(rt_os_ctr_fd[0], b, sizeof b) >= (ssize_t)sizeof(uint64_t)) {
            /* the group read lists the members that joined, in the order they were added */
            for (i = 0; i < RT_OS_CTR_N && k < (int)b[0]; i++) if (rt_os_ctr_fd[i] >= 0) out[i] = b[1 + k++];
        }
    }
#ifdef RT_OS_HAVE_CALLGRIND
    else if (rt_os_ctr_src == RT_OS_CTR_SRC_CALLGRIND) { CALLGRIND_TOGGLE_COLLECT; CALLGRIND_DUMP_STATS; }
#endif
}
static inline void rt_os_counters_close(void) {
    int i;
    for (i = RT_OS_CTR_N - 1; i >= 0; i--) { if (rt_os_ctr_fd[i] >= 0) close(rt_os_ctr_fd[i]); rt_os_ctr_fd[i] = -1; }
    rt_os_ctr_src = RT_OS_CTR_SRC_NONE;
}
/* Every allocation lives until the program exits, when rt_exit frees them all, unless it is a Bytes buffer
   that its owner frees earlier (rt_bytes_free, at the end of the owner's block). The list is doubly linked so
   that such a block can be unlinked. */
/* cap is the capacity of a Bytes buffer (R-BYT-10), shared in a union with drop for arena-owned boxes (B-2184); size is the requested payload size, as before. */
typedef struct rt_blk { struct rt_blk* next; struct rt_blk* prev; size_t size; struct rt_blk* anext; void* arena; union { int64_t cap; void (*drop)(void*); }; unsigned char cls; unsigned char has_drop; } rt_blk;
/* Frame knobs (lane 029), macros so that no `#if` sits inside a profile-only block (prototype/build.rs strips by
   line). RT_ASAN: 1 under GCC/Clang ASan including Apple clang (`__has_feature(address_sanitizer)`). RT_FPOOL_ON: frames are kept in a size-class free list. RT_POISON_TAIL: -DRT_FRAME_POISON fills a new frame with 0xA5 before its zeroed range is cleared, so the part that is not zeroed stays 0xA5, to expose a read before a write. */
#if defined(__SANITIZE_ADDRESS__)
#define RT_ASAN 1
#elif defined(__has_feature)
#if __has_feature(address_sanitizer)
#define RT_ASAN 1
#else
#define RT_ASAN 0
#endif
#else
#define RT_ASAN 0
#endif
#if !RT_ASAN && !defined(RT_NO_FRAME_POOL)
#define RT_FPOOL_ON 1
#else
#define RT_FPOOL_ON 0
#endif
#ifdef RT_FRAME_POISON
#define RT_POISON_TAIL(p, n) memset((p), 0xA5, (n))
#else
#define RT_POISON_TAIL(p, n) ((void)0)
#endif
/* The arena guard (docs/design/ARENA_SOUNDNESS_DESIGN.md, section 4): on with -DRT_FRAME_POISON (the debug profile),
   absent otherwise. RT_NO_ARENA_GUARD turns it off in a debug build; RT_ARENA_GUARD_FORCE turns it on without
   RT_FRAME_POISON. With the macro absent, the text below is not emitted and the C is the same as before. */
#if (defined(RT_FRAME_POISON) || defined(RT_ARENA_GUARD_FORCE)) && !defined(RT_NO_ARENA_GUARD)
#define RT_ARENA_GUARD 1
#endif
#ifdef RT_ARENA_GUARD
/* The header value of a buffer that its arena ended: the address of this object, never a heap address. */
static char rt_arena_dead_obj;
#define RT_ARENA_DEAD ((void*)&rt_arena_dead_obj)
#if RT_ASAN
void __asan_poison_memory_region(void const volatile* addr, size_t size);
void __asan_unpoison_memory_region(void const volatile* addr, size_t size);
int __asan_address_is_poisoned(void const volatile* addr);
#endif
#endif
static rt_blk* rt_blocks = NULL;

static inline void rt_link_blk(rt_blk* b) {
    b->prev = NULL;
    b->next = rt_blocks;
    if (rt_blocks != NULL) rt_blocks->prev = b;
    rt_blocks = b;
}

static inline void rt_unlink_blk(rt_blk* b) {
    if (b->prev != NULL) b->prev->next = b->next; else rt_blocks = b->next;
    if (b->next != NULL) b->next->prev = b->prev;
}

/* Size-class free list (DECISIONS 82.3 (e)). A block whose whole size (header and payload) is at most 64 KiB is
   allocated in a power-of-two class (64 bytes up to 64 KiB), and a freed block of a class is kept (up to RT_POOL_KEEP
   per class) for the next block of that class: no malloc or free for a steady request pattern. The pool is single
   threaded like the scheduler. It is off under AddressSanitizer, so the sanitizer still sees every free. A reused block
   is cleared over the requested length only, so a new Bytes is still zero. Every pooled block is freed at exit
   (rt_release_all). Counted by the same allocs and frees as before. */
#define RT_POOL_MIN_LOG 6
#define RT_POOL_MAX_LOG 16
#define RT_POOL_KEEP 256
static rt_blk* rt_pool[RT_POOL_MAX_LOG + 1];
static unsigned rt_pool_n[RT_POOL_MAX_LOG + 1];

/* A block for n payload bytes, not linked: zeroed when zero is set (every block but a growable Bytes buffer's data,
   whose bytes past the filled length are never read). NULL when the allocation fails. */
static inline rt_blk* rt_blk_get(size_t n, int zero) {
    size_t total = sizeof(rt_blk) + n;
    int k = 0;
    rt_blk* b;
#if !RT_ASAN
    if (total <= ((size_t)1 << RT_POOL_MAX_LOG)) {
        k = RT_POOL_MIN_LOG;
        while (((size_t)1 << k) < total) k++;
    }
#endif
    if (k != 0 && rt_pool[k] != NULL) {
        b = rt_pool[k];
        rt_pool[k] = b->anext;
        rt_pool_n[k]--;
        if (zero) memset((void*)(b + 1), 0, b->size > n ? b->size : n);
        else if (b->size > n) memset((char*)(b + 1) + n, 0, b->size - n);
    } else if (zero) {
        b = (rt_blk*)calloc(1, k != 0 ? ((size_t)1 << k) : total);
        if (b == NULL) return NULL;
    } else {
        b = (rt_blk*)malloc(k != 0 ? ((size_t)1 << k) : total);
        if (b == NULL) return NULL;
    }
    b->anext = NULL;
    b->arena = NULL;
    b->size = n;
    b->cap = 0;
    b->cls = (unsigned char)k;
    b->has_drop = 0;
    return b;
}

/* Frees an unlinked block, or keeps it in its class (the caller has unlinked it and taken its size). */
static inline void rt_blk_release(rt_blk* b) {
    int k = b->cls;
    if (k != 0 && rt_pool_n[k] < RT_POOL_KEEP) {
        b->anext = rt_pool[k];
        rt_pool[k] = b;
        rt_pool_n[k]++;
        return;
    }
    free(b);
}

/* Every counter below is counted in every C build (lane 209, DECISIONS 117.209): plain increments, no atomics (one
   scheduler thread). CAIMAN_STATS=1 (set in rt_init_process) only turns on the printing: one line on stderr at exit and
   on SIGTERM. CAIMAN_STATS_JSON=PATH writes the same values to PATH at the same two points as one caiman-stats/1 object
   (docs/spec/STATS_JSON.md). A profile build's sampler also sets rt_stats_on: its hooks sit behind it. */
static int rt_stats_on = 0;
static uint64_t rt_st_allocs = 0;
static uint64_t rt_st_frees = 0;
static uint64_t rt_st_bytes_new = 0;
static uint64_t rt_st_live = 0;
static uint64_t rt_st_live_bytes = 0;
static uint64_t rt_st_peak_bytes = 0;
/* bytes_copied (DECISIONS 52.3): bytes moved by bytes_copy, Bytes from a string, Str concatenation, host reads and
   writes (files and sockets) and the copy-outs they make. */
static uint64_t rt_st_bytes_copied = 0;
/* bytes_zeroed: the bytes every block and frame asks calloc to clear (a block of n is n bytes; rt_alloc's header is
   not counted). */
static uint64_t rt_st_bytes_zeroed = 0;

/* B4 counters (lane 003): system calls by kind (docs/spec/STATS_JSON.md maps each kind to system call names),
   dispatches, scheduler scan fallbacks, frames by origin, allocations by site, and the user-space share of bytes_copied
   (the runtime's own memcpy; the rest of bytes_copied is the kernel's copy in a read, pread, write or send). */
enum { RT_SYS_READ, RT_SYS_WRITE, RT_SYS_PREAD, RT_SYS_FSYNC, RT_SYS_POLL, RT_SYS_ACCEPT, RT_SYS_OPEN, RT_SYS_CLOSE, RT_SYS_OTHER, RT_SYS_N };
enum { RT_SITE_BLOCK, RT_SITE_BYTES, RT_SITE_BYTESCAP, RT_SITE_GROW, RT_SITE_FRAME, RT_SITE_N };
static uint64_t rt_st_sys[RT_SYS_N];
static uint64_t rt_st_site[RT_SITE_N];
static uint64_t rt_st_dispatches = 0;
static uint64_t rt_st_scan_fallbacks = 0;
static uint64_t rt_st_frames_spawn = 0;
static uint64_t rt_st_chans_freed = 0; /* local channels freed with their creator (lane 029c) */
static uint64_t rt_st_frames_call = 0;
static uint64_t rt_st_copy_user = 0;
/* Lane 285: the steps rt_run_task runs through rt_step_dispatch (a direct call of a callee's step is not one), and the
   frames rt_frame_alloc takes from its free list (frames_alloc is alloc_frame; frames_inline stays 0 until frames are
   inlined into the caller's, B5 of SQUEEZE_RUNTIME). */
static uint64_t rt_st_steps = 0;
static uint64_t rt_st_frames_pooled = 0;
#define RT_SYS(k) do { rt_st_sys[k]++; } while (0)
/* n calls of one kind at once: the setup calls an rt_os operation makes besides the one its caller counts (the
   RT_OS_*_CALLS and RT_OS_*_EXTRA constants of the platform layer). */
#define RT_SYS_ADD(k, n) do { rt_st_sys[k] += (uint64_t)(n); } while (0)

static inline void rt_stat_copy(uint64_t n) {
    rt_st_bytes_copied += n;
}

/* A copy the runtime makes itself (counted in bytes_copied as well). A copy of no bytes counts nothing; the early return
   also keeps gcc 16 from a false -Wstringop-overread on a later bytes_eq at -O2 under ASan (lane 209: diff_c,
   bytes_3_ok_copy_and_eq, once the counters lost their rt_stats_on guard). */
static inline void rt_stat_copy_user(uint64_t n) {
    if (n == 0) return;
    rt_st_bytes_copied += n;
    rt_st_copy_user += n;
}

static inline void rt_st_zeroed_add(size_t n) {
    rt_st_bytes_zeroed += (uint64_t)n;
}

static inline void rt_stat_alloc_z(size_t n, size_t zbytes, int is_bytes, int site) {
    rt_st_zeroed_add(zbytes);
    rt_st_site[site]++;
    rt_st_allocs++;
    rt_st_live++;
    rt_st_live_bytes += n;
    if (rt_st_live_bytes > rt_st_peak_bytes) rt_st_peak_bytes = rt_st_live_bytes;
    if (is_bytes) rt_st_bytes_new++;
}

static inline void rt_stat_alloc(size_t n, int is_bytes, int zeroed, int site) {
    rt_stat_alloc_z(n, zeroed ? n : 0, is_bytes, site);
}

static inline void rt_stat_free(size_t n) {
    rt_st_frees++;
    rt_st_live--;
    rt_st_live_bytes -= n;
}

static inline size_t rt_fmt_u(char* out, uint64_t v) {
    char t[24];
    size_t k = 0, j;
    do { t[k++] = (char)('0' + v % 10); v /= 10; } while (v != 0);
    for (j = 0; j < k; j++) out[j] = t[k - 1 - j];
    return k;
}

/* Defined by the task area (later in the order); tentative declarations (lane 134: the capacities of the task table, the
   channel table and the tombstone table, which stay flat when slots are reused). */
static int rt_captasks;
static int rt_capchans;
static int rt_dead_cap;

/* The values of the line and of the record, in this order and under these names (the line prints them as name=value
   after `stats: `). The first seven keep their old order (tests and the kernel bench parse them by name); the B4
   counters follow. A new key goes at the end of both. The table stays on one line: the split build (cgen.rs
   split_runtime) turns each one-line runtime global into an extern declaration. */
#define RT_STATS_N 34
static const char* const rt_stats_names[RT_STATS_N] = {"allocs", "frees", "live", "bytes_new", "peak_live_bytes", "bytes_copied", "bytes_zeroed", "bytes_copied_user", "dispatches", "scan_fallbacks", "frames_spawn", "frames_call", "alloc_block", "alloc_bytes", "alloc_bytescap", "alloc_grow", "alloc_frame", "sys_read", "sys_write", "sys_pread", "sys_fsync", "sys_poll", "sys_accept", "sys_open", "sys_close", "sys_other", "chans_freed", "task_cap", "chan_cap", "dead_cap", "steps", "frames_alloc", "frames_pooled", "frames_inline"};

/* The one stats line. write(2) only, so the SIGTERM handler may call it. */
static inline void rt_stats_line(const uint64_t* vals) {
    static const char* keys[] = {"stats: allocs=", " frees=", " live=", " bytes_new=", " peak_live_bytes=", " bytes_copied=", " bytes_zeroed=",
        " bytes_copied_user=", " dispatches=", " scan_fallbacks=", " frames_spawn=", " frames_call=",
        " alloc_block=", " alloc_bytes=", " alloc_bytescap=", " alloc_grow=", " alloc_frame=",
        " sys_read=", " sys_write=", " sys_pread=", " sys_fsync=", " sys_poll=", " sys_accept=", " sys_open=", " sys_close=", " sys_other=", " chans_freed=",
        " task_cap=", " chan_cap=", " dead_cap=", " steps=", " frames_alloc=", " frames_pooled=", " frames_inline="};
    char buf[2048];
    size_t n = 0, kl;
    int i;
    for (i = 0; i < RT_STATS_N; i++) {
        kl = strlen(keys[i]);
        memcpy(buf + n, keys[i], kl);
        n += kl;
        n += rt_fmt_u(buf + n, vals[i]);
    }
    buf[n++] = '\n';
    if (rt_os_write(2, buf, n) < 0) { /* nothing to report it to at exit */ }
}

/* The stats record (lane 209): the path of CAIMAN_STATS_JSON, copied by rt_init_process (empty: no record). */
static char rt_stats_json_path[4096];

static inline size_t rt_json_key(char* out, const char* name, uint64_t v) {
    size_t n = 0, kl = strlen(name);
    out[n++] = ',';
    out[n++] = '"';
    memcpy(out + n, name, kl);
    n += kl;
    out[n++] = '"';
    out[n++] = ':';
    return n + rt_fmt_u(out + n, v);
}

/* One caiman-stats/1 object and a newline, written to the record's path (created or emptied): the line's values under
   the same names, the shard (0: one scheduler) and the process's user and system time so far. Formatted on the stack;
   open, getrusage, write and close only, so the SIGTERM handler may call it. A path that cannot be opened gives no
   record (there is nothing to report it to at exit). */
static inline void rt_stats_json(const uint64_t* vals) {
    static const char head[] = "{\"schema\":\"caiman-stats/1\",\"shard\":0"; /* an unchecked build adds "unchecked" (cgen.rs) */
    char buf[4096];
    size_t n = sizeof head - 1, off = 0;
    uint64_t user_ns = 0, sys_ns = 0;
    int i, fd;
    memcpy(buf, head, n);
    for (i = 0; i < RT_STATS_N; i++) n += rt_json_key(buf + n, rt_stats_names[i], vals[i]);
    rt_os_cpu_ns(&user_ns, &sys_ns);
    n += rt_json_key(buf + n, "user_ns", user_ns);
    n += rt_json_key(buf + n, "sys_ns", sys_ns);
    buf[n++] = '}';
    buf[n++] = '\n';
    fd = rt_os_open(rt_stats_json_path, RT_OS_OPEN_WRITE_TRUNC);
    if (fd < 0) return;
    while (off < n) {
        int64_t w = rt_os_write(fd, buf + off, n - off);
        if (w < 0 && rt_os_err() == RT_OS_E_INTR) continue;
        if (w <= 0) break;
        off += (size_t)w;
    }
    rt_os_close(fd);
}

/* The 34 counters of the line and the record, in the order of rt_stats_names (lane 373: one place for the record and for
   rt_stat_get). Plain loads; nothing is counted here. A macro and not a call: rt_stats_report expands it in place, so the
   exit path compiles to the instructions it had before the split (a call changed gcc's scheduling there, lane 373 C3). */
#define RT_STATS_FILL(vals) do { \
    int fi_; \
    (vals)[0] = rt_st_allocs; (vals)[1] = rt_st_frees; (vals)[2] = rt_st_live; \
    (vals)[3] = rt_st_bytes_new; (vals)[4] = rt_st_peak_bytes; (vals)[5] = rt_st_bytes_copied; (vals)[6] = rt_st_bytes_zeroed; \
    (vals)[7] = rt_st_copy_user; (vals)[8] = rt_st_dispatches; (vals)[9] = rt_st_scan_fallbacks; \
    (vals)[10] = rt_st_frames_spawn; (vals)[11] = rt_st_frames_call; \
    for (fi_ = 0; fi_ < RT_SITE_N; fi_++) (vals)[12 + fi_] = rt_st_site[fi_]; \
    for (fi_ = 0; fi_ < RT_SYS_N; fi_++) (vals)[17 + fi_] = rt_st_sys[fi_]; \
    (vals)[26] = rt_st_chans_freed; \
    (vals)[27] = (uint64_t)rt_captasks; (vals)[28] = (uint64_t)rt_capchans; (vals)[29] = (uint64_t)rt_dead_cap; \
    (vals)[30] = rt_st_steps; (vals)[31] = rt_st_site[RT_SITE_FRAME]; (vals)[32] = rt_st_frames_pooled; (vals)[33] = 0; \
} while (0)

static inline void rt_stats_fill(uint64_t* vals) {
    RT_STATS_FILL(vals);
}

/* The in-program read (lane 373, B-1053): counter number i of the record as it stands now, clamped to the Int range, or
   -1 when i is outside 0 to RT_STATS_N - 1. user_ns and sys_ns are not readable (a getrusage system call). */
static inline int64_t rt_stat_get(int64_t i) {
    uint64_t vals[RT_STATS_N];
    if (i < 0 || i >= RT_STATS_N) return -1;
    rt_stats_fill(vals);
    return vals[i] > (uint64_t)INT64_MAX ? INT64_MAX : (int64_t)vals[i];
}

/* At exit and on SIGTERM: the values are read once, then printed as the line when `line` is set (CAIMAN_STATS=1) and
   written as the record when CAIMAN_STATS_JSON named a path, so the two carry the same numbers. */
static inline void rt_stats_report(int line) {
    uint64_t vals[RT_STATS_N];
    RT_STATS_FILL(vals);
    if (line) rt_stats_line(vals);
    if (rt_stats_json_path[0] != 0) rt_stats_json(vals);
}
/* Unlinks and frees a block by its payload pointer (the payload follows the rt_blk header). */
static inline void rt_free_block(void* p) {
    rt_blk* blk = (rt_blk*)p - 1;
    rt_unlink_blk(blk);
    rt_stat_free(blk->size);
    rt_blk_release(blk);
}

static inline void* rt_alloc(size_t n) {
    rt_blk* b = rt_blk_get(n, 1);
    if (b == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    rt_stat_alloc(n, 0, 1, RT_SITE_BLOCK);
    rt_link_blk(b);
    return (void*)(b + 1);
}

static inline void* rt_calloc_zeroed(size_t count, size_t elem_size) {
    size_t n = 0;
    if (elem_size != 0 && count > (SIZE_MAX - sizeof(rt_blk)) / elem_size) {
        fprintf(stderr, "error: out of memory\n");
        exit(1);
    }
    n = count * elem_size;
    rt_blk* b = rt_blk_get(n, 1);
    if (b == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    rt_stat_alloc(n, 0, 1, RT_SITE_BLOCK);
    rt_link_blk(b);
    return (void*)(b + 1);
}

/* Frames are freed when they return (the caller frees its callee after reading the result), when a
   riverflow unwinds, and at exit. Only the bytes [zo, zo + zn) of a frame are zeroed: the emitter (cgen.rs) puts the
   places the cancel path frees (f_drop) in that range; the header, the result and the parameters are assigned by
   the frame's _new, and the rest are temporaries and locals the generated code writes before it reads. A freed frame is kept in a size-class free list
   (up to RT_FPOOL_KEEP per class; off under AddressSanitizer, so the sanitizer still sees every free, and with
   -DRT_NO_FRAME_POOL, which the measurements use to separate the pool from the zeroed prefix) for the next
   frame of that class. RT_FRAME_POISON fills the unzeroed part with 0xA5 to expose a read before a write. */
#define RT_FPOOL_KEEP 128
/* noinline on a static inline function: gcc warns (-Wattributes) that the two disagree; the split build (--emit-c-split) wants `static inline`
   for every runtime function, so -Wattributes is switched off for the rest of the file. */
#pragma GCC diagnostic ignored "-Wattributes"
#define RT_NOINLINE __attribute__((noinline))
static size_t* rt_fpool[RT_POOL_MAX_LOG + 1];
static unsigned rt_fpool_n[RT_POOL_MAX_LOG + 1];

static inline int rt_frame_class(size_t total) {
    return total <= ((size_t)1 << RT_POOL_MIN_LOG) ? RT_POOL_MIN_LOG : 64 - __builtin_clzll((unsigned long long)(total - 1));
}

/* The slow paths stay out of line: the fast path (a list pop, a list push) is small enough to be inlined into the
   scheduler's step loop without changing its register use (K3 gained 1 percent when they were inlined). */
static inline RT_NOINLINE void* rt_frame_malloc(size_t total, int k) {
    size_t* p = (size_t*)malloc(k != 0 ? ((size_t)1 << k) : total);
    if (p == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    return p;
}

static inline void* rt_frame_alloc(size_t n, size_t zo, size_t zn) {
    size_t total = sizeof(size_t) + n;
    size_t* p;
    int k = 0;
    if (RT_FPOOL_ON && total <= ((size_t)1 << RT_POOL_MAX_LOG)) k = rt_frame_class(total);
    if (k != 0 && rt_fpool[k] != NULL) {
        p = rt_fpool[k];
        rt_fpool[k] = *(size_t**)(p + 1);
        rt_fpool_n[k]--;
        rt_st_frames_pooled++;
    } else {
        p = (size_t*)rt_frame_malloc(total, k);
    }
    p[0] = n;
    RT_POISON_TAIL(p + 1, n);
    memset((char*)(p + 1) + zo, 0, zn);
    rt_stat_alloc_z(n, zn, 0, RT_SITE_FRAME);
    return (void*)(p + 1);
}

static inline RT_NOINLINE void rt_frame_release_slow(size_t* p) {
    free(p);
}

/* A frame is preceded by its size, so the stats can count its bytes when it is freed. */
static inline void rt_frame_free(rt_fhdr* f) {
    size_t* p = (size_t*)f - 1;
    size_t total = p[0] + sizeof(size_t);
    int k = 0;
    rt_stat_free(p[0]);
    if (RT_FPOOL_ON && total <= ((size_t)1 << RT_POOL_MAX_LOG)) k = rt_frame_class(total);
    if (k != 0 && rt_fpool_n[k] < RT_FPOOL_KEEP) {
        *(size_t**)(p + 1) = rt_fpool[k];
        rt_fpool[k] = p;
        rt_fpool_n[k]++;
        return;
    }
    rt_frame_release_slow(p);
}

/* Lane 285 (D4): the caller frees its callee knowing the callee's frame type (cgen.rs `call_user`), so `n` is
   `sizeof(callee_frame)`, the same number the callee's _new gave rt_frame_alloc and stored before the frame: the size class
   folds to a constant and the free is a push, without reading the size word (the profile build keeps the generic free). */
static inline void rt_frame_free_n(rt_fhdr* f, size_t n) {
    size_t* p = (size_t*)f - 1;
    size_t total = n + sizeof(size_t);
    int k = 0;
    rt_stat_free(n);
    if (RT_FPOOL_ON && total <= ((size_t)1 << RT_POOL_MAX_LOG)) k = rt_frame_class(total);
    if (k != 0 && rt_fpool_n[k] < RT_FPOOL_KEEP) {
        *(size_t**)(p + 1) = rt_fpool[k];
        rt_fpool[k] = p;
        rt_fpool_n[k]++;
        return;
    }
    rt_frame_release_slow(p);
}

#ifdef RT_ARENA_GUARD
static inline void rt_quar_drain(void);
#endif
static inline void rt_release_all(void) {
    int k;
#ifdef RT_ARENA_GUARD
    rt_quar_drain();     /* the quarantined buffers first: they go to the pool below; the arenas are freed by the list */
#endif
    while (rt_blocks != NULL) {
        rt_blk* n = rt_blocks->next;
        free(rt_blocks);
        rt_blocks = n;
    }
    for (k = RT_POOL_MIN_LOG; k <= RT_POOL_MAX_LOG; k++) {
        while (rt_pool[k] != NULL) {
            rt_blk* n = rt_pool[k]->anext;
            free(rt_pool[k]);
            rt_pool[k] = n;
        }
        rt_pool_n[k] = 0;
        while (rt_fpool[k] != NULL) {
            size_t* n = *(size_t**)(rt_fpool[k] + 1);
            free(rt_fpool[k]);
            rt_fpool[k] = n;
        }
        rt_fpool_n[k] = 0;
    }
}

static inline void rt_exit(int code);
static inline void rt_free_frames(void);
static inline void rt_chan_tables_release(void);
static inline void rt_fd_pages_release(void);
static inline void rt_dl_heap_release(void);
static inline void rt_term_cleanup(void);
static inline void rt_uring_cleanup(void);

/* The order of the exit path (lane 528, DECISIONS 117.528): the stdout flush; in a profile build the profiler's final write, first, because
   it is the one exit-time reader of the channel tables (rt_bk_cnum reads rt_chans and rt_dead_tab for the wait a deadlocked run still has
   open) and counts no stats key; then the release of the three channel tables when no channel record is left, so that every report that
   counts blocks (the allocation report, the heap dump, the stats line and record) sees them freed; then those reports, the frames and
   the blocks. A SIGTERM handler writes the same reports and frees nothing. */
static inline void rt_exit(int code) {
    fflush(stdout);
    rt_chan_tables_release();
    rt_fd_pages_release();
    rt_dl_heap_release();
    rt_term_cleanup();
    rt_uring_cleanup();
    rt_stats_report(rt_stats_on);
    rt_free_frames();
    rt_release_all();
    exit(code);
}

/* Lane 350 (DECISIONS 117.350 D1): the header of a counted block moved here from rt_rc.h, unchanged in layout, because a heap Str
   carries one in every program (the counted nodes of a recursive group, rt_rc.h, share it). A heap Str is ONE block: the header
   (count 1, flags 0, the static Str descriptor), then the text. `rt_str.h` points at the header; it is NULL for static text. A
   release with a NULL or an immortal header does nothing, so static text is never freed. A pinned Str (immortal bit) is never
   freed, exactly as before counting. The runtime is single-threaded, so the counts are plain increments while the shared bit is clear. */
/* Out of line: a count that would wrap panics (L2: "never wraps"). */
static inline void rt_rc_overflow(void) __attribute__((noreturn));
static inline void rt_rc_overflow(void) {
    fflush(stdout);
    fprintf(stderr, "error: reference count overflow\n");
    exit(1);
}

static inline void rt_retain_slow(rt_hdr* h) {
    if (h->flags & RT_F_IMMORTAL) return;
    if (__atomic_fetch_add(&h->count, 1, __ATOMIC_RELAXED) == UINT32_MAX) rt_rc_overflow();
}

static inline void rt_retain(void* p) {
    rt_hdr* h = (rt_hdr*)p;
    if (h == NULL) return;
    if (__builtin_expect(h->flags == 0, 1)) {
        if (__builtin_expect(++h->count == 0, 0)) rt_rc_overflow();
    } else {
        rt_retain_slow(h);
    }
}

/* 1 when the count of a node with a flag reached zero. */
static inline int rt_dec_slow(rt_hdr* h) {
    if (h->flags & RT_F_IMMORTAL) return 0;
    return __atomic_fetch_sub(&h->count, 1, __ATOMIC_ACQ_REL) == 1;
}


static const rt_desc rt_str_desc = { "Str", 0, NULL, NULL };

/* No Str is longer than 2^62 bytes: out of memory first (and the compiler may rely on it, so a copy of two Str is never sized as a wrap). */
#define RT_STR_MAX ((size_t)1 << 62)
static inline void rt_str_toolong(void) __attribute__((noreturn, cold, noinline));
static inline void rt_str_toolong(void) {
    fprintf(stderr, "error: out of memory\n");
    exit(1);
}

/* A new heap Str of n bytes, count 1; *dst is the text to fill. */
static inline rt_str rt_str_new(size_t n, char** dst) {
    if (__builtin_expect(n > RT_STR_MAX, 0)) rt_str_toolong();
    rt_hdr* h = (rt_hdr*)rt_alloc(sizeof(rt_hdr) + (n > 0 ? n : 1));
    rt_str r;
    h->count = 1;
    h->flags = 0;
    h->desc = &rt_str_desc;
    r.p = (const char*)(h + 1);
    r.n = n;
    r.h = h;
    *dst = (char*)(h + 1);
    return r;
}

/* One more holder of the text (NULL: static, nothing to count). */
static inline void rt_str_retain(rt_str s) {
    rt_hdr* h = s.h;
    if (h == NULL) return;
    if (__builtin_expect(h->flags == 0, 1)) {
        if (__builtin_expect(++h->count == 0, 0)) rt_rc_overflow();
    } else {
        rt_retain_slow(h);
    }
}

/* One holder less; the block is freed with its last holder. */
static inline void rt_str_release(rt_str s) {
    rt_hdr* h = s.h;
    if (h == NULL) return;
    if (__builtin_expect(h->flags == 0, 1)) {
        if (--h->count == 0) rt_free_block(h);
    } else if (rt_dec_slow(h)) {
        rt_free_block(h);
    }
}

/* Releases the Str in a place and empties the header there (idempotent: a cancelled frame's drop sees NULL). */
static inline void rt_str_release_slot(rt_str* s) {
    rt_str v = *s;
    s->h = NULL;
    rt_str_release(v);
}

/* The Str enters a holder nothing counts (a record field, a Vec, a channel, a capture, a tail-call argument): it is never freed. */
static inline void rt_str_pin(rt_str s) {
    if (s.h != NULL) s.h->flags |= RT_F_IMMORTAL;
}
static inline void rt_b_bytes(rt_buf* b, const char* s, size_t n) {
    if (b->n + n > b->cap) {
        size_t nc = b->cap ? b->cap : 64;
        char* np;
        while (nc < b->n + n) nc *= 2;
        np = (char*)rt_alloc(nc);
        if (b->n > 0) memcpy(np, b->p, b->n);
        if (b->p != NULL) rt_free_block(b->p);
        b->p = np;
        b->cap = nc;
    }
    if (n > 0) memcpy(b->p + b->n, s, n);
    b->n += n;
}

/* Frees a message buffer built by rt_b_bytes (an rt_alloc block). */
static inline void rt_buf_free(rt_buf* m) {
    if (m->p != NULL) rt_free_block(m->p);
    m->p = NULL;
    m->n = 0;
    m->cap = 0;
}

static inline void rt_b_str(rt_buf* b, const char* s) {
    rt_b_bytes(b, s, strlen(s));
}

static inline void rt_b_int(rt_buf* b, int64_t v) {
    char tmp[32];
    int k = snprintf(tmp, sizeof tmp, "%lld", (long long)v);
    rt_b_bytes(b, tmp, (size_t)k);
}
static inline void rt_b_uint(rt_buf* b, uint64_t v) {
    char tmp[32];
    int k = snprintf(tmp, sizeof tmp, "%llu", (unsigned long long)v);
    rt_b_bytes(b, tmp, (size_t)k);
}

/* A Float as text, the same as interp.rs's float_text: the shortest digits that read back as the same number, then
   positional for decimal exponents -5 to 15 (always with a ".0" or a fraction) and scientific outside (1e16, 1.5e-7).
   NaN, inf and -inf are words; -0.0 keeps its sign. */
static inline void rt_b_float(rt_buf* b, double x) {
    char tmp[48];
    char dig[24];
    int p, nd = 0, e, i;
    double ax;
    if (x != x) { rt_b_str(b, "NaN"); return; }
    if (x > 1.7976931348623157e308) { rt_b_str(b, "inf"); return; }
    if (x < -1.7976931348623157e308) { rt_b_str(b, "-inf"); return; }
    if (x == 0.0) { rt_b_str(b, __builtin_signbit(x) ? "-0.0" : "0.0"); return; }
    ax = x < 0.0 ? -x : x;
    for (p = 0; p < 17; p++) {
        snprintf(tmp, sizeof tmp, "%.*e", p, ax);
        if (strtod(tmp, NULL) == ax) break;
    }
    /* tmp is d[.ddd]e[+-]XX */
    dig[nd++] = tmp[0];
    i = 1;
    if (tmp[1] == '.') {
        for (i = 2; tmp[i] != 'e'; i++) dig[nd++] = tmp[i];
    }
    e = atoi(tmp + i + 1);
    if (x < 0.0) rt_b_str(b, "-");
    if (e >= -5 && e < 16) {
        if (e >= 0) {
            int il = e + 1;
            for (i = 0; i < il; i++) rt_b_bytes(b, i < nd ? &dig[i] : "0", 1);
            rt_b_str(b, ".");
            if (nd > il) rt_b_bytes(b, dig + il, (size_t)(nd - il)); else rt_b_str(b, "0");
        } else {
            rt_b_str(b, "0.");
            for (i = 0; i < -e - 1; i++) rt_b_str(b, "0");
            rt_b_bytes(b, dig, (size_t)nd);
        }
    } else {
        rt_b_bytes(b, dig, 1);
        if (nd > 1) { rt_b_str(b, "."); rt_b_bytes(b, dig + 1, (size_t)(nd - 1)); }
        snprintf(tmp, sizeof tmp, "e%d", e);
        rt_b_str(b, tmp);
    }
}

/* floor, ceil and round without libm. A double with magnitude 2^52 or more, a NaN and an infinity are whole already.
   The sign of a zero result follows the argument, as in IEEE. round is half away from zero. */
static inline double rt_f_floor(double x) {
    double t;
    if (!(x > -4503599627370496.0 && x < 4503599627370496.0)) return x;
    t = (double)(int64_t)x;
    if (t > x) t -= 1.0;
    return __builtin_copysign(t, x);
}
static inline double rt_f_ceil(double x) {
    double t;
    if (!(x > -4503599627370496.0 && x < 4503599627370496.0)) return x;
    t = (double)(int64_t)x;
    if (t < x) t += 1.0;
    return __builtin_copysign(t, x);
}
static inline double rt_f_round(double x) {
    double t, d;
    if (!(x > -4503599627370496.0 && x < 4503599627370496.0)) return x;
    t = (double)(int64_t)x;
    d = x - t;
    if (d >= 0.5) t += 1.0; else if (d <= -0.5) t -= 1.0;
    return __builtin_copysign(t, x);
}
static inline int64_t rt_f_bits(double x) {
    uint64_t u;
    int64_t i;
    if (x != x) {
        u = UINT64_C(0x7ff8000000000000);
    } else {
        memcpy(&u, &x, sizeof u);
    }
    memcpy(&i, &u, sizeof i);
    return i;
}
static inline double rt_f_from_bits(int64_t b) {
    uint64_t u;
    double x;
    memcpy(&u, &b, sizeof u);
    if (((u >> 52) & 2047u) == 2047u && (u & UINT64_C(0x000fffffffffffff)) != 0) {
        u = UINT64_C(0x7ff8000000000000);
    }
    memcpy(&x, &u, sizeof x);
    return x;
}
static rt_buf rt_sb; /* scratch: the text of one value or one message */

static inline void rt_sb_reset(void) {
    rt_sb.n = 0;
}

static inline int rt_str_is(rt_str s, const char* lit) {
    size_t n = strlen(lit);
    return s.n == n && memcmp(s.p, lit, n) == 0;
}

/* The first `key=value` pair of `raw` (pairs are split at `;`; a piece without `=` is skipped). */
static inline int rt_dec_find(rt_str raw, const char* key, size_t klen, rt_str* out) {
    size_t i = 0;
    while (i <= raw.n) {
        size_t j = i, e = i;
        while (j < raw.n && raw.p[j] != ';') j++;
        while (e < j && raw.p[e] != '=') e++;
        if (e < j && (size_t)(e - i) == klen && memcmp(raw.p + i, key, klen) == 0) {
            out->p = raw.p + e + 1;
            out->n = j - e - 1;
            out->h = raw.h;
            return 1;
        }
        i = j + 1;
    }
    return 0;
}

/* Parses an optional sign and decimal digits, and checks the value against the width's range (DECISIONS.md 24.2).
   lomag is the magnitude of the lowest value (0 for an unsigned width), hi the highest. The magnitude is a uint64_t built
   with the overflow builtins: a value past 2^64 is out of every width's range. *out holds the two's complement bits. */
static inline int rt_dec_int(rt_str s, uint64_t lomag, uint64_t hi, uint64_t* out) {
    size_t i = 0;
    int neg = 0;
    uint64_t acc = 0;
    if (s.n == 0) return 0;
    if (s.p[0] == '+' || s.p[0] == '-') {
        neg = s.p[0] == '-';
        i = 1;
    }
    if (i >= s.n) return 0;
    for (; i < s.n; i++) {
        if (s.p[i] < '0' || s.p[i] > '9') return 0;
        if (__builtin_mul_overflow(acc, (uint64_t)10, &acc) || __builtin_add_overflow(acc, (uint64_t)(s.p[i] - '0'), &acc)) return 0;
    }
    if (neg ? acc > lomag : acc > hi) return 0;
    *out = neg ? (uint64_t)0 - acc : acc;
    return 1;
}

static inline rt_str rt_str_cat(rt_str a, rt_str b) {
    char* p;
    if (__builtin_expect(a.n > RT_STR_MAX || b.n > RT_STR_MAX, 0)) rt_str_toolong();
    rt_str r = rt_str_new(a.n + b.n, &p);
    if (a.n > 0) memcpy(p, a.p, a.n);
    if (b.n > 0) memcpy(p + a.n, b.p, b.n);
    rt_stat_copy_user((uint64_t)(a.n + b.n));
    return r;
}

static inline rt_str rt_net_call(rt_str addr) {
    rt_buf m;
    rt_str s;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "stub response from ");
    rt_b_bytes(&m, addr.p, addr.n);
    s.p = m.p;
    s.n = m.n;
    s.h = NULL;
    return s;
}

/* Lane 134: a sealed local channel's slot is given back for reuse when its creator finishes (rt_reclaim_chans). Under
   AddressSanitizer (gcc's __SANITIZE_ADDRESS__, clang's __has_feature(address_sanitizer)) it never is, so a hole in the
   compiler's sealed proof (a send on a freed channel) stays a loud error (rt_send_dead) instead of aliasing the next channel;
   -DRT_NO_CHAN_REUSE does the same in any build. */
#if defined(__SANITIZE_ADDRESS__) && !defined(RT_NO_CHAN_REUSE)
#define RT_NO_CHAN_REUSE 1
#endif
#if defined(__has_feature)
#if __has_feature(address_sanitizer) && !defined(RT_NO_CHAN_REUSE)
#define RT_NO_CHAN_REUSE 1
#endif
#endif
typedef struct rt_uwinfo { const char* fname; const char* tname; int has_dl; int64_t dl; } rt_uwinfo;
extern const rt_uwinfo rt_uwtab[];
extern rt_fhdr* rt_uw_new(int k, void* v);

/* A resource binding: where its value is, where its serial is, its size, and its unwinder (rt_uwtab). */
typedef struct rt_slot { void* val; int64_t* serial; size_t sz; int k; } rt_slot;
typedef struct rt_uwq { int k; void* val; const char* fname; const char* tname; int has_dl; int64_t dl; struct rt_uwq* next; } rt_uwq;
#ifndef ST_WSELECT
#define ST_WSELECT 8
#endif

typedef struct rt_trace_pod {
    int64_t trace_hi;
    int64_t trace_lo;
    int64_t span_id;
    int64_t apm_packed;
} rt_trace_pod;

typedef struct rt_ctx_pod {
    int64_t deadline_ns;           /* 0 = unbounded; monotonic ns */
    int64_t cancel_handle;         /* 0 = immortal root; ((gen_u32 << 32) | slot_u32) */
    rt_trace_pod trace;            /* 32 bytes */
    int64_t tenant_principal_hash; /* keyed 64-bit hash, 0 = anonymous */
    int64_t scope_epoch;           /* [63..48] depth | [47..0] origin_riverflow_num */
} rt_ctx_pod;
_Static_assert(sizeof(rt_ctx_pod) == 64, "rt_ctx_pod must be 64 bytes");

typedef struct rt_ctx_frame {
    uint64_t deadline_ns;
    int64_t  cancel_handle;
    int64_t  serial;
} rt_ctx_frame;

typedef struct rt_sel_node rt_sel_node;
typedef struct rt_sel_list {
    rt_sel_node* head;
    rt_sel_node* tail;
} rt_sel_list;

struct rt_sel_node {
    rt_sel_node* prev;
    rt_sel_node* next;
    rt_sel_list* list; /* &chan->sel_rw or &chan->sel_sw; NULL for ctx_done/after */
    int32_t task_id;
    int32_t arm_idx;
};
_Static_assert(sizeof(rt_sel_node) == 32, "rt_sel_node must be 32 bytes");

/* Cleanups of plain/wrapped C stack frames that longjmp(rt_fail_jb/rt_abandon_jb) would otherwise skip (B-2298). */
typedef struct rt_pclean { void (*fn)(void*); struct rt_pclean* next; } rt_pclean;

typedef struct rt_task {
    const char* name;
    int status;
    int wait_arg;
    int* wait_ids;
    int wait_n;
    int cancelled;
    int unwinding;
    /* Lane 284 (F1): the riverflow failed (a runtime error): it unwinds like a cancelled one and a join of it fails (F2). */
    int failed;
    rt_fhdr** frames;
    int nframes;
    int capframes;
    void* result;
    size_t resultsz;
    int has_result;
    /* Lane 916 (B-2201, B-2202): the by-tag drop of the result, set at the spawn (rt_result_drop, rt_race_drop) when the result owns a
       buffer or is counted (NULL otherwise); rt_result_copy clears it when the join or the race winner moves the result out, and
       rt_reclaim_all runs it on a result nobody took. */
    void (*rdrop)(void*);
    int race_active;
    int race_n;
    int* race_ids;
    int race_winner;
    /* Resource bindings of a state machine's frames, innermost last (R-OWN-9): what unwinding runs. */
    rt_slot* slots;
    int nslots;
    int capslots;
    rt_slot slots_inl[8];
    /* The on_unwind calls still to run, in order, and the deadline counter of the running one (DECISIONS.md 17.5). */
    rt_uwq* uwq_head;
    rt_uwq* uwq_tail;
    int has_budget;
    int64_t budget;
    /* Host I/O (DECISIONS.md 25.4): a riverflow waiting on a descriptor (ST_WFD), its direction (1 for write),
       whether the scheduler saw it ready, and the descriptor of a connection in progress (fd + 1; 0 for none). */
    int wait_write;
    int fd_ready;
    /* B-1003 (lane 371): epoll refused this wait's descriptor, so it is waited on by poll(2) and counted in rt_npollonly. */
    int poll_only;
    int64_t pend_plus1;
    /* Socket wait deadline (lane 135 N4): milliseconds for this riverflow's next wait (0 none), the absolute monotonic
       time of the wait it is in (ns, 0 none), its index in the 4-ary deadline min-heap (-1 not in heap, B-2405), and
       whether that wait ended by timeout (the retried call then fails). */
    int64_t dl_ms_next;
    uint64_t wait_deadline_ns;
    int dl_heap_idx;
    int timed_out;
    /* Opt-in Linux io_uring batched send slot (-1 none) and saved deadline for EAGAIN fallback (B-2429). */
    int uring_slot;
    uint64_t uring_dl_ns;
    /* Ready queue (B4): in the queue; next waiter on the same channel (a task waits on at most one list). */
    int queued;
    int wnext;
    /* Reclaim (lane 029): detached = the spawn's handle was dropped, so nobody can join or cancel it; rest = the
       list a race waits on for its losers. */
    int detached;
    struct rt_chan* chans;
    /* Lane 492: the counted channels the spawn of this riverflow named as arguments (their slots), each held once until it finishes
       (rt_task_hold, rt_release_held in rt_finish): the first two in `held`, the rest in the block `heldx` (NULL until a third comes), `nheld`
       in all. A riverflow that never finishes (abandoned at exit, deadlocked) owns no block of its own for them in the common case. */
    int held[2];
    int nheld;
    int* heldx;
    int* rest;
    /* Lane 134: num = the riverflow's number (main 0, then 1, 2, ... one per spawn, never reused; what traces and
       `<riverflow N>` print, the interpreter's task index; the slot in rt_tasks is reused, the number is not). jw and jwn =
       the slot and the number of the riverflow waiting on this one in a join, race or cancel-wait (jw -1 for none). */
    int64_t num;
    int jw;
    int64_t jwn;
    rt_pclean* pclean;
    /* B-2491 / B-2495: inline 8-frame Context stack, cancel waiter link, and select state. */
    rt_ctx_frame* ctx_stk;      /* NULL until ctx_depth > 8; freed on task teardown */
    int ctx_depth;
    int ctx_cap;
    int cancel_woke;            /* 1 if woken by rt_cancel_fire */
    int ctx_cancel_latched;     /* latched across rt_net_timed_out for ctx_was_canceled() */
    int cwait_slot;             /* <= 0 if not linked as cancel waiter */
    int cwait_prev;
    int cwait_next;
    int sel_winner;             /* -1 while ST_WSELECT; >= 0 once claimed */
    rt_sel_node* sel_nodes;     /* frame-embedded array from generated struct F_<fn> */
    int sel_n;                  /* count of nodes in sel_nodes */
    int sel_after_arm;          /* -1 or arm index for `after` deadline expiry */
    int sel_ctx_arm;            /* -1 or arm index for `ctx_done` cancel/deadline wake */
    uint64_t sel_ctx_dl_ns;     /* explicit deadline_ns of ctx_done(c) arm; 0 if unbounded */
    rt_ctx_frame ctx_inl[8];
} rt_task;

typedef struct rt_chan {
    int64_t cap;
    int policy;
    /* Lane 077: 1 when the run is seeded (a copy of rt_seeded made at rt_chan_new), else 0. The push and the receive test this field, not
       the global: it sits in the cache line they have just read, so the unseeded path pays one compare of memory with 0 (B-1262). It fills
       the padding after `policy`, so the channel is no larger for it. */
    unsigned char seeded;
    /* Lane 492 (B-473 first slice): counted = 1 when the channel is freed by its hold count (`holds`: the `let` bindings of the channel and the
       spawn arguments that name it, rt_chan_hold, rt_chan_release, rt_task_hold); 0 for every other channel, whose hold calls do nothing. It and
       `local` (a value of 0 to 2) share the padding after `seeded`, and `holds` sits where `local` was, so the record is no larger. */
    unsigned char counted;
    unsigned char local;
    size_t esz;
    unsigned char* buf;
    size_t bcap;
    size_t head;
    size_t count;
    /* FIFO lists of the riverflows blocked on a send (room) and on a recv (a message), by task id; -1 for none. */
    int sw_head, sw_tail, rw_head, rw_tail;
    int id;
    /* Reclaim (lane 029): local = the compiler proved no other riverflow can receive on it (cgen.rs chan_local); the
       creating riverflow's list of channels, freed when it finishes. Lane 134: local is 0 (not local), 1 (local: the creator
       is the only receiver, a sender may outlive it, so a tombstone is kept and the slot is never reused) or 2 (sealed: local,
       and the channel value never leaves the creating riverflow, so once that finished nobody can name the channel: no sender
       can exist, no tombstone is needed and the slot is reused). num = the creation number (the interpreter's channel index;
       id is the slot in rt_chans, which a sealed channel's successor may take). */
    int holds;
    int64_t num;
    struct rt_chan* onext;
    /* Frees what one buffered element owns (a Bytes buffer inside it); NULL when the element type owns nothing. */
    void (*drop)(void*);
    /* Lane 077: seeded runs only (NULL otherwise). The tick each buffered message becomes visible at, in step with buf (same
       ring: slot (head + i) % bcap), allocated and grown with it and freed with it. */
    uint64_t* vis;
    /* B-2495: select waiter lists (non-intrusive to sw_head/rw_head single-channel fast path). */
    rt_sel_list sel_rw;
    rt_sel_list sel_sw;
} rt_chan;

/* What a freed local channel leaves behind, by channel id (grown on demand): the sends it would still have buffered
   (capacity minus the buffered messages dropped at the free), its policy and its element drop. The channel then behaves
   exactly like one nobody receives on (the interpreter's view): the first `room` sends are dropped, the next ones follow
   the policy (Block waits forever, Fail gets Err(Full)). */
typedef struct rt_dead_info {
    int64_t room;
    int policy; /* -1: a sealed channel (lane 134): no sender can exist, a send on it is a compiler bug */
    void (*drop)(void*);
    int64_t num; /* the channel's creation number, for the traces of a send on it */
    int ghost1;  /* lane 077: seeded runs only: 1 + the index of the ghost (rt_ghost) of the messages the interpreter still holds, 0 for none */
} rt_dead_info;

/* Lane 077: the interpreter never frees a channel, so the messages a freed channel held (and the ones later sent into its free room)
   stay in its buffer, and the clock advance looks at their front. A ghost keeps just the visible ticks of those messages, as a ring
   (plain malloc; seeded runs only), so a seeded C run advances the clock where the interpreter does. */
typedef struct rt_ghost { uint64_t* tick; size_t head; size_t count; size_t cap; } rt_ghost;

static rt_task** rt_tasks = NULL;
/* What rt_tasks[id] points to once a riverflow's record is freed: done, not cancelled, nothing owned. */
/* What rt_chans[id] points to once a local channel is freed (its receiver is gone; rt_dead_info says what a send does).
   cap 0: it is never runnable for a blocked sender, so it is never woken. */
static rt_dead_info* rt_dead_tab = NULL;
static int rt_dead_cap = 0;
static rt_chan rt_dead_chan = { .cap = 0, .sw_head = -1, .sw_tail = -1, .rw_head = -1, .rw_tail = -1, .id = -1, .sel_rw = { NULL, NULL }, .sel_sw = { NULL, NULL } };
static rt_task rt_dead_task = { .name = "(freed)", .status = ST_DONE, .dl_heap_idx = -1, .uring_slot = -1, .num = -1, .jw = -1, .cwait_slot = -1, .cwait_prev = -1, .cwait_next = -1, .sel_winner = -1, .sel_after_arm = -1, .sel_ctx_arm = -1 };
/* Lane 134: the free slots of rt_tasks, a FIFO list threaded through rt_tfree (rt_tfree[s] is the next free slot after s,
   -1 for none; same capacity as rt_tasks), its head and tail; the number of riverflows spawned so far (the next one is
   rt_nspawned + 1); and the sticky flag set when a riverflow got a second live waiter (rt_jw_add): rt_wake_done then scans.
   One global per line: the split build (cgen.rs split_runtime) turns each `static` line into one `extern` declaration. */
static int* rt_tfree = NULL;
static int rt_tfh = -1;
static int rt_tft = -1;
static int64_t rt_nspawned = 0;
static int rt_jscan = 0;
/* The same for the slots of rt_chans (only a sealed channel's slot is given back, rt_reclaim_chans), and the number of
   channels made so far. */
static int* rt_cfree = NULL;
static int rt_cfh = -1;
static int rt_cft = -1;
static int64_t rt_nchanmade = 0;
static jmp_buf rt_abandon_jb;
/* Lane 284: where a failing riverflow other than main jumps back to (set once in rt_main, outside the step loop), and whether it
   is set (a runtime used without rt_main, as the C unit tests do, exits on every failure). */
static jmp_buf rt_fail_jb;
static int rt_fail_armed = 0;
/* Set right before an internal error (a broken compiler proof, never a program's own error): it ends the program wherever it
   happens, since the runtime's state can no longer be trusted. */
static int rt_fail_fatal = 0;
static int64_t rt_serial_ctr = 0;
static int rt_ntasks = 0;
static int rt_captasks = 0;
static rt_chan** rt_chans = NULL;
static int rt_nchans = 0;
static int rt_capchans = 0;
static int rt_cur = 0;
static int rt_halted = 0;
static int rt_error = 0;
static uint64_t rt_step = 0;
/* Lane 077 (DECISIONS 103.76 AD1): the seeded schedule. rt_seeded is set once, in rt_init_process, from CAIMAN_SEED; it is the one
   flag the dispatch, the send and the receive test (a predicted branch). rt_sim_rng is the interpreter's splitmix64 state (it
   starts at the seed), rt_sim_tick the logical tick, rt_sim_skew the clock skew of each riverflow by its number (rt_sim_nskew
   entries, rt_sim_capskew allocated), rt_sim_wall0 and rt_sim_mono0 the start of the two virtual clocks. One global per line. */
static int rt_seeded = 0;
static uint64_t rt_sim_rng = 0;
static uint64_t rt_sim_tick = 0;
static int64_t* rt_sim_skew = NULL;
static int64_t rt_sim_nskew = 0;
static int64_t rt_sim_capskew = 0;
static int64_t rt_sim_wall0 = 0;
static int64_t rt_sim_mono0 = 0;
static rt_ghost* rt_ghosts = NULL;
static int rt_nghosts = 0;
static int rt_capghosts = 0;

static rt_str* rt_pend = NULL;
static size_t rt_npend = 0;
static size_t rt_cappend = 0;
static rt_str* rt_dur = NULL;
static size_t rt_ndur = 0;
static size_t rt_capdur = 0;

/* B-2491: generational cancel tree table (slot 0 reserved as immortal root; handle = (gen << 32) | slot). */
#define RT_CANCEL_MAX_SLOTS (1 << 20)
typedef struct rt_cancel_slot {
    uint32_t gen;
    uint8_t  in_use;
    uint8_t  fired;
    int32_t  parent;
    int32_t  first_child;
    int32_t  next_sibling;
    int32_t  prev_sibling;
    int32_t  waiter_head;
    int32_t  next_free;
} rt_cancel_slot;

static rt_cancel_slot* rt_cancel_tab = NULL;
static int rt_cancel_cap = 0;
static int rt_cancel_n = 0;
static int rt_cancel_free_head = -1;
static int64_t rt_ctx_serial_ctr = 0;

static inline void rt_fail_s(const char* s);
static inline void rt_enqueue(int i);
static inline void rt_fd_close(int fd);
static inline void rt_wfd_detach(int h);
static inline int rt_sel_try_claim_raw(int tid, int arm_idx);

static inline uint64_t rt_ctx_min_nonzero(uint64_t a, uint64_t b) {
    if (a == 0) return b;
    if (b == 0) return a;
    return a < b ? a : b;
}

static inline rt_ctx_frame* rt_ctx_frame_at(rt_task* t, int idx) {
    return idx < 8 ? &t->ctx_inl[idx] : &t->ctx_stk[idx - 8];
}

static inline uint64_t rt_ctx_top_deadline_ns(int tid) {
    rt_task* t;
    if (tid < 0 || tid >= rt_ntasks) return 0;
    t = rt_tasks[tid];
    if (t == &rt_dead_task || t->ctx_depth <= 0) return 0;
    return rt_ctx_frame_at(t, t->ctx_depth - 1)->deadline_ns;
}

static inline int64_t rt_ctx_top_cancel(int tid) {
    rt_task* t;
    if (tid < 0 || tid >= rt_ntasks) return 0;
    t = rt_tasks[tid];
    if (t == &rt_dead_task || t->ctx_depth <= 0) return 0;
    return rt_ctx_frame_at(t, t->ctx_depth - 1)->cancel_handle;
}

static inline void rt_cancel_ensure_init(void) {
    if (__builtin_expect(rt_cancel_tab != NULL, 1)) return;
    rt_cancel_cap = 64;
    rt_cancel_tab = (rt_cancel_slot*)rt_alloc(sizeof(rt_cancel_slot) * (size_t)rt_cancel_cap);
    rt_cancel_tab[0].gen = 0;
    rt_cancel_tab[0].in_use = 1;
    rt_cancel_tab[0].fired = 0;
    rt_cancel_tab[0].parent = -1;
    rt_cancel_tab[0].first_child = -1;
    rt_cancel_tab[0].next_sibling = -1;
    rt_cancel_tab[0].prev_sibling = -1;
    rt_cancel_tab[0].waiter_head = -1;
    rt_cancel_tab[0].next_free = -1;
    rt_cancel_n = 1;
    rt_cancel_free_head = -1;
}

static inline int rt_cancel_lookup(int64_t handle) {
    uint32_t slot, gen;
    if (handle <= 0 || rt_cancel_tab == NULL) return -1;
    slot = (uint32_t)((uint64_t)handle & 0xffffffffu);
    gen = (uint32_t)((uint64_t)handle >> 32);
    if (slot == 0 || (int)slot >= rt_cancel_n) return -1;
    if (!rt_cancel_tab[slot].in_use || rt_cancel_tab[slot].gen != gen) return -1;
    return (int)slot;
}

static inline void rt_cwait_detach(int tid) {
    rt_task* t;
    int slot, pv, nx;
    if (tid < 0 || tid >= rt_ntasks) return;
    t = rt_tasks[tid];
    if (t == &rt_dead_task) return;
    slot = t->cwait_slot;
    if (slot <= 0 || rt_cancel_tab == NULL || slot >= rt_cancel_n) {
        t->cwait_slot = -1;
        t->cwait_prev = -1;
        t->cwait_next = -1;
        return;
    }
    pv = t->cwait_prev;
    nx = t->cwait_next;
    if (pv >= 0 && pv < rt_ntasks && rt_tasks[pv] != &rt_dead_task) rt_tasks[pv]->cwait_next = nx;
    else if (rt_cancel_tab[slot].waiter_head == tid) rt_cancel_tab[slot].waiter_head = nx;
    if (nx >= 0 && nx < rt_ntasks && rt_tasks[nx] != &rt_dead_task) rt_tasks[nx]->cwait_prev = pv;
    t->cwait_slot = -1;
    t->cwait_prev = -1;
    t->cwait_next = -1;
}

static inline void rt_cwait_attach(int tid, int64_t cancel_handle) {
    int slot, old;
    rt_task* t;
    rt_cwait_detach(tid);
    if (cancel_handle <= 0) return;
    slot = rt_cancel_lookup(cancel_handle);
    if (slot <= 0) return;
    t = rt_tasks[tid];
    old = rt_cancel_tab[slot].waiter_head;
    t->cwait_slot = slot;
    t->cwait_prev = -1;
    t->cwait_next = old;
    if (old >= 0 && old < rt_ntasks && rt_tasks[old] != &rt_dead_task) rt_tasks[old]->cwait_prev = tid;
    rt_cancel_tab[slot].waiter_head = tid;
}

static inline void rt_sel_detach_all(int tid) {
    rt_task* t = rt_tasks[tid];
    int k;
    if (t == &rt_dead_task || t->sel_nodes == NULL || t->sel_n <= 0) return;
    for (k = 0; k < t->sel_n; k++) {
        rt_sel_node* nd = &t->sel_nodes[k];
        rt_sel_list* lst = nd->list;
        if (lst == NULL) continue;
        if (nd->prev != NULL) nd->prev->next = nd->next;
        else lst->head = nd->next;
        if (nd->next != NULL) nd->next->prev = nd->prev;
        else lst->tail = nd->prev;
        nd->prev = NULL;
        nd->next = NULL;
        nd->list = NULL;
    }
}

static inline void rt_cancel_wake_waiters(int slot) {
    while (rt_cancel_tab[slot].waiter_head >= 0) {
        int tid = rt_cancel_tab[slot].waiter_head;
        rt_task* wt = (tid >= 0 && tid < rt_ntasks) ? rt_tasks[tid] : &rt_dead_task;
        rt_cwait_detach(tid);
        if (wt == &rt_dead_task) continue;
        if (wt->status == ST_WFD) {
            rt_wfd_detach(tid);
            if (wt->pend_plus1 > 0) {
                rt_fd_close((int)(wt->pend_plus1 - 1));
                wt->pend_plus1 = 0;
            }
            wt->fd_ready = 0;
            wt->cancel_woke = 1;
            wt->status = ST_READY;
            rt_enqueue(tid);
        } else if (wt->status == ST_WSELECT && wt->sel_ctx_arm >= 0) {
            if (rt_sel_try_claim_raw(tid, wt->sel_ctx_arm)) wt->cancel_woke = 1;
        }
    }
}

static inline int64_t rt_cancel_new(int64_t parent_handle) {
    int parent_slot = -1;
    int parent_fired = 0;
    int s;
    rt_cancel_ensure_init();
    if (parent_handle == 0) {
        parent_slot = 0;
    } else {
        parent_slot = rt_cancel_lookup(parent_handle);
        if (parent_slot < 0) {
            parent_fired = 1;
        } else {
            parent_fired = rt_cancel_tab[parent_slot].fired != 0;
        }
    }
    if (rt_cancel_free_head >= 0) {
        s = rt_cancel_free_head;
        rt_cancel_free_head = rt_cancel_tab[s].next_free;
    } else {
        if (rt_cancel_n == rt_cancel_cap) {
            int nc;
            rt_cancel_slot* nt;
            if (rt_cancel_cap >= RT_CANCEL_MAX_SLOTS) return -1;
            nc = rt_cancel_cap * 2;
            if (nc > RT_CANCEL_MAX_SLOTS) nc = RT_CANCEL_MAX_SLOTS;
            nt = (rt_cancel_slot*)rt_alloc(sizeof(rt_cancel_slot) * (size_t)nc);
            memcpy(nt, rt_cancel_tab, sizeof(rt_cancel_slot) * (size_t)rt_cancel_n);
            rt_free_block(rt_cancel_tab);
            rt_cancel_tab = nt;
            rt_cancel_cap = nc;
        }
        s = rt_cancel_n++;
        rt_cancel_tab[s].gen = 1;
    }
    if (rt_cancel_tab[s].gen == 0) rt_cancel_tab[s].gen = 1;
    rt_cancel_tab[s].in_use = 1;
    rt_cancel_tab[s].fired = (uint8_t)(parent_fired ? 1 : 0);
    rt_cancel_tab[s].first_child = -1;
    rt_cancel_tab[s].waiter_head = -1;
    rt_cancel_tab[s].next_free = -1;
    if (parent_slot >= 0) {
        int fc = rt_cancel_tab[parent_slot].first_child;
        rt_cancel_tab[s].parent = parent_slot;
        rt_cancel_tab[s].prev_sibling = -1;
        rt_cancel_tab[s].next_sibling = fc;
        if (fc >= 0) rt_cancel_tab[fc].prev_sibling = s;
        rt_cancel_tab[parent_slot].first_child = s;
    } else {
        rt_cancel_tab[s].parent = -1;
        rt_cancel_tab[s].prev_sibling = -1;
        rt_cancel_tab[s].next_sibling = -1;
    }
    return ((int64_t)rt_cancel_tab[s].gen << 32) | (int64_t)(uint32_t)s;
}

static inline void rt_cancel_fire(int64_t handle) {
    int root = rt_cancel_lookup(handle);
    int cur;
    if (root <= 0 || rt_cancel_tab[root].fired) return;
    cur = root;
    for (;;) {
        if (!rt_cancel_tab[cur].fired) {
            rt_cancel_tab[cur].fired = 1;
            rt_cancel_wake_waiters(cur);
        }
        if (rt_cancel_tab[cur].first_child >= 0) {
            cur = rt_cancel_tab[cur].first_child;
            continue;
        }
        while (cur != root && rt_cancel_tab[cur].next_sibling < 0) {
            cur = rt_cancel_tab[cur].parent;
            if (cur < 0) return;
        }
        if (cur == root) break;
        cur = rt_cancel_tab[cur].next_sibling;
    }
}

static inline void rt_cancel_release(int64_t handle) {
    int s = rt_cancel_lookup(handle);
    int p, ps, ns, c;
    uint32_t ng;
    if (s <= 0) return;
    while (rt_cancel_tab[s].waiter_head >= 0) rt_cwait_detach(rt_cancel_tab[s].waiter_head);
    p = rt_cancel_tab[s].parent;
    ps = rt_cancel_tab[s].prev_sibling;
    ns = rt_cancel_tab[s].next_sibling;
    if (p >= 0 && p < rt_cancel_n && rt_cancel_tab[p].in_use) {
        if (ps >= 0) rt_cancel_tab[ps].next_sibling = ns;
        else rt_cancel_tab[p].first_child = ns;
        if (ns >= 0) rt_cancel_tab[ns].prev_sibling = ps;
    }
    rt_cancel_tab[s].parent = -1;
    rt_cancel_tab[s].prev_sibling = -1;
    rt_cancel_tab[s].next_sibling = -1;
    c = rt_cancel_tab[s].first_child;
    while (c >= 0) {
        int nc = rt_cancel_tab[c].next_sibling;
        rt_cancel_tab[c].parent = -1;
        rt_cancel_tab[c].prev_sibling = -1;
        rt_cancel_tab[c].next_sibling = -1;
        c = nc;
    }
    rt_cancel_tab[s].first_child = -1;
    ng = (rt_cancel_tab[s].gen + 1u) & 0x7fffffffu;
    if (ng == 0) ng = 1;
    rt_cancel_tab[s].gen = ng;
    rt_cancel_tab[s].in_use = 0;
    rt_cancel_tab[s].fired = 0;
    rt_cancel_tab[s].next_free = rt_cancel_free_head;
    rt_cancel_free_head = s;
}

static inline int rt_cancel_is_fired(int64_t handle) {
    int s;
    if (handle == 0) return 0;
    s = rt_cancel_lookup(handle);
    if (s <= 0) return 0;
    return rt_cancel_tab[s].fired ? 1 : 0;
}

static inline void rt_cancel_tab_release(void) {
    rt_cancel_slot* tab = rt_cancel_tab;
    if (tab == NULL) return;
    rt_cancel_tab = NULL;
    rt_cancel_cap = 0;
    rt_cancel_n = 0;
    rt_cancel_free_head = -1;
    rt_free_block(tab);
}

static inline int64_t rt_ctx_scope_enter(int64_t cand_dl_ns, int64_t child_cancel) {
    rt_task* t = rt_tasks[rt_cur];
    uint64_t top_dl = rt_ctx_top_deadline_ns(rt_cur);
    uint64_t cand = cand_dl_ns > 0 ? (uint64_t)cand_dl_ns : 0;
    uint64_t eff_dl = rt_ctx_min_nonzero(top_dl, cand);
    int64_t ser = ++rt_ctx_serial_ctr;
    rt_ctx_frame* dst;
    if (t->ctx_depth < 8) {
        dst = &t->ctx_inl[t->ctx_depth++];
    } else {
        int spill_idx = t->ctx_depth - 8;
        if (spill_idx >= t->ctx_cap) {
            int nc = t->ctx_cap ? t->ctx_cap * 2 : 8;
            rt_ctx_frame* ns = (rt_ctx_frame*)rt_alloc(sizeof(rt_ctx_frame) * (size_t)nc);
            if (t->ctx_stk != NULL) {
                memcpy(ns, t->ctx_stk, sizeof(rt_ctx_frame) * (size_t)t->ctx_cap);
                rt_free_block(t->ctx_stk);
            }
            t->ctx_stk = ns;
            t->ctx_cap = nc;
        }
        dst = &t->ctx_stk[spill_idx];
        t->ctx_depth++;
    }
    dst->deadline_ns = eff_dl;
    dst->cancel_handle = child_cancel;
    dst->serial = ser;
    return ser;
}

static inline void rt_ctx_scope_exit(int64_t serial, int64_t owned_cancel_handle) {
    rt_task* t = rt_tasks[rt_cur];
    if (serial > 0 && t != &rt_dead_task && t->ctx_depth > 0) {
        int i;
        for (i = t->ctx_depth - 1; i >= 0; i--) {
            if (rt_ctx_frame_at(t, i)->serial == serial) {
                int j;
                for (j = i; j < t->ctx_depth - 1; j++) {
                    *rt_ctx_frame_at(t, j) = *rt_ctx_frame_at(t, j + 1);
                }
                t->ctx_depth--;
                break;
            }
        }
    }
    if (owned_cancel_handle > 0) {
        rt_cancel_fire(owned_cancel_handle);
        rt_cancel_release(owned_cancel_handle);
    }
}

static inline int rt_ctx_was_canceled(void) {
    rt_task* t = rt_tasks[rt_cur];
    int w = t->cancel_woke || t->ctx_cancel_latched;
    t->cancel_woke = 0;
    t->ctx_cancel_latched = 0;
    return w;
}

#define RT_ROTL64(x, b) (((x) << (b)) | ((x) >> (64 - (b))))
#define RT_SIPROUND() do { \
    v0 += v1; v1 = RT_ROTL64(v1, 13); v1 ^= v0; v0 = RT_ROTL64(v0, 32); \
    v2 += v3; v3 = RT_ROTL64(v3, 16); v3 ^= v2; \
    v0 += v3; v3 = RT_ROTL64(v3, 21); v3 ^= v0; \
    v2 += v1; v1 = RT_ROTL64(v1, 17); v1 ^= v2; v2 = RT_ROTL64(v2, 32); \
} while (0)

static inline int64_t rt_ctx_siphash(int64_t key0, int64_t key1, int64_t a, int64_t b) {
    uint64_t k0 = (uint64_t)key0, k1 = (uint64_t)key1;
    uint64_t v0 = UINT64_C(0x736f6d6570736575) ^ k0;
    uint64_t v1 = UINT64_C(0x646f72616e646f6d) ^ k1;
    uint64_t v2 = UINT64_C(0x6c7967656e657261) ^ k0;
    uint64_t v3 = UINT64_C(0x7465646279746573) ^ k1;
    uint64_t m0 = (uint64_t)a, m1 = (uint64_t)b;
    uint64_t bend = UINT64_C(16) << 56;
    v3 ^= m0; RT_SIPROUND(); RT_SIPROUND(); v0 ^= m0;
    v3 ^= m1; RT_SIPROUND(); RT_SIPROUND(); v0 ^= m1;
    v3 ^= bend; RT_SIPROUND(); RT_SIPROUND(); v0 ^= bend;
    v2 ^= 0xff;
    RT_SIPROUND(); RT_SIPROUND(); RT_SIPROUND(); RT_SIPROUND();
    return (int64_t)(v0 ^ v1 ^ v2 ^ v3);
}
#undef RT_SIPROUND
#undef RT_ROTL64

/* A message: "riverflow <number> " is the start of most of them. `id` is a slot of rt_tasks (a live record); the number is the
   riverflow's own (lane 134: the interpreter's task index, never reused). */
static inline void rt_rf(rt_buf* m, int id) {
    rt_b_str(m, "riverflow ");
    rt_b_int(m, rt_tasks[id]->num);
    rt_b_str(m, " ");
}

/* One trace line, numbered like interp.rs's log(). */
/* Where trace lines go (R-OUT-2): 3 quiet (the default: `print` writes its text as a plain stdout line, every other
   trace line is dropped), 1 stdout with the full trace (CAIMAN_TRACE=on), 2 stderr, 0 nowhere (`print` too). Set from
   CAIMAN_TRACE in rt_init_process. The step counter advances in every mode, so numbering does not depend on the sink. */
static int rt_trace_mode = 3;
/* A trace line is built only when this holds (D1: one predicted branch). */
static inline int rt_tracing(void) {
    return rt_trace_mode == 1 || rt_trace_mode == 2;
}
/* The text of a `print` is built when this holds: the full trace, or the plain default. */
static inline int rt_printing(void) {
    return rt_trace_mode != 0;
}
/* The step counter advances for a line that is not built, so numbering is the same in every mode. */
static inline void rt_untraced(void) {
    rt_step++;
}
static inline void rt_logbuf(rt_buf* m) {
    FILE* sink;
    rt_step++;
    if (rt_trace_mode == 0 || rt_trace_mode == 3) { rt_buf_free(m); return; }
    sink = rt_trace_mode == 2 ? stderr : stdout;
    fprintf(sink, "step %llu: ", (unsigned long long)rt_step);
    if (m->n > 0) fwrite(m->p, 1, m->n, sink);
    putc('\n', sink);
    rt_buf_free(m);
}
/* A bare line on stdout (R-OUT-1): the broker's READY line. */
static inline void rt_raw_line(rt_bytes s) {
    if (s.n > 0) fwrite(s.p, 1, (size_t)s.n, stdout);
    putchar('\n');
}

/* One plain line on fd 2 (R-OUT-4, lane 076): the text in rt_sb and a newline, written at once, whatever CAIMAN_TRACE says. It is
   not a trace step (rt_step does not move). With CAIMAN_TRACE=stderr it keeps program order with the trace lines, which are also
   written at once on stderr. */
static inline void rt_eprint_text(void) {
    rt_b_str(&rt_sb, "\n");
    fwrite(rt_sb.p, 1, (size_t)rt_sb.n, stderr);
}

static inline void rt_trace_text(const char* verb) {
    rt_buf m;
    if (rt_trace_mode == 3 && verb[0] == 'p') {          /* the default: `print` is a plain line */
        rt_step++;
        if (rt_sb.n > 0) fwrite(rt_sb.p, 1, rt_sb.n, stdout);
        putc('\n', stdout);
        return;
    }
    if (!rt_tracing()) { rt_untraced(); return; }
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, verb);
    rt_b_str(&m, ": ");
    rt_b_bytes(&m, rt_sb.p, rt_sb.n);
    rt_logbuf(&m);
}

static inline void rt_begin_unwind(void);
__attribute__((noinline, cold)) static void rt_pclean_drain(rt_task* t);

static inline void rt_fail_b(rt_buf* msg) {
    int me = rt_cur;
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    rt_b_str(&m, "fails: ");
    rt_b_bytes(&m, msg->p, msg->n);
    rt_logbuf(&m);
    /* The main program is riverflow 0: its stop is named by the function only (layer 0 to 3 text has no riverflow). */
    if (me == 0) fprintf(stderr, "error: runtime error in `%s`: %.*s\n", rt_tasks[me]->name, (int)msg->n, msg->p == NULL ? "" : msg->p);
    else fprintf(stderr, "error: runtime error in riverflow %lld (`%s`): %.*s\n", (long long)rt_tasks[me]->num, rt_tasks[me]->name,
            (int)msg->n, msg->p == NULL ? "" : msg->p);
    /* Lane 284 (F1, F3): a failure in main ends the program with status 1; so does one outside a riverflow's own step (the
       scheduler's, where the running riverflow is not ready) and an internal error (rt_fail_fatal). Any other ends only its
       riverflow: it jumps back to the scheduler (rt_fail_jb, rt_main), skipping the plain C frames in between (F7: a Bytes one
       of them holds is not freed). An on_unwind that fails is abandoned like one past its deadline (F4): its frames go, the
       next one starts. */
    if (me == 0 || rt_fail_fatal || !rt_fail_armed || rt_tasks[me]->status != ST_READY) rt_exit(1);
    rt_buf_free(msg);
    if (rt_tasks[me]->unwinding) {
        rt_task* t = rt_tasks[me];
        int i, nf = t->nframes;
        t->nframes = 0;
        t->has_budget = 0;
        __asm__ volatile("" ::: "memory");
        if (t->pclean != NULL) rt_pclean_drain(t);
        for (i = 0; i < nf; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
        longjmp(rt_abandon_jb, 1);
    }
    /* Snapshot resource slots into rt_uwq and unwind plain/wrapped C stack frames BEFORE longjmp destroys them (B-2298). */
    rt_tasks[me]->failed = 1;
    rt_begin_unwind();
    longjmp(rt_fail_jb, 1);
}

static inline void rt_fail_s(const char* s) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, s);
    rt_fail_b(&m);
}

/* to_int: truncate toward zero; NaN and values outside Int stop the program. */
static inline int64_t rt_f_to_int(double x) {
    if (!(x >= -9223372036854775808.0 && x < 9223372036854775808.0)) rt_fail_s("float out of range for Int");
    return (int64_t)x;
}
/* Bytes buffers (R-BYT-1 to R-BYT-4, R-BYT-10): a pointer p and a filled length n (len). The capacity is the
   block's header word (rt_blk.cap). Every access is checked first; the data is an rt_blk block (freed at its
   owner's end, or at exit). The limit is the same as interp.rs BYTES_MAX (2^28, DECISIONS.md 27.3). A read needs
   off + w <= len. A write needs off <= len and off + w <= cap, and then len = max(len, off + w). A mutating
   builtin takes the caller's slot (rt_bytes*), so the length it changes is the caller's. */
#define RT_BYTES_MAX ((int64_t)268435456)
static inline int64_t rt_bytes_cap(rt_bytes b) {
    return b.p == NULL ? 0 : ((rt_blk*)b.p - 1)->cap;
}
#ifdef RT_ARENA_GUARD
/* The failure path is out of line and cold, so the check is a load and a compare at each access (at -O0 a call is not free). */
__attribute__((noinline, cold, noreturn)) static void rt_bytes_arena_fail(void) {
    rt_fail_s("arena used after its block ended");
    __builtin_unreachable();
}
/* Checks the arena field of the header in front of b.p (a non-NULL buffer). A slice is an interior pointer, so the header
   is read by its byte address (__builtin_memcpy: no alignment is assumed, which UBSan checks for a cast to rt_blk*). The
   bytes read are of the same allocation, or of the header itself: a slice never reads past its block. */
#define RT_BYTES_ARENA_CHK(b) do { \
    if ((b).p != NULL) { \
        void* rt_ar_; \
        __builtin_memcpy(&rt_ar_, (char*)(b).p - (sizeof(rt_blk) - offsetof(rt_blk, arena)), sizeof rt_ar_); \
        if (rt_ar_ == RT_ARENA_DEAD) rt_bytes_arena_fail(); \
    } \
} while (0)
#endif
static inline void rt_bytes_chk(rt_bytes b, int64_t off, int64_t n) {
    if (off < 0 || n < 0 || off > b.n || n > b.n - off) rt_fail_s("bytes index out of range");
#ifdef RT_ARENA_GUARD
    /* A slice is an interior pointer, so its header read is of unrelated bytes; a slice matches RT_ARENA_DEAD only by
       chance, since the sentinel is the address of a static object. A buffer used after its arena ended is caught. */
    RT_BYTES_ARENA_CHK(b);
#endif
}
/* slice(b, off, n) (R-SLC-1): a view of [off, off+n) of b, checked once; reads check against its own n. */
static inline rt_bytes rt_slice_chk(rt_bytes b, int64_t off, int64_t n) {
    rt_bytes_chk(b, off, n);
    rt_bytes s;
    s.p = b.p == NULL ? NULL : b.p + off;
    s.n = n;
    return s;
}
/* A write of w bytes at off: off <= len and off + w <= cap. Checked before any byte moves; no length changes. */
static inline void rt_bytes_wchk(rt_bytes b, int64_t off, int64_t w) {
    if (off < 0 || w < 0 || off > b.n || w > rt_bytes_cap(b) - off) rt_fail_s("bytes index out of range");
#ifdef RT_ARENA_GUARD
    /* The same check as rt_bytes_chk (a slice is an interior pointer: see there). */
    RT_BYTES_ARENA_CHK(b);
#endif
}
/* After a checked write of w bytes at off: the filled length covers the bytes written. */
static inline void rt_bytes_wext(rt_bytes* b, int64_t off, int64_t w) {
    if (off + w > b->n) b->n = off + w;
}
/* A Bytes buffer of n bytes, all of them filled (len = cap = n) and zeroed (R-BYT-10); always a block (an arena adopts it). */
static inline rt_bytes rt_bytes_new_blk(int64_t n) {
    rt_bytes b;
    if (n < 0 || n > RT_BYTES_MAX || (size_t)n > SIZE_MAX - sizeof(rt_blk)) {
        rt_fail_s("bytes size out of range");
    }
    /* A failed allocation is a run-time error (DECISIONS.md 27.3), not the out-of-memory exit of rt_alloc. */
    rt_blk* blk = rt_blk_get((size_t)n, 1);
    if (blk == NULL) {
        rt_fail_s("bytes allocation failed");
    }
    rt_stat_alloc((size_t)n, 1, 1, RT_SITE_BYTES);
    rt_link_blk(blk);
    blk->cap = n;
    b.p = (uint8_t*)(blk + 1);
    b.n = n;
    return b;
}
/* Demand-zeroed Bytes buffer of n bytes (`calloc`-backed via `rt_blk_get((size_t)n, 1)` without redundant user-space `memset` on fresh OS pages). */
static inline rt_bytes rt_bytes_new_zeroed(int64_t n) {
    if (n == 0) {
        rt_bytes b;
        b.p = NULL;
        b.n = 0;
        return b;
    }
    return rt_bytes_new_blk(n);
}
/* bytes_new(n): n zeroed bytes. No bytes, no block (lane 029): an empty buffer is {NULL, 0} like an empty slice (cap 0;
   a push grows it; freeing it is a no-op). */
static inline rt_bytes rt_bytes_new(int64_t n) {
    return rt_bytes_new_zeroed(n);
}
/* bytes_with_cap(n) (R-BYT-10): an empty buffer (len 0) of capacity n. The data is not zeroed: no byte past len is
   ever read, and each is written before len covers it. Capacity 0 is the empty buffer {NULL, 0} of bytes_new(0): no
   block (lane 213, B-535). */
static inline rt_bytes rt_bytes_with_cap(int64_t n) {
    rt_bytes b;
    if (n < 0 || n > RT_BYTES_MAX || (size_t)n > SIZE_MAX - sizeof(rt_blk)) rt_fail_s("bytes size out of range");
    if (n == 0) {
        b.p = NULL;
        b.n = 0;
        return b;
    }
    rt_blk* blk = rt_blk_get((size_t)n, 0);
    if (blk == NULL) rt_fail_s("bytes allocation failed");
    rt_stat_alloc((size_t)n, 1, 0, RT_SITE_BYTESCAP);
    rt_link_blk(blk);
    blk->cap = n;
    b.p = (uint8_t*)(blk + 1);
    b.n = 0;
    return b;
}
/* bytes_clear (R-BYT-10): the filled length becomes 0; the capacity and the data stay. */
static inline void rt_bytes_clear(rt_bytes* b) {
    b->n = 0;
}
/* bytes_truncate: the filled length becomes n (0 <= n <= len, else the Bytes range failure); capacity and data stay. */
static inline void rt_bytes_truncate(rt_bytes* b, int64_t n) {
    if (n < 0 || n > b->n) rt_fail_s("bytes index out of range");
    b->n = n;
}
/* The growth copy counts in bytes_copied (lane 213, B-038). The count sits in its own cold function: inline in rt_bytes_grow it made the
   function larger and gcc 16 -O2 compiled the push loop of the callers differently (train T23: vi_range +5.2 percent, ch_recv_vec +3.2
   percent instructions, though the buffers there never grow). noinline on a static inline function: -Wattributes is off, as in rt_alloc.h. */
#pragma GCC diagnostic ignored "-Wattributes"
static inline __attribute__((noinline, cold)) void rt_bytes_grow_count(uint64_t n) {
    rt_stat_copy_user(n);
}
/* The growth of a big buffer (lane 488, ruling 118.16 P2, DECISIONS 118.23): a buffer whose capacity is RT_BYTES_INPLACE_MIN or more,
   in a plain malloc block (cls 0; an arena buffer was refused before), is resized with realloc. The old block is counted freed
   first, with every hook of rt_free_block in its order, and the new capacity is counted allocated after, with every hook of a new
   block, so the live-bytes counter never holds the old and the new block together: its peak is the new capacity (the system may
   move or extend the pages instead of copying them). Every other counter is that of the copy path, and the length is counted as
   copied (a logical copy, lane 213, B-038). If realloc fails, the old block is still valid: it is counted and linked again (the
   free half undone) and the growth fails as the copy path does. Out of line and cold, so the callers' push loops keep their shape
   (train T23). 1 MiB is a judgement, not a measured optimum: below it the copy path's transient is at most 1.5 MiB, and a pooled
   block (64 KiB at most) keeps its class. */
#define RT_BYTES_INPLACE_MIN ((int64_t)1048576)
static inline __attribute__((noinline, cold)) void rt_bytes_grow_big(rt_bytes* b, int64_t nc) {
    rt_blk* old = (rt_blk*)b->p - 1;
    size_t osz = old->size;
    rt_blk* nb;
    rt_unlink_blk(old);
    rt_stat_free(osz);
    nb = (rt_blk*)realloc((void*)old, sizeof(rt_blk) + (size_t)nc);
    if (nb == NULL) {
        /* The free half undone on the block realloc left as it was: the counts of rt_stat_free taken back, then linked again. */
        rt_st_frees--;
        rt_st_live++;
        rt_st_live_bytes += osz;
        rt_link_blk(old);
        rt_fail_s("bytes allocation failed");
        return;
    }
    nb->size = (size_t)nc;
    nb->cap = nc;
    rt_stat_alloc((size_t)nc, 0, 0, RT_SITE_GROW);
    if (b->n > 0) rt_bytes_grow_count((uint64_t)b->n);
    rt_link_blk(nb);
    b->p = (uint8_t*)(nb + 1);
}
/* Growth (R-BYT-10): a buffer whose cap is below need moves to a block of cap' = min(2^28, max(2 cap, need)), and
   only [0, len) is copied. need above 2^28 fails before any allocation, and an arena buffer never grows (R-REG-6). */
/* A buffer of 1 MiB or more in a plain block grows in place (rt_bytes_grow_big, lane 488); a smaller or pooled one is copied.
   The growth is out of line and cold (train T46): with the lane 488 branch inlined, gcc stopped inlining the push loop of
   std.sync.ch_recv_vec and the bench row moved from 33.0k to 38.3k instructions (+16 percent, a ratchet regression); out of line
   it is 34.0k, inside the allowed 3 percent, and a growth runs once per doubling. */
static inline __attribute__((noinline, cold)) void rt_bytes_grow(rt_bytes* b, int64_t need) {
    rt_blk* old = b->p == NULL ? NULL : (rt_blk*)b->p - 1;
    int64_t nc;
    rt_blk* nb;
    if (need > RT_BYTES_MAX) rt_fail_s("bytes size out of range");
    if (old != NULL && old->arena != NULL) rt_fail_s("bytes arena buffer cannot grow");
    nc = old == NULL ? 0 : old->cap * 2;
    if (nc < need) nc = need;
    if (nc > RT_BYTES_MAX) nc = RT_BYTES_MAX;
    if (old != NULL && old->cls == 0 && old->cap >= RT_BYTES_INPLACE_MIN) {
        rt_bytes_grow_big(b, nc);
        return;
    }
    nb = rt_blk_get((size_t)nc, 0);
    if (nb == NULL) rt_fail_s("bytes allocation failed");
    rt_stat_alloc((size_t)nc, 0, 0, RT_SITE_GROW);
    nb->cap = nc;
    if (__builtin_expect(b->n > 0, 0)) {
        memcpy(nb + 1, b->p, (size_t)b->n);
        rt_bytes_grow_count((uint64_t)b->n);
    }
    rt_link_blk(nb);
    if (old != NULL) rt_free_block(b->p);
    b->p = (uint8_t*)(nb + 1);
}
/* The first step of a push of w bytes: the offset they go at (the old len), with len raised past them and the
   buffer grown when cap is too small. Checked before anything moves. */
static inline int64_t rt_bytes_push_room(rt_bytes* b, int64_t w) {
    int64_t off = b->n;
    if (w < 0 || w > RT_BYTES_MAX - off) rt_fail_s("bytes size out of range");
    int64_t need = off + w;
    if (need > rt_bytes_cap(*b)) rt_bytes_grow(b, need);
    b->n = need;
    return off;
}
/* The owner's end of a Bytes buffer: unlink its block and free it. Only the binding that owns the buffer calls
   this. A move of the name empties it (p = NULL, cgen.rs expr_mv), so a moved name frees nothing. */
static inline void rt_bytes_free(rt_bytes b) {
    if (b.p == NULL) return;
    /* A buffer made in an arena is freed with the arena (rt_arena_free), not by its name. */
    if (((rt_blk*)b.p - 1)->arena != NULL) return;
    rt_free_block(b.p);
}
static inline rt_bytes rt_bytes_from_str(rt_str s) {
    rt_bytes b = rt_bytes_new((int64_t)s.n);
    if (s.n > 0) memcpy(b.p, s.p, s.n);
    rt_stat_copy_user((uint64_t)s.n);
    return b;
}
/* bytes_eq_str(b, s): the filled bytes of b equal the text of s. Compares in place, no allocation. */
static inline bool rt_bytes_eq_str(rt_bytes b, rt_str s) {
    return (size_t)b.n == s.n && (s.n == 0 || memcmp(b.p, s.p, s.n) == 0);
}
/* Whether the n bytes at p are well-formed UTF-8 (the text a Str holds; the interpreter's String). */
static inline bool rt_utf8_ok(const unsigned char* p, size_t n) {
    size_t i = 0;
    while (i < n) {
        unsigned char c = p[i];
        size_t k;
        uint32_t cp;
        if (c < 0x80) { i++; continue; }
        if (c >= 0xC2 && c <= 0xDF) { k = 1; cp = c & 0x1F; }
        else if (c >= 0xE0 && c <= 0xEF) { k = 2; cp = c & 0x0F; }
        else if (c >= 0xF0 && c <= 0xF4) { k = 3; cp = c & 0x07; }
        else return false;
        if (k >= n - i) return false;
        for (size_t j = 1; j <= k; j++) {
            if ((p[i + j] & 0xC0) != 0x80) return false;
            cp = (cp << 6) | (p[i + j] & 0x3F);
        }
        if (k == 2 && (cp < 0x800 || (cp >= 0xD800 && cp <= 0xDFFF))) return false;
        if (k == 3 && (cp < 0x10000 || cp > 0x10FFFF)) return false;
        i += k + 1;
    }
    return true;
}
/* str_from_bytes(b): copies the filled bytes into a new Str. Returns 0 and sets *out, or 1 when they are not text. */
static inline int rt_str_from_bytes(rt_bytes b, rt_str* out) {
    char* q;
    if (!rt_utf8_ok(b.p, (size_t)b.n)) return 1;
    *out = rt_str_new((size_t)b.n, &q);
    if (b.n > 0) memcpy(q, b.p, (size_t)b.n);
    rt_stat_copy_user((uint64_t)b.n);
    return 0;
}
/* path_from_bytes(b) (lane 074): copies the filled bytes into a new path Str. 0 with *out; 3 (Short) when b is empty; 2
   (Format) when the bytes are not UTF-8 or hold a 0 byte (a path cannot carry one). */
static inline int rt_path_from_bytes(rt_bytes b, rt_str* out) {
    char* q;
    if (b.n == 0) return 3;
    if (!rt_utf8_ok(b.p, (size_t)b.n) || memchr(b.p, 0, (size_t)b.n) != NULL) return 2;
    *out = rt_str_new((size_t)b.n, &q);
    memcpy(q, b.p, (size_t)b.n);
    rt_stat_copy_user((uint64_t)b.n);
    return 0;
}
static inline int64_t rt_bytes_len(rt_bytes b) {
    return b.n;
}
static inline uint8_t rt_bytes_get(rt_bytes b, int64_t i) {
    rt_bytes_chk(b, i, 1);
    return b.p[i];
}
static inline void rt_bytes_set(rt_bytes* b, int64_t i, uint8_t v) {
    rt_bytes_wchk(*b, i, 1);
    rt_bytes_wext(b, i, 1);
    b->p[i] = v;
}
static inline uint64_t rt_bytes_be_get(rt_bytes b, int64_t off, int w) {
    uint64_t u = 0;
    int k;
    rt_bytes_chk(b, off, w);
    for (k = 0; k < w; k++) u = (u << 8) | b.p[off + k];
    return u;
}
static inline void rt_bytes_be_put(rt_bytes* b, int64_t off, uint64_t u, int w) {
    int k;
    rt_bytes_wchk(*b, off, w);
    rt_bytes_wext(b, off, w);
    for (k = 0; k < w; k++) b->p[off + k] = (uint8_t)(u >> (8 * (w - 1 - k)));
}
static inline int16_t rt_bytes_get_i16(rt_bytes b, int64_t off) {
    return (int16_t)(uint16_t)rt_bytes_be_get(b, off, 2);
}
static inline int32_t rt_bytes_get_i32(rt_bytes b, int64_t off) {
    return (int32_t)(uint32_t)rt_bytes_be_get(b, off, 4);
}
static inline int64_t rt_bytes_get_i64(rt_bytes b, int64_t off) {
    return (int64_t)rt_bytes_be_get(b, off, 8);
}
static inline void rt_bytes_put_i16(rt_bytes* b, int64_t off, int16_t v) {
    rt_bytes_be_put(b, off, (uint64_t)(uint16_t)v, 2);
}
static inline void rt_bytes_put_i32(rt_bytes* b, int64_t off, int32_t v) {
    rt_bytes_be_put(b, off, (uint64_t)(uint32_t)v, 4);
}
static inline void rt_bytes_put_i64(rt_bytes* b, int64_t off, int64_t v) {
    rt_bytes_be_put(b, off, (uint64_t)v, 8);
}
/* Big-endian access of any width 1..8 (R-BYT-7). The width is checked before the offset. */
static inline int64_t rt_bytes_get_be(rt_bytes b, int64_t off, int64_t w) {
    if (w < 1 || w > 8) rt_fail_s("bytes width out of range");
    return (int64_t)rt_bytes_be_get(b, off, (int)w);
}
static inline void rt_bytes_put_be(rt_bytes* b, int64_t off, int64_t w, int64_t v) {
    if (w < 1 || w > 8) rt_fail_s("bytes width out of range");
    rt_bytes_be_put(b, off, (uint64_t)v, (int)w);
}
/* bytes_put_text_int (R-BYT-9): the decimal digits of n at off; returns the offset after them. Checked like R-BYT-4. */
static inline int64_t rt_bytes_put_text_int(rt_bytes* b, int64_t off, int64_t n) {
    char buf[24];
    int len = snprintf(buf, sizeof buf, "%lld", (long long)n);
    rt_bytes_wchk(*b, off, (int64_t)len);
    rt_bytes_wext(b, off, (int64_t)len);
    memcpy(b->p + off, buf, (size_t)len);
    return off + (int64_t)len;
}
static inline void rt_bytes_copy(rt_bytes* d, int64_t doff, rt_bytes s, int64_t soff, int64_t n) {
    rt_bytes_chk(s, soff, n);
    rt_bytes_wchk(*d, doff, n);
    rt_bytes_wext(d, doff, n);
    if (n > 0) memmove(d->p + doff, s.p + soff, (size_t)n);
    rt_stat_copy_user((uint64_t)n);
}
static inline bool rt_bytes_eq(rt_bytes a, int64_t ao, rt_bytes b, int64_t bo, int64_t n) {
    rt_bytes_chk(a, ao, n);
    rt_bytes_chk(b, bo, n);
    return n == 0 || memcmp(a.p + ao, b.p + bo, (size_t)n) == 0;
}
static inline uint64_t rt_ch64_rotl(uint64_t x, int r) {
    return (x << r) | (x >> (64 - r));
}
static inline int64_t rt_hash64_raw(const uint8_t* p, int64_t n) {
    const uint64_t K0 = UINT64_C(0x9E3779B97F4A7C15);
    const uint64_t K1 = UINT64_C(0xC2B2AE3D27D4EB4F);
    const uint64_t K2 = UINT64_C(0x165667B19E3779F9);
    uint64_t h = K2 ^ ((uint64_t)n * K0);
    int64_t i = 0;
    for (; n - i >= 8; i += 8) {
        const uint8_t* q = p + i;
        uint64_t w = ((uint64_t)q[0] << 56) | ((uint64_t)q[1] << 48) | ((uint64_t)q[2] << 40) | ((uint64_t)q[3] << 32)
                   | ((uint64_t)q[4] << 24) | ((uint64_t)q[5] << 16) | ((uint64_t)q[6] << 8) | (uint64_t)q[7];
        h = rt_ch64_rotl(h ^ (w * K1), 31) * K0;
    }
    if (i < n) {
        uint64_t t = 0;
        for (int64_t k = i; k < n; k++) {
            t = (t << 8) | p[k];
        }
        h = rt_ch64_rotl(h ^ (t * K2), 27) * K0;
    }
    h ^= h >> 33;
    h *= UINT64_C(0xFF51AFD7ED558CCD);
    h ^= h >> 33;
    h *= UINT64_C(0xC4CEB9FE1A85EC53);
    h ^= h >> 33;
    return (int64_t)h;
}
static inline int64_t rt_bytes_hash64(rt_bytes b, int64_t off, int64_t n) {
    rt_bytes_chk(b, off, n);
    return rt_hash64_raw(n == 0 ? (const uint8_t*)"" : b.p + off, n);
}
static inline int64_t rt_str_hash64(rt_str s) {
    return rt_hash64_raw(s.n == 0 ? (const uint8_t*)"" : (const uint8_t*)s.p, (int64_t)s.n);
}
/* bytes_push_be(b, w, v) and bytes_push_copy(b, src, soff, n) (R-BYT-10): appended at the filled length. */
static inline void rt_bytes_push_be(rt_bytes* b, int64_t w, int64_t v) {
    int k;
    int64_t off;
    if (w < 1 || w > 8) rt_fail_s("bytes width out of range");
    off = rt_bytes_push_room(b, w);
    /* rt_bytes_push_room leaves b->p non-NULL and b->n = off + w <= cap (it grows, or fails, first). Said to the compiler: after a
       grow gcc -O2 cannot see the size of the new block and printed -Wstringop-overflow (B-1065); the cap alone made it print
       -Warray-bounds in runtime/tests/test_bytes.c. The guard emits no code. */
    if (b->p == NULL || off + w > rt_bytes_cap(*b)) __builtin_unreachable();
    for (k = 0; k < w; k++) b->p[off + k] = (uint8_t)((uint64_t)v >> (8 * (w - 1 - k)));
}
static inline void rt_bytes_push_copy(rt_bytes* b, rt_bytes s, int64_t soff, int64_t n) {
    int64_t off;
    rt_bytes_chk(s, soff, n);
    off = rt_bytes_push_room(b, n);
    if (n > 0) memcpy(b->p + off, s.p + soff, (size_t)n);
    rt_stat_copy_user((uint64_t)n);
}
/* Vec stage A (lane 121): a full Vec's buffer doubles (4 at first). The old buffer is freed; NULL data is an empty Vec. */
static inline void* rt_vec_grow(void* data, int64_t len, int64_t* cap, size_t esz) {
    int64_t nc = *cap > 0 ? *cap * 2 : 4;
    void* nd = rt_alloc((size_t)nc * esz);
    if (len > 0) memcpy(nd, data, (size_t)len * esz);
    if (data != NULL) rt_free_block(data);
    *cap = nc;
    return nd;
}
/* E1410: the message is the interpreter's (interp.rs vec_index), with the container's name. Never returns. */
static inline __attribute__((cold, noreturn)) void rt_vec_oob(const char* name, int64_t len, int64_t i) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "index out of range: `");
    rt_b_str(&m, name);
    rt_b_str(&m, "` has ");
    rt_b_int(&m, len);
    rt_b_str(&m, " element(s), index ");
    rt_b_int(&m, i);
    rt_fail_b(&m);
    __builtin_unreachable();
}
/* E1410 for `vec_swap`: both indexes are named (interp.rs vec_mutate). Never returns. */
static inline __attribute__((cold, noreturn)) void rt_vec_swap_oob(int64_t len, int64_t i, int64_t j) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "index out of range: `vec_swap` on a Vec of ");
    rt_b_int(&m, len);
    rt_b_str(&m, " element(s), indexes ");
    rt_b_int(&m, i);
    rt_b_str(&m, " and ");
    rt_b_int(&m, j);
    rt_fail_b(&m);
    __builtin_unreachable();
}
/* Arenas (R-REG-1, R-REG-6). An arena is a byte budget and the Bytes buffers made in it. Its struct values are copies
   that hold no memory; each is charged its size from layout.rs. rt_arena_free frees the buffers in one step at the
   block's exit. The charge rounds up to 8 and fails with the message the interpreter gives. */
/* Lane 887 / B-2184: a drop stored inline in the block header (`rt_blk.has_drop` / `rt_blk.drop`) so registering a drop
   makes zero extra allocations and `rt_arena_free` runs every drop before releasing any block. */
typedef struct rt_arena_slab {
    struct rt_arena_slab* next;
    size_t used;
    size_t cap;
    uint64_t _align_pad;
} rt_arena_slab;
#ifdef RT_ARENA_GUARD
/* dead is set when the block ends: the handle is then a dead arena (ARENA_SOUNDNESS_DESIGN.md section 4). */
typedef struct rt_arena { int budgeted; uint64_t budget; uint64_t used; rt_blk* blocks; int dead; rt_arena_slab* slabs; uint32_t inline_off; uint8_t inline_buf[4096]; } rt_arena;
#else
typedef struct rt_arena { int budgeted; uint64_t budget; uint64_t used; rt_blk* blocks; rt_arena_slab* slabs; uint32_t inline_off; uint8_t inline_buf[4096]; } rt_arena;
#endif
#ifdef RT_ARENA_GUARD
/* The guard's quarantine: a freed arena buffer, or a dead arena object, waits here for up to RT_ARENA_QUAR frees,
   so a use after its block ended finds the poisoned bytes and the dead marker. The oldest entry is released when the
   FIFO is full (rt_quar_evict), and at exit (rt_quar_drain). */
#define RT_ARENA_QUAR 4096
/* The quarantine is also bounded by bytes: the payload bytes of its buffers (rt_quar_bytes) stay within
   RT_ARENA_QUAR_BYTES, so 100 closed 16 MB arenas do not pile up. A buffer over the cap is not quarantined at all. */
#define RT_ARENA_QUAR_BYTES ((size_t)64 << 20)
typedef struct rt_quar_ent { rt_blk* b; int arena; size_t size; } rt_quar_ent;
static rt_quar_ent rt_quar[RT_ARENA_QUAR];
static unsigned rt_quar_head = 0;
static unsigned rt_quar_n = 0;
static size_t rt_quar_bytes = 0;
static inline void rt_quar_release(rt_quar_ent e) {
    if (e.arena) {
        rt_free_block((void*)(e.b + 1));        /* an arena object is still linked: rt_free_block unlinks it */
    } else {
#if RT_ASAN
        __asan_unpoison_memory_region((void*)(e.b + 1), e.b->size);
#endif
        rt_blk_release(e.b);
    }
}
static inline void rt_quar_evict(void) {
    rt_quar_ent e = rt_quar[rt_quar_head];
    rt_quar_head = (rt_quar_head + 1) % RT_ARENA_QUAR;
    rt_quar_n--;
    rt_quar_bytes -= e.size;
    rt_quar_release(e);
}
static inline void rt_quar_push(rt_blk* b, int arena) {
    unsigned i;
    size_t sz = (size_t)b->size;
    if (!arena && sz > RT_ARENA_QUAR_BYTES) {   /* too big to keep poisoned: release it now, as before the guard */
        rt_quar_ent e;
        e.b = b; e.arena = 0; e.size = sz;
        rt_quar_release(e);
        return;
    }
    while (rt_quar_n == RT_ARENA_QUAR || (rt_quar_n > 0 && rt_quar_bytes + sz > RT_ARENA_QUAR_BYTES)) rt_quar_evict();
    i = (rt_quar_head + rt_quar_n) % RT_ARENA_QUAR;
    rt_quar[i].b = b;
    rt_quar[i].arena = arena;
    rt_quar[i].size = sz;
    rt_quar_n++;
    rt_quar_bytes += sz;
}
/* A buffer of a closed arena: unlinked and counted by the caller. Its bytes are poisoned and its header marked dead. */
static inline void rt_arena_retire(rt_blk* b) {
    memset((void*)(b + 1), 0xDD, b->size);
#if RT_ASAN
    __asan_poison_memory_region((void*)(b + 1), b->size);
#endif
    b->arena = RT_ARENA_DEAD;
    rt_quar_push(b, 0);
}
/* At exit: the buffers are released now (the arena objects are still linked, rt_release_all frees them). */
static inline void rt_quar_drain(void) {
    while (rt_quar_n > 0) {
        rt_quar_ent e = rt_quar[rt_quar_head];
        rt_quar_head = (rt_quar_head + 1) % RT_ARENA_QUAR;
        rt_quar_n--;
        rt_quar_bytes -= e.size;
        if (!e.arena) rt_quar_release(e);
    }
}
#endif

static inline int64_t rt_arena_new(int budgeted, int64_t budget) {
    rt_arena* a = (rt_arena*)rt_alloc(sizeof(rt_arena));   /* a block of the runtime: freed at exit if not before */
    a->budgeted = budgeted;
    a->budget = budgeted ? (uint64_t)budget : 0;
    a->blocks = NULL;
    a->slabs = NULL;
    a->inline_off = 0;
#ifdef RT_ARENA_GUARD
    a->dead = 0;
#endif
    return (int64_t)(intptr_t)a;
}
static inline void rt_arena_charge(int64_t h, uint64_t raw) {
    rt_arena* a = (rt_arena*)(intptr_t)h;
    uint64_t size = (raw + 7) & ~(uint64_t)7;
#ifdef RT_ARENA_GUARD
    if (a->dead) rt_fail_s("arena used after its block ended");
#endif
    if (a->budgeted && size > a->budget - a->used) {
        char msg[320];
        snprintf(msg, sizeof msg, "arena budget exceeded (budget %llu bytes, used %llu, attempted %llu bytes)\nhelp: raise the budget to at least %llu bytes, or allocate less",
                 (unsigned long long)a->budget, (unsigned long long)a->used, (unsigned long long)size,
                 (unsigned long long)(a->used + size));
        rt_fail_s(msg);
    }
    a->used += size;
}
/* Bump-allocates n zeroed bytes aligned to align from the arena's 4 KiB inline buffer (0 OS malloc calls),
   linking an overflow slab only when the inline buffer is full or n > 4 KiB. Charges budget first. */
static inline void* rt_arena_alloc_raw(int64_t h, size_t n, size_t align) {
    rt_arena* a = (rt_arena*)(intptr_t)h;
    uintptr_t base, cur, aligned;
    size_t pad, slab_cap;
    rt_arena_slab* s;
    if (align == 0 || (align & (align - 1)) != 0) align = 16;
    if ((uint64_t)n > UINT64_MAX - 7) rt_fail_s("arena allocation failed");
    rt_arena_charge(h, (uint64_t)n);
    if (n == 0) return (void*)a->inline_buf;
    base = (uintptr_t)a->inline_buf;
    cur = base + (uintptr_t)a->inline_off;
    aligned = (cur + (uintptr_t)(align - 1)) & ~(uintptr_t)(align - 1);
    pad = (size_t)(aligned - cur);
    if (pad <= 4096 - (size_t)a->inline_off && n <= 4096 - (size_t)a->inline_off - pad) {
        a->inline_off = (uint32_t)((aligned - base) + n);
        memset((void*)aligned, 0, n);
        return (void*)aligned;
    }
    s = a->slabs;
    if (s != NULL) {
        uintptr_t sbase = (uintptr_t)(s + 1);
        uintptr_t scur = sbase + s->used;
        uintptr_t saligned = (scur + (uintptr_t)(align - 1)) & ~(uintptr_t)(align - 1);
        size_t spad = (size_t)(saligned - scur);
        if (spad <= s->cap - s->used && n <= s->cap - s->used - spad) {
            s->used = (size_t)(saligned - sbase) + n;
            memset((void*)saligned, 0, n);
            return (void*)saligned;
        }
    }
    slab_cap = n + (align > 16 ? align : 0);
    if (slab_cap < 4096) slab_cap = 4096;
    if (slab_cap > SIZE_MAX - sizeof(rt_arena_slab)) rt_fail_s("arena allocation failed");
    s = (rt_arena_slab*)malloc(sizeof(rt_arena_slab) + slab_cap);
    if (s == NULL) rt_fail_s("arena allocation failed");
    s->next = a->slabs;
    s->cap = slab_cap;
    a->slabs = s;
    {
        uintptr_t sbase = (uintptr_t)(s + 1);
        uintptr_t saligned = (sbase + (uintptr_t)(align - 1)) & ~(uintptr_t)(align - 1);
        s->used = (size_t)(saligned - sbase) + n;
        memset((void*)saligned, 0, n);
        return (void*)saligned;
    }
}
/* Grows an arena-backed Vec buffer by doubling capacity (4 initially) via rt_arena_alloc_raw. */
static inline void* rt_arena_vec_grow(int64_t h, void* data, int64_t len, int64_t* cap, size_t esz) {
    int64_t nc = *cap > 0 ? (*cap > INT64_MAX / 2 ? INT64_MAX : *cap * 2) : 4;
    size_t bytes;
    void* nd;
    if (nc <= 0 || esz == 0) {
        bytes = 0;
    } else {
        if ((uint64_t)nc > SIZE_MAX / esz) rt_fail_s("arena allocation failed");
        bytes = (size_t)nc * esz;
    }
    nd = rt_arena_alloc_raw(h, bytes, 16);
    if (len > 0 && data != NULL) memcpy(nd, data, (size_t)len * esz);
    *cap = nc;
    return nd;
}
static inline rt_bytes rt_bytes_new_in(int64_t h, int64_t n) {
    rt_arena* a = (rt_arena*)(intptr_t)h;
    rt_bytes b;
    rt_blk* blk;
#ifdef RT_ARENA_GUARD
    if (a->dead) rt_fail_s("arena used after its block ended");
#endif
    if (n < 0 || n > RT_BYTES_MAX) rt_fail_s("bytes size out of range");
    rt_arena_charge(h, 16 + (uint64_t)n);
    b = rt_bytes_new_blk(n);
    blk = (rt_blk*)b.p - 1;
    blk->arena = a;
    blk->anext = a->blocks;
    a->blocks = blk;
    return b;
}
/* Registers `fn(p)` directly in the block's `rt_blk` header with zero extra allocations (B-2184). The drops run first
   in `rt_arena_free` before any block is released, so a drop reads its box and sibling arena data still valid. */
static inline void rt_arena_on_free(rt_arena* a, void* p, void (*fn)(void*)) {
    rt_blk* b;
#ifdef RT_ARENA_GUARD
    if (a != NULL && a->dead) rt_fail_s("arena used after its block ended");
#endif
    if (a == NULL || p == NULL || fn == NULL) return;
    b = (rt_blk*)p - 1;
    if (b->arena == NULL) {
        b->arena = a;
        b->anext = a->blocks;
        a->blocks = b;
    }
    b->drop = fn;
    b->has_drop = 1;
}
static inline void rt_arena_free(int64_t h) {
    rt_arena* a = (rt_arena*)(intptr_t)h;
    rt_blk* b;
#ifdef RT_ARENA_GUARD
    if (a->dead) rt_fail_s("arena used after its block ended");
#endif
    b = a->blocks;
    while (b != NULL) {
        if (b->has_drop) {
            void (*fn)(void*) = b->drop;
            b->has_drop = 0;
            b->drop = NULL;
            fn((void*)(b + 1));
        }
        b = b->anext;
    }
    b = a->blocks;
    while (b != NULL) {
        rt_blk* n = b->anext;
        rt_unlink_blk(b);
        rt_stat_free(b->size);
#ifdef RT_ARENA_GUARD
        rt_arena_retire(b);
#else
        rt_blk_release(b);
#endif
        b = n;
    }
    {
        rt_arena_slab* s = a->slabs;
        a->slabs = NULL;
        while (s != NULL) {
            rt_arena_slab* sn = s->next;
            free(s);
            s = sn;
        }
    }
#ifdef RT_ARENA_GUARD
    a->dead = 1;
    rt_quar_push((rt_blk*)a - 1, 1);
#else
    rt_free_block(a);
#endif
}
/* CRC-32C (reflected 0x82F63B78). Two paths (DECISIONS 75.3): the hardware crc32 instruction (SSE4.2 on x86-64; the
   instruction and the CPU test are rt_os, runtime/os/cpu_x86.h), selected at startup when the CPU has it, and the table
   (slicing-by-8, lane 479: eight bytes a step with eight 256-entry tables, then one lookup per byte for the last 0 to 7 bytes;
   shorter inputs use the one-lookup loop alone). Both give the same value.
   CAIMAN_CRC=table forces the table path, so both can be checked on one machine (prototype/tests/crc_runtime.rs). */
/* The slicing tables (lane 479, DECISIONS 118.18): rt_crc_tab8[k][b] is the CRC state of the byte b followed by k zero bytes.
   Row 0 is the plain one-lookup table, so rt_crc_tab names it: the table path needs 8 KiB in all, 7 KiB more than before. The
   array is zero-initialised (bss, not in the file). Rows 1 to 7 are filled by rt_crc_setup, once, and only when the table
   path is selected: the hardware path and a program that never checksums do not build them. */
static uint32_t rt_crc_tab8[8][256];
#define rt_crc_tab (rt_crc_tab8[0])
static int rt_crc_ready = 0;
static int rt_crc_tab8_ready = 0;
static int rt_crc_mode = 0; /* 0 not selected yet, 1 table, 2 SSE4.2 */
/* noinline: with the row build inlined into rt_crc_select, gcc stopped inlining select into rt_crc32c_update and the generated
   code around the regex compiler moved by 1.45 percent (lane 479); out of line the code around the callers is as before. */
static inline __attribute__((noinline)) void rt_crc_setup(void) {
    uint32_t i, k, c;
    if (!rt_crc_ready) {
        for (i = 0; i < 256; i++) {
            c = i;
            for (k = 0; k < 8; k++) c = (c & 1u) ? (0x82F63B78u ^ (c >> 1)) : (c >> 1);
            rt_crc_tab[i] = c;
        }
        rt_crc_ready = 1;
    }
    if (rt_crc_mode == 1 && !rt_crc_tab8_ready) {
        for (k = 1; k < 8; k++) {
            for (i = 0; i < 256; i++) {
                c = rt_crc_tab8[k - 1][i];
                rt_crc_tab8[k][i] = (c >> 8) ^ rt_crc_tab[c & 0xFFu];
            }
        }
        rt_crc_tab8_ready = 1;
    }
}
#ifdef RT_OS_CRC32C_HW
/* Raw CRC state in and out (no inversion). One crc32q has a latency of 3 cycles and a throughput of 1, so a single
   chain runs at a third of the unit's speed. The long and short paths run three independent chains over three
   consecutive blocks (the data of one chain is the block before the next), then combine: the state after a block is
   moved over the zero bytes of the blocks that follow it with a table (the CRC is linear in its state), and the
   chains are xored together. Long blocks are 3 x 4096 bytes, short blocks 3 x 256; the rest is one chain, eight
   bytes per instruction. The loads are memcpy, so no alignment is assumed and no byte is read past p + n. */
#define RT_CRC_LONG 4096
#define RT_CRC_SHORT 256
static uint32_t rt_crc_zl[4][256];
static uint32_t rt_crc_zs[4][256];
static int rt_crc_hw_ready = 0;
static inline uint32_t rt_gf2_times(const uint32_t* mat, uint32_t vec) {
    uint32_t sum = 0;
    while (vec != 0) {
        if (vec & 1u) sum ^= *mat;
        vec >>= 1;
        mat++;
    }
    return sum;
}
static inline void rt_gf2_mul(uint32_t* out, const uint32_t* a, const uint32_t* b) {
    int n;
    for (n = 0; n < 32; n++) out[n] = rt_gf2_times(a, b[n]);
}
/* tab[j][v] = the state v << (8 j) after len zero bytes. */
static inline void rt_crc_zeros_tab(uint32_t tab[4][256], size_t len) {
    uint32_t base[32], res[32], tmp[32];
    uint32_t v;
    int n, j;
    base[0] = 0x82F63B78u;
    for (n = 1; n < 32; n++) base[n] = 1u << (n - 1);   /* one zero bit */
    for (n = 0; n < 3; n++) { rt_gf2_mul(tmp, base, base); memcpy(base, tmp, sizeof base); }   /* one zero byte */
    for (n = 0; n < 32; n++) res[n] = 1u << n;
    while (len != 0) {
        if (len & 1u) { rt_gf2_mul(tmp, base, res); memcpy(res, tmp, sizeof res); }
        rt_gf2_mul(tmp, base, base);
        memcpy(base, tmp, sizeof base);
        len >>= 1;
    }
    for (j = 0; j < 4; j++)
        for (v = 0; v < 256; v++) tab[j][v] = rt_gf2_times(res, v << (8 * j));
}
static inline uint32_t rt_crc_shift(uint32_t tab[4][256], uint32_t c) {
    return tab[0][c & 0xFFu] ^ tab[1][(c >> 8) & 0xFFu] ^ tab[2][(c >> 16) & 0xFFu] ^ tab[3][c >> 24];
}
static inline void rt_crc_hw_setup(void) {
    rt_crc_zeros_tab(rt_crc_zl, RT_CRC_LONG);
    rt_crc_zeros_tab(rt_crc_zs, RT_CRC_SHORT);
    rt_crc_hw_ready = 1;
}
RT_OS_CRC32C_TARGET
static inline uint32_t rt_crc_hw(const uint8_t* p, int64_t n, uint32_t crc) {
    uint64_t c = crc;
    while (n >= 3 * RT_CRC_LONG) {
        uint64_t c1 = 0, c2 = 0;
        const uint8_t* e = p + RT_CRC_LONG;
        do {
            uint64_t a, b, d;
            memcpy(&a, p, 8);
            memcpy(&b, p + RT_CRC_LONG, 8);
            memcpy(&d, p + 2 * RT_CRC_LONG, 8);
            c = rt_os_crc32c_u64(c, a);
            c1 = rt_os_crc32c_u64(c1, b);
            c2 = rt_os_crc32c_u64(c2, d);
            p += 8;
        } while (p < e);
        c = rt_crc_shift(rt_crc_zl, (uint32_t)c) ^ c1;
        c = rt_crc_shift(rt_crc_zl, (uint32_t)c) ^ c2;
        p += 2 * RT_CRC_LONG;
        n -= 3 * RT_CRC_LONG;
    }
    while (n >= 3 * RT_CRC_SHORT) {
        uint64_t c1 = 0, c2 = 0;
        const uint8_t* e = p + RT_CRC_SHORT;
        do {
            uint64_t a, b, d;
            memcpy(&a, p, 8);
            memcpy(&b, p + RT_CRC_SHORT, 8);
            memcpy(&d, p + 2 * RT_CRC_SHORT, 8);
            c = rt_os_crc32c_u64(c, a);
            c1 = rt_os_crc32c_u64(c1, b);
            c2 = rt_os_crc32c_u64(c2, d);
            p += 8;
        } while (p < e);
        c = rt_crc_shift(rt_crc_zs, (uint32_t)c) ^ c1;
        c = rt_crc_shift(rt_crc_zs, (uint32_t)c) ^ c2;
        p += 2 * RT_CRC_SHORT;
        n -= 3 * RT_CRC_SHORT;
    }
    while (n >= 8) {
        uint64_t v;
        memcpy(&v, p, 8);
        c = rt_os_crc32c_u64(c, v);
        p += 8;
        n -= 8;
    }
    while (n > 0) {
        c = rt_os_crc32c_u8((uint32_t)c, *p);
        p++;
        n--;
    }
    return (uint32_t)c;
}
#endif
static inline void rt_crc_select(void) {
    const char* m = getenv("CAIMAN_CRC");
    int force_table = m != NULL && strcmp(m, "table") == 0;
    rt_crc_mode = 1;
#ifdef RT_OS_CRC32C_HW
    if (!force_table && rt_os_cpu_has_crc32c()) {
        rt_crc_mode = 2;
        if (!rt_crc_hw_ready) rt_crc_hw_setup();
    }
#endif
    (void)force_table;
    if (!rt_crc_ready || (rt_crc_mode == 1 && !rt_crc_tab8_ready)) rt_crc_setup();
}
/* Continues a CRC-32C (lane 076): `crc` is a value rt_crc32c or this function returned (0 for the empty prefix). The state
   inside is the raw one, so the seed is inverted on the way in and the result on the way out. */
/* One step of the table path (lane 479): 8 bytes q[0..7] and the state c. The low four bytes are combined with c (read with
   shifts, not a cast, so the value does not depend on the host's byte order or alignment; gcc merges the four loads into one
   on a little-endian host), the high four are used as they are, and the state becomes
   tab8[7][lo byte 0] ^ tab8[6][lo byte 1] ^ tab8[5][lo byte 2] ^ tab8[4][lo byte 3] ^ tab8[3][q[4]] ^ tab8[2][q[5]] ^
   tab8[1][q[6]] ^ tab8[0][q[7]]. */
#define RT_CRC_STEP8(q, c) do { \
        uint32_t lo_ = ((uint32_t)(q)[0] | (uint32_t)(q)[1] << 8 | (uint32_t)(q)[2] << 16 | (uint32_t)(q)[3] << 24) ^ (c); \
        (c) = rt_crc_tab8[7][lo_ & 0xFFu] ^ rt_crc_tab8[6][(lo_ >> 8) & 0xFFu] ^ rt_crc_tab8[5][(lo_ >> 16) & 0xFFu] ^ \
              rt_crc_tab8[4][lo_ >> 24] ^ rt_crc_tab8[3][(q)[4]] ^ rt_crc_tab8[2][(q)[5]] ^ rt_crc_tab8[1][(q)[6]] ^ \
              rt_crc_tab8[0][(q)[7]]; \
    } while (0)
/* The loop below is unrolled four times by the compiler, not in the source: the source stays small, so the size gcc counts
   when it decides to inline rt_crc32c_update into its callers is the same as before the lane (a copy of four steps in the
   source moved the hardware-path fuzz_309 by -1.26 percent through other inlining decisions). */
#if defined(__clang__)
#define RT_CRC_UNROLL4 _Pragma("clang loop unroll_count(4)")
#elif defined(__GNUC__)
#define RT_CRC_UNROLL4 _Pragma("GCC unroll 4")
#else
#define RT_CRC_UNROLL4
#endif
static inline uint32_t rt_crc32c_update(uint32_t crc, rt_bytes b, int64_t off, int64_t n) {
    uint32_t c = ~crc;
    int64_t i = 0;
    rt_bytes_chk(b, off, n);
    if (rt_crc_mode == 0) rt_crc_select();
#ifdef RT_OS_CRC32C_HW
    if (rt_crc_mode == 2) return ~rt_crc_hw(b.p + off, n, c);
#endif
    if (n >= 8) {
        const uint8_t* q = b.p + off;
        const uint8_t* e = q + (n - (n & 7));   /* the end of the whole 8-byte groups */
        RT_CRC_UNROLL4
        while (q < e) {
            RT_CRC_STEP8(q, c);
            q += 8;
        }
        i = n - (n & 7);
    }
    for (; i < n; i++) c = rt_crc_tab[(c ^ b.p[off + i]) & 0xFFu] ^ (c >> 8);
    return ~c;
}
#undef RT_CRC_STEP8
#undef RT_CRC_UNROLL4
static inline uint32_t rt_crc32c(rt_bytes b, int64_t off, int64_t n) {
    return rt_crc32c_update(0, b, off, n);
}
/* A riverflow's record goes into a slot of rt_tasks: the oldest free slot if there is one (lane 134: a freed record's slot is
   reused, first in first out), else a new one at the end. Returns the slot. */
static inline int rt_add_task(rt_task* t) {
    int s;
    if (rt_tfh >= 0) {
        s = rt_tfh;
        rt_tfh = rt_tfree[s];
        if (rt_tfh < 0) rt_tft = -1;
        rt_tasks[s] = t;
        return s;
    }
    if (rt_ntasks == rt_captasks) {
        int nc = rt_captasks ? rt_captasks * 2 : 8;
        rt_task** np = (rt_task**)rt_alloc(sizeof(rt_task*) * (size_t)nc);
        int* nf = (int*)rt_alloc(sizeof(int) * (size_t)nc);
        rt_task** old_tasks = rt_tasks;
        int* old_tfree = rt_tfree;
        if (rt_ntasks > 0) {
            memcpy(np, rt_tasks, sizeof(rt_task*) * (size_t)rt_ntasks);
            memcpy(nf, rt_tfree, sizeof(int) * (size_t)rt_ntasks);
        }
        rt_tasks = np;
        rt_tfree = nf;
        rt_captasks = nc;
        __asm__ volatile("" ::: "memory");
        if (old_tasks != NULL) rt_free_block(old_tasks);
        if (old_tfree != NULL) rt_free_block(old_tfree);
    }
    s = rt_ntasks++;
    rt_tasks[s] = t;
    rt_tfree[s] = -1;
    return s;
}

/* A slot whose record was freed (rt_tasks[s] is rt_dead_task) joins the free list, at its tail. Never called with slot 0 (main). */
static inline void rt_free_slot(int s) {
    rt_tfree[s] = -1;
    if (rt_tft < 0) rt_tfh = s;
    else rt_tfree[rt_tft] = s;
    rt_tft = s;
}

/* The record a handle names (lane 134: the slot in the high half, the riverflow number in the low half), or
   rt_dead_task (done, not cancelled, nothing owned) when the handle is stale: its slot was freed, or now holds a
   later riverflow. Slot 0 is main, which no handle names; a moved-from or never-assigned handle place holds 0.
   Lane 916 (B-2206): the compare is of the low 32 bits of the number only, so a stale handle equals a later riverflow's
   handle after 2^32 spawns in its slot. That window stays: a joined named handle place is zeroed after the copy
   (`<place> = 0;`), and the 32-bit compare is a second line of defence only, for copies in `handle_shared` functions and
   the MIR emitter's stale detach; it is exact below 2^32 riverflows. */
static inline rt_task* rt_th(int64_t h) {
    int64_t s = h >> 32;
    rt_task* t;
    if (s <= 0 || s >= rt_ntasks) return &rt_dead_task;
    t = rt_tasks[s];
    return (uint32_t)t->num == (uint32_t)h ? t : &rt_dead_task;
}

/* The handle of the riverflow in slot s (live): the slot in the high half, its number in the low half. */
static inline int64_t rt_handle(int s) {
    return ((int64_t)s << 32) | (uint32_t)rt_tasks[s]->num;
}

/* The number a handle prints as `<riverflow N>`: its riverflow's number while the record lives, else the low half of the
   handle (exact below 2^32 riverflows). */
static inline int64_t rt_hnum(int64_t h) {
    rt_task* t = rt_th(h);
    return t != &rt_dead_task ? t->num : (int64_t)(uint32_t)h;
}

static inline void rt_push_frame(rt_task* t, rt_fhdr* f) {
    if (t->nframes == t->capframes) {
        int nc = t->capframes ? t->capframes * 2 : 4;
        rt_fhdr** nf = (rt_fhdr**)rt_alloc(sizeof(rt_fhdr*) * (size_t)nc);
        rt_fhdr** old_frames = t->frames;
        if (t->nframes > 0) memcpy(nf, t->frames, sizeof(rt_fhdr*) * (size_t)t->nframes);
        t->frames = nf;
        t->capframes = nc;
        __asm__ volatile("" ::: "memory");
        if (old_frames != NULL) rt_free_block(old_frames);
    }
    t->frames[t->nframes++] = f;
}

static inline void rt_push_child(rt_fhdr* c) {
    rt_st_frames_call++;
    rt_push_frame(rt_tasks[rt_cur], c);
}

static inline int rt_forced(int i) {
    rt_task* t = rt_tasks[i];
    return t->cancelled && !t->unwinding && t->status != ST_DONE;
}

/* The number a channel prints as (lane 134): its creation number, from the record while it lives and from its tombstone
   after it was freed. The slot (`ci`, what the code passes around) is reused, the number is not. */
static inline int64_t rt_cnum(int ci) {
    return rt_chans[ci] == &rt_dead_chan ? rt_dead_tab[ci].num : rt_chans[ci]->num;
}

static inline int rt_has_room(int c) {
    return (int64_t)rt_chans[c]->count < rt_chans[c]->cap;
}

/* Lane 077 (DECISIONS 103.76 AD1): the seeded schedule of the interpreter (interp.rs `Rng`, `draw_skew`, `front_visible`), ported draw
   for draw. splitmix64: the state advances by 0x9E3779B97F4A7C15 and is mixed; `below(n)` is the output modulo n. */
static inline uint64_t rt_sim_next(void) {
    uint64_t z;
    rt_sim_rng += 0x9E3779B97F4A7C15ull;
    z = rt_sim_rng;
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

static inline uint64_t rt_sim_below(uint64_t n) {
    return rt_sim_next() % n;
}

/* The riverflow `num` has just been made: it gets its clock skew, a draw of 0 to 6 minus 3 (interp.rs `draw_skew`, max_skew 3). The table
   is indexed by riverflow number; plain malloc, so the allocation statistics do not move. */
static inline __attribute__((noinline, cold)) void rt_sim_skew_draw(int64_t num) {
    int64_t k = (int64_t)rt_sim_below(7) - 3;
    int64_t i;
    if (num >= rt_sim_capskew) {
        int64_t nc = rt_sim_capskew ? rt_sim_capskew * 2 : 64;
        int64_t* ns;
        while (nc <= num) nc *= 2;
        ns = (int64_t*)realloc(rt_sim_skew, sizeof(int64_t) * (size_t)nc);
        if (ns == NULL) rt_fail_s("out of memory");
        rt_sim_skew = ns;
        rt_sim_capskew = nc;
    }
    for (i = rt_sim_nskew; i < num; i++) rt_sim_skew[i] = 0;
    rt_sim_skew[num] = k;
    if (num >= rt_sim_nskew) rt_sim_nskew = num + 1;
}

/* A decimal u64, as the interpreter's --seed takes it (Rust `u64::from_str`: digits, one leading + allowed, no spaces, no overflow). */
static inline int rt_sim_parse_seed(const char* s, uint64_t* out) {
    uint64_t v = 0;
    if (*s == '+') s++;
    if (*s == 0) return 0;
    for (; *s != 0; s++) {
        uint64_t d;
        if (*s < '0' || *s > '9') return 0;
        d = (uint64_t)(*s - '0');
        if (v > (UINT64_MAX - d) / 10) return 0;
        v = v * 10 + d;
    }
    *out = v;
    return 1;
}

/* Start of a virtual clock (interp.rs `virtual_clock_start`): a hash of the seed, no draw from the run's generator. */
static inline int64_t rt_sim_clock_start(uint64_t seed, int wall) {
    uint64_t z = seed + (wall ? 0x9E3779B97F4A7C15ull : 0xD1B54A32D192ED03ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    z ^= z >> 31;
    return wall ? (int64_t)(1700000000000ull + z % 300000000000ull) : (int64_t)(z % 1000000000ull);
}

/* Starts the seeded run: the generator at the seed, tick 0, the two clock starts, and the clock skew of main (the first draw, before
   its first line). Called once from rt_init_process. */
static inline void rt_sim_init(uint64_t seed) {
    int i;
    rt_seeded = 1;
    /* A channel made before the seed was set follows the run (a program seeds in rt_init_process, before main makes any channel; only a
       unit test makes one first). Each carries its own `seeded` byte for the push and the receive (rt_task.h). */
    for (i = 0; i < rt_nchans; i++)
        if (rt_chans[i] != &rt_dead_chan) rt_chans[i]->seeded = 1;
    rt_sim_rng = seed;
    rt_sim_tick = 0;
    rt_sim_nskew = 0;
    rt_sim_wall0 = rt_sim_clock_start(seed, 1);
    rt_sim_mono0 = rt_sim_clock_start(seed, 0);
    rt_sim_skew_draw(0);
}

/* A freed channel's buffered ticks (see rt_ghost): the ghost of channel `c`, made as the channel is freed. Returns 1 + its index. */
static inline __attribute__((noinline, cold)) int rt_sim_ghost_new(const rt_chan* c) {
    rt_ghost* g;
    size_t i;
    if (rt_nghosts == rt_capghosts) {
        int nc = rt_capghosts ? rt_capghosts * 2 : 8;
        rt_ghost* ng = (rt_ghost*)realloc(rt_ghosts, sizeof(rt_ghost) * (size_t)nc);
        if (ng == NULL) rt_fail_s("out of memory");
        rt_ghosts = ng;
        rt_capghosts = nc;
    }
    g = &rt_ghosts[rt_nghosts];
    g->cap = c->count < 4 ? 4 : c->count * 2;
    g->tick = (uint64_t*)malloc(sizeof(uint64_t) * g->cap);
    if (g->tick == NULL) rt_fail_s("out of memory");
    g->head = 0;
    g->count = c->count;
    for (i = 0; i < c->count; i++) g->tick[i] = c->vis[(c->head + i) % c->bcap];
    return ++rt_nghosts;
}

static inline __attribute__((noinline, cold)) void rt_sim_ghost_push(int g1, uint64_t at) {
    rt_ghost* g;
    if (g1 <= 0) return;
    g = &rt_ghosts[g1 - 1];
    if (g->count == g->cap) {
        size_t i, nc = g->cap * 2;
        uint64_t* nt = (uint64_t*)malloc(sizeof(uint64_t) * nc);
        if (nt == NULL) rt_fail_s("out of memory");
        for (i = 0; i < g->count; i++) nt[i] = g->tick[(g->head + i) % g->cap];
        free(g->tick);
        g->tick = nt;
        g->cap = nc;
        g->head = 0;
    }
    g->tick[(g->head + g->count) % g->cap] = at;
    g->count++;
}

static inline __attribute__((noinline, cold)) void rt_sim_ghost_pop(int g1) {
    rt_ghost* g;
    if (g1 <= 0) return;
    g = &rt_ghosts[g1 - 1];
    if (g->count == 0) return;
    g->head = (g->head + 1) % g->cap;
    g->count--;
}

/* The front message of channel slot c can be received now: there is one, and (in a seeded run) its tick has come. */
static inline int rt_front_visible(const rt_chan* c) {
    if (c->count == 0) return 0;
    return __builtin_expect(!c->seeded, 1) || c->vis[c->head] <= rt_sim_tick;
}

static inline int rt_runnable(int i) {
    rt_task* t = rt_tasks[i];
    int k;
    if (rt_forced(i)) return 1;
    switch (t->status) {
        case ST_READY: return 1;
        case ST_WSEND: return (__builtin_expect(rt_seeded, 0) && rt_chans[t->wait_arg] == &rt_dead_chan) ? (rt_dead_tab != NULL && t->wait_arg >= 0 && t->wait_arg < rt_dead_cap && rt_dead_tab[t->wait_arg].policy >= 0 && rt_dead_tab[t->wait_arg].room > 0) : rt_has_room(t->wait_arg);
        case ST_WRECV: return rt_front_visible(rt_chans[t->wait_arg]);
        case ST_WJOIN: return rt_tasks[t->wait_arg]->status == ST_DONE;
        case ST_WRACE:
            for (k = 0; k < t->wait_n; k++)
                if (rt_tasks[t->wait_ids[k]]->status == ST_DONE) return 1;
            return 0;
        case ST_WALL:
            for (k = 0; k < t->wait_n; k++)
                if (rt_tasks[t->wait_ids[k]]->status != ST_DONE) return 0;
            return 1;
        case ST_WFD: return t->fd_ready;
        default: return 0;
    }
}

/* The ready queue (B4; interp.rs mirrors it): riverflow ids in the order they became runnable, each at most once. A
   spawn, a yield and every wake-up appends; dispatch takes the front. A riverflow blocked on a channel is on that
   channel's wait list (in the order it blocked) and is moved to the queue by the send or receive that can satisfy it;
   a finished riverflow wakes the riverflow waiting on it in a join or race (its waiter field, lane 134; a counted scan by number
   only after a second waiter); a
   cancel wakes its target; the poll(2) wait wakes descriptor waiters when the queue is empty. A woken riverflow
   retries its operation, so a wake-up that finds the condition gone just blocks again. */
static int* rt_q = NULL;
static int rt_qcap = 0;
static int rt_qhead = 0;
static int rt_qn = 0;
static int rt_njoin = 0;   /* riverflows blocked in a join, race or cancel-wait */

static inline void rt_enqueue(int i) {
    rt_task* t = rt_tasks[i];
    if (t->queued || t->status == ST_DONE) return;
    if (rt_qn == rt_qcap) {
        int nc = rt_qcap ? rt_qcap * 2 : 64;
        int* nq = (int*)malloc(sizeof(int) * (size_t)nc);
        int k;
        if (nq == NULL) rt_fail_s("out of memory");
        for (k = 0; k < rt_qn; k++) nq[k] = rt_q[(rt_qhead + k) & (rt_qcap - 1)];
        free(rt_q);
        rt_q = nq;
        rt_qcap = nc;
        rt_qhead = 0;
    }
    rt_q[(rt_qhead + rt_qn) & (rt_qcap - 1)] = i;
    rt_qn++;
    t->queued = 1;
}

static inline void rt_wl_add(rt_chan* c, int send, int me) {
    if (c == &rt_dead_chan && !send) { rt_fail_fatal = 1; rt_fail_s("receive on a freed channel: internal error"); }
    int* head = send ? &c->sw_head : &c->rw_head;
    int* tail = send ? &c->sw_tail : &c->rw_tail;
    rt_tasks[me]->wnext = -1;
    if (*tail < 0) *head = me;
    else rt_tasks[*tail]->wnext = me;
    *tail = me;
}

/* Moves the whole wait list to the queue, in blocking order. */
static inline void rt_wl_wake(rt_chan* c, int send) {
    int i = send ? c->sw_head : c->rw_head;
    int st = send ? ST_WSEND : ST_WRECV;
    if (i < 0) return;
    if (send) c->sw_head = c->sw_tail = -1;
    else c->rw_head = c->rw_tail = -1;
    while (i >= 0) {
        rt_task* t = rt_tasks[i];
        int nx = t->wnext;
        t->wnext = -1;
        if (t->status == st && t->wait_arg == c->id) rt_enqueue(i);
        i = nx;
    }
}

/* Takes a riverflow off the wait list it is on (a cancelled one is woken without the event it waited for). */
static inline void rt_wl_remove(int me) {
    rt_task* t = rt_tasks[me];
    rt_chan* c = rt_chans[t->wait_arg];
    int send = t->status == ST_WSEND;
    int* head = send ? &c->sw_head : &c->rw_head;
    int* tail = send ? &c->sw_tail : &c->rw_tail;
    int prev = -1;
    int i = *head;
    while (i >= 0 && i != me) {
        prev = i;
        i = rt_tasks[i]->wnext;
    }
    if (i < 0) return;
    if (prev < 0) *head = t->wnext;
    else rt_tasks[prev]->wnext = t->wnext;
    if (*tail == me) *tail = prev;
    t->wnext = -1;
}

/* Lane 470 (B-838, ruling 118.11): a sender that blocks again in the slice it was woken in, on the channel it was woken for, goes back
   to the HEAD of the sender list (rt_wl_add_front), not to the tail. The base woke every sender, they ran back to back, and the one that ran
   first and blocked again entered the emptied list before the ones that failed after it; the head is that place now that the others stay on
   the list. rt_woken_for is the channel (its slot) the running riverflow was woken for; the dispatch that started the slice records it
   with the number of that dispatch (rt_woken_disp, the value of rt_st_dispatches once the dispatch counted), so it is current only in that
   slice and no dispatch pays a store to clear it: rt_woken_now() is the channel or -1. */
static int rt_woken_for = -1;
static uint64_t rt_woken_disp = 0;

static inline int rt_woken_now(void) {
    return rt_woken_disp == rt_st_dispatches ? rt_woken_for : -1;
}

static inline void rt_wl_add_front(rt_chan* c, int send, int me) {
    int* head = send ? &c->sw_head : &c->rw_head;
    int* tail = send ? &c->sw_tail : &c->rw_tail;
    rt_tasks[me]->wnext = *head;
    if (*tail < 0) *tail = me;
    *head = me;
}

/* The seeded run's sender wake: every listed sender (its pick ignores the lists). Out of line so the wake-one frame stays small. */
static inline __attribute__((noinline, cold)) void rt_wl_wake_seeded(rt_chan* c) {
    rt_wl_wake(c, 1);
}

/* Lane 470 (B-838): one freed slot wakes one sender, the one that has waited longest (the head of the list). Entries whose state changed
   are dropped and do not count as the wake. A woken sender is queued and still in ST_WSEND until it is dispatched: that state is its claim
   on one free slot of the channel (rt_claims_below counts the claims), and the others stay on the list in blocking order. A seeded run keeps
   wake-all: its pick ignores the lists (rt_sim_pick). Out of line, as lane 453's measured build had it: with the loop inlined into the pop gcc
   stopped inlining rt_chan_recv into the step functions (K3 +3.6 percent instructions). The receivers' wake stays wake-all (rt_wl_wake). */
static inline __attribute__((noinline)) void rt_wl_wake_one(rt_chan* c) {
    if (__builtin_expect(rt_seeded, 0)) {
        rt_wl_wake_seeded(c);
        return;
    }
    while (c->sw_head >= 0) {
        int i = c->sw_head;
        rt_task* t = rt_tasks[i];
        c->sw_head = t->wnext;
        if (c->sw_head < 0) c->sw_tail = -1;
        t->wnext = -1;
        if (t->status == ST_WSEND && t->wait_arg == c->id) {
            rt_enqueue(i);
            return;
        }
    }
}

/* Lane 470 (B-838, D3): true when fewer than `room` senders woken for channel `ci` wait in the ready queue (each holds one free slot).
   The scan stops at `room` claims; it runs only when the channel has room and a sender waits, which is a path out of a woken sender. */
static inline int rt_claims_below(int ci, int64_t room) {
    int k;
    int64_t n = 0;
    for (k = 0; k < rt_qn; k++) {
        rt_task* x = rt_tasks[rt_q[(rt_qhead + k) & (rt_qcap - 1)]];
        if (x->status == ST_WSEND && x->wait_arg == ci && ++n >= room) return 0;
    }
    return 1;
}

/* Lane 470 (B-838, D3): a sender that leaves without sending hands its slot on. The invariant is: while senders wait on a channel,
   its free room is not above the claims of the woken senders that have not run. This restores it: when the room exceeds the claims,
   the head of the list is woken. It is idempotent, so every way out calls it once and a path that is reached twice (a double cancel,
   an abandon after a send) wakes nobody the second time. A freed channel has no list (rt_reclaim_chans wakes its senders). */
static inline __attribute__((noinline)) void rt_slot_hand_on(int ci) {
    rt_chan* c = rt_chans[ci];
    int64_t room;
    if (c == &rt_dead_chan || c->sw_head < 0 || rt_seeded) return;
    room = c->cap - (int64_t)c->count;
    if (room > 0 && rt_claims_below(ci, room)) rt_wl_wake_one(c);
}

/* Lane 134: the riverflow `me` (slot) now waits in a join, race or cancel-wait on each of the n target slots ids[k] (for a
   join pass &arg, 1): each target records it as its waiter (slot and number), so its finish wakes it without a scan. By
   R-SCP-1 only the riverflow holding a handle joins it (a handle never leaves the function that spawned it) and a race's
   branches belong to the racer, so a target has one waiter. A target that already has a different live waiter in a wait
   (a case the rules should not reach) sets rt_jscan: rt_wake_done then scans, by riverflow number, from then on. */
static inline void rt_jw_add(int me, const int* ids, int n) {
    int k;
    for (k = 0; k < n; k++) {
        rt_task* x = rt_tasks[ids[k]];
        if (x == &rt_dead_task) continue;
        if (x->jw >= 0 && x->jw != me) {
            rt_task* w = rt_tasks[x->jw];
            if (w->num == x->jwn && (w->status == ST_WJOIN || w->status == ST_WRACE || w->status == ST_WALL)) rt_jscan = 1;
        }
        x->jw = me;
        x->jwn = rt_tasks[me]->num;
    }
}

/* A riverflow number with its slot: what the ordered scan and the exit sort order by (the interpreter's id order). */
typedef struct rt_numslot { int64_t num; int slot; } rt_numslot;

static inline int rt_cmp_numslot(const void* a, const void* b) {
    int64_t x = ((const rt_numslot*)a)->num, y = ((const rt_numslot*)b)->num;
    return x < y ? -1 : (x > y ? 1 : 0);
}

/* A finished riverflow (slot id, its record still live): the waiter registered on it (rt_jw_add) is woken if it can run now.
   Called by rt_finish before the record is reclaimed. After a second waiter (rt_jscan) every join, race and cancel-wait is
   examined and the runnable ones are queued by riverflow number (a counted fallback; plain malloc, so the stats do not move). */
static inline void rt_wake_done(int id) {
    rt_task* t = rt_tasks[id];
    if (rt_njoin == 0) return;
    if (rt_jscan) {
        int i, n = 0;
        rt_numslot* a;
        rt_st_scan_fallbacks++;
        a = (rt_numslot*)malloc(sizeof(rt_numslot) * (size_t)(rt_ntasks > 0 ? rt_ntasks : 1));
        if (a == NULL) rt_fail_s("out of memory");
        for (i = 0; i < rt_ntasks; i++) {
            int st = rt_tasks[i]->status;
            if ((st == ST_WJOIN || st == ST_WRACE || st == ST_WALL) && !rt_tasks[i]->queued && rt_runnable(i)) {
                a[n].num = rt_tasks[i]->num;
                a[n].slot = i;
                n++;
            }
        }
        qsort(a, (size_t)n, sizeof *a, rt_cmp_numslot);
        for (i = 0; i < n; i++) rt_enqueue(a[i].slot);
        free(a);
        return;
    }
    if (t->jw >= 0) {
        int w = t->jw;
        t->jw = -1;
        if (rt_tasks[w]->num == t->jwn) {
            int st = rt_tasks[w]->status;
            if ((st == ST_WJOIN || st == ST_WRACE || st == ST_WALL) && rt_runnable(w)) rt_enqueue(w);
        }
    }
}

static inline void rt_fd_close(int fd);
static inline void rt_wfd_detach(int h);

/* A riverflow was cancelled: if it is blocked it must run to unwind. A connect that was waiting (ST_WFD with a pending
   descriptor) closes that descriptor now: nobody else owns it, and rt_fd_close also drops it from the reactor
   (lane 135 N1). The descriptor is not a handle yet (lane 487), so it is closed by number. */
static inline void rt_wake_cancelled(int h) {
    rt_task* t = rt_tasks[h];
    int wsend = t->status == ST_WSEND;
    int woken = wsend && t->queued; /* lane 470: queued in ST_WSEND = woken by a receive, off the list, holding a claim on a free slot */
    int arg = t->wait_arg;
    if (t->status == ST_READY || t->status == ST_DONE || t->unwinding) return;
    if (!woken && (t->status == ST_WSEND || t->status == ST_WRECV)) rt_wl_remove(h);
    if (t->status == ST_WFD) {
        rt_wfd_detach(h);
        if (t->pend_plus1 > 0) {
            rt_fd_close((int)(t->pend_plus1 - 1));
            t->pend_plus1 = 0;
        }
        t->fd_ready = 0;
        t->status = ST_READY;
    }
    rt_enqueue(h);
    if (wsend) {
        /* lane 470 (B-838): the sender is READY from here (it was waiting in ST_WSEND; a second cancel returns above), so a woken one no
           longer holds a claim: it will unwind without sending and the slot goes on, once */
        t->status = ST_READY;
        if (woken) rt_slot_hand_on(arg);
    }
}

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

static inline int rt_fd_cap_get(void) {
    if (__builtin_expect(rt_fd_cap < 0, 0)) rt_fd_cap = rt_os_fd_cap_init(RT_FD_HARD_MAX);
    return rt_fd_cap;
}

static inline void rt_fd_set_cap_for_test(int cap) {
    if (cap < 0) {
        rt_fd_cap = rt_os_fd_cap_init(RT_FD_HARD_MAX);
    } else {
        if (cap > RT_FD_HARD_MAX) cap = RT_FD_HARD_MAX;
        rt_fd_cap = cap;
    }
}

/* Read-only descriptor entry lookup: never allocates a page. Returns NULL for out-of-cap or untouched page >= 1. */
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

static inline int rt_fd_pages_allocated(void) {
    int pg, cnt = 0;
    for (pg = 1; pg < RT_FD_MAX_PAGES; pg++) {
        if (rt_fd_pages[pg] != NULL) cnt++;
    }
    return cnt;
}

/* Frees lazy descriptor pages 1..255 at process exit when no riverflow is parked in ST_WFD (live_allocs == 0). */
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
static inline int rt_dl_less(int a, int b) {
    uint64_t da = rt_tasks[a]->wait_deadline_ns;
    uint64_t db = rt_tasks[b]->wait_deadline_ns;
    return da < db || (da == db && a < b);
}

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

static inline void rt_dl_heap_release(void) {
    if (rt_dl_heap != NULL) {
        free(rt_dl_heap);
        rt_dl_heap = NULL;
    }
    rt_dl_heap_n = 0;
    rt_dl_heap_cap = 0;
}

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
static inline int64_t rt_h_make(int fd) {
    rt_fdent* ent;
    if (fd < 0) { RT_OS_SET_STALE(); return -1; }
    ent = rt_fd_at(fd);
    if (ent == NULL) { RT_OS_SET_STALE(); return -1; }
    return ((int64_t)ent->gen << 32) | (int64_t)fd;
}

/* The descriptor a handle names, or -1 when the handle is stale, negative, or at/above rt_fd_cap. Zero allocations. */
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

static inline int rt_uring_on(void) {
    return rt_os_uring_on(rt_tracing());
}

static inline void rt_uring_reap(void) {
    int tid = -1;
    while (rt_os_uring_reap_one(&tid)) {
        if (tid >= 0 && tid < rt_ntasks && rt_tasks[tid] != &rt_dead_task && rt_tasks[tid]->status == ST_WFD) {
            rt_tasks[tid]->fd_ready = 1;
            rt_enqueue(tid);
        }
    }
}

static inline void rt_uring_flush(void) {
    if (rt_os_uring_pending_count() > 0) {
        if (rt_os_uring_submit(0) > 0) RT_SYS(RT_SYS_WRITE);
    }
    rt_uring_reap();
}

static inline void rt_uring_cleanup(void) {
    if (rt_uring_ep_reg && rt_ep_fd >= 0 && rt_os_uring_fd() >= 0) {
        rt_os_rx_forget(rt_ep_fd, rt_os_uring_fd());
        rt_uring_ep_reg = 0;
    }
    rt_os_uring_cleanup();
}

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

static inline uint64_t rt_sim_dl_clock_ns(void) {
    return (uint64_t)(rt_sim_mono0 + (int64_t)rt_sim_tick) * 1000000ull;
}

/* O(1) peek of the nearest deadline in the 4-ary min-heap (B-2405) or B-2395 drain timer. Returns ms (>= 0), or -1 when none. */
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
            r = ms < 0 ? rt_os_rx_wait(rt_ep_fd, ready, 128) : rt_os_rx_wait_ms(rt_ep_fd, ready, 128, ms);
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
                r = ms < 0 ? rt_os_poll_wait(pf, total_pf) : rt_os_poll_wait_ms(pf, total_pf, ms);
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
/* Lane 077 (DECISIONS 103.76 AD1): the seeded dispatch, a port of interp.rs `dispatch_seeded`. The ready queue plays no part in a seeded
   run (the interpreter's enqueue does nothing there): it is emptied, and the runnable riverflows are listed by riverflow number
   (not by slot: a freed slot is reused). With two or more, one draw picks the next, uniformly; the tick advances by one. The pick is
   then the only entry of the queue, so rt_dispatch's own loop starts it (its "runs" line, the descriptor bookkeeping). With none
   runnable but a message not yet visible, the tick jumps to the smallest visible tick and the trace says so. A descriptor wait
   (ST_WFD) is runnable only when the host reported it ready (fd_ready, or a deadline that passed), and the host is asked only when
   nothing else can run, as in an unseeded run. Returns 1 when a riverflow was queued, 0 when the run is over (all done) or
   deadlocked (halted). */
static inline int rt_sim_drain_next_tick(uint64_t now_tick, uint64_t* out_tick);
static inline void rt_sim_drain_fire_due(uint64_t now_tick);
static inline __attribute__((noinline, cold)) void rt_sel_wake_list(rt_sel_list* list, int wake_all);

static inline uint64_t rt_sel_sim_mask(int i) {
    rt_task* t = rt_tasks[i];
    uint64_t mask = 0;
    uint64_t now = rt_dl_clock_ns();
    uint64_t ctx_dl = t->sel_ctx_dl_ns > 0 ? t->sel_ctx_dl_ns : rt_ctx_top_deadline_ns(i);
    int k;
    if (t->sel_nodes != NULL && t->sel_n > 0) {
        for (k = 0; k < t->sel_n; k++) {
            rt_sel_node* nd = &t->sel_nodes[k];
            int ci;
            if (nd->list == NULL || nd->arm_idx < 0 || nd->arm_idx >= 64) continue;
            for (ci = 0; ci < rt_nchans; ci++) {
                rt_chan* c = rt_chans[ci];
                if (c == &rt_dead_chan) continue;
                if (nd->list == &c->sel_rw) {
                    if (rt_front_visible(c)) mask |= (UINT64_C(1) << nd->arm_idx);
                    break;
                }
                if (nd->list == &c->sel_sw) {
                    if (rt_has_room(ci)) mask |= (UINT64_C(1) << nd->arm_idx);
                    break;
                }
            }
        }
    }
    if (t->sel_ctx_arm >= 0 && t->sel_ctx_arm < 64) {
        int c_fired = (t->cwait_slot > 0 && rt_cancel_tab != NULL && t->cwait_slot < rt_cancel_n && rt_cancel_tab[t->cwait_slot].fired) ||
                      rt_cancel_is_fired(rt_ctx_top_cancel(i));
        int c_dl = (t->wait_deadline_ns > 0 && now >= t->wait_deadline_ns &&
                    (t->sel_after_arm < 0 || (ctx_dl > 0 && ctx_dl <= now)));
        if (c_fired || c_dl) mask |= (UINT64_C(1) << t->sel_ctx_arm);
    }
    if (t->sel_after_arm >= 0 && t->sel_after_arm < 64) {
        if (t->wait_deadline_ns > 0 && now >= t->wait_deadline_ns &&
            !(t->sel_ctx_arm >= 0 && ctx_dl > 0 && ctx_dl <= now)) {
            mask |= (UINT64_C(1) << t->sel_after_arm);
        }
    }
    return mask;
}

static inline int rt_sel_sim_ready(int i) {
    rt_task* t = rt_tasks[i];
    if (rt_forced(i) || t->sel_winner >= 0) return 1;
    return rt_sel_sim_mask(i) != 0;
}

static rt_numslot* rt_sim_pickbuf = NULL;
static int rt_sim_pickcap = 0;
static inline __attribute__((noinline, cold)) int rt_sim_pick(void) {
    int i, k, n;
    for (;;) {
        rt_buf m;
        rt_sim_drain_fire_due(rt_sim_tick);
        if (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0 && rt_dl_clock_ns() >= rt_drain_dl_ns) {
            rt_drain_to_stopped(rt_drain_sig);
        }
        for (k = 0; k < rt_qn; k++) {
            rt_task* q = rt_tasks[rt_q[(rt_qhead + k) & (rt_qcap - 1)]];
            if (q != &rt_dead_task) q->queued = 0;
        }
        rt_qn = 0;
        if (rt_ntasks > rt_sim_pickcap) {
            free(rt_sim_pickbuf);
            rt_sim_pickcap = rt_ntasks * 2;
            rt_sim_pickbuf = (rt_numslot*)malloc(sizeof(rt_numslot) * (size_t)rt_sim_pickcap);
            if (rt_sim_pickbuf == NULL) rt_fail_s("out of memory");
        }
        n = 0;
        for (i = 0; i < rt_ntasks; i++) {
            rt_task* t = rt_tasks[i];
            if (t == &rt_dead_task) continue;
            if (t->status == ST_WFD ? (rt_forced(i) || t->fd_ready || t->timed_out) : rt_runnable(i)) {
                rt_sim_pickbuf[n].num = t->num;
                rt_sim_pickbuf[n].slot = i;
                n++;
            } else if (t->status == ST_WSELECT && rt_sel_sim_ready(i)) {
                rt_sim_pickbuf[n].num = t->num;
                rt_sim_pickbuf[n].slot = i;
                n++;
            }
        }
        if (n > 0) {
            rt_task* t;
            k = 0;
            if (n > 1) {
                qsort(rt_sim_pickbuf, (size_t)n, sizeof *rt_sim_pickbuf, rt_cmp_numslot);
                k = (int)rt_sim_below((uint64_t)n);
            }
            i = rt_sim_pickbuf[k].slot;
            t = rt_tasks[i];
            rt_sim_tick++;
            if (t->status == ST_WSELECT) {
                if (rt_forced(i)) {
                    rt_sel_cancel_cleanup(i);
                } else if (t->sel_winner >= 0) {
                    rt_enqueue(i);
                } else {
                    uint64_t mask = rt_sel_sim_mask(i);
                    if (mask != 0) {
                        int win = 0;
                        if ((mask & (mask - 1)) == 0) {
                            win = __builtin_ctzll(mask);
                        } else {
                            int cnt = __builtin_popcountll(mask);
                            int pick_k = (int)rt_sim_below((uint64_t)cnt);
                            int b = 0;
                            for (b = 0; b < 64; b++) {
                                if ((mask & (UINT64_C(1) << b)) != 0) {
                                    if (pick_k == 0) { win = b; break; }
                                    pick_k--;
                                }
                            }
                        }
                        (void)rt_sel_try_claim_raw(i, win);
                    } else {
                        rt_enqueue(i);
                    }
                }
                return 1;
            }
            /* A receiver or sender that became runnable without being woken (a message that turned visible) may still be on its wait
               list; it retries now and may block again, so it leaves the list first. */
            if (t->status == ST_WSEND || t->status == ST_WRECV) rt_wl_remove(i);
            rt_enqueue(i);
            return 1;
        }
        for (k = 0; k < rt_ntasks; k++)
            if (rt_tasks[k]->status != ST_DONE) break;
        if (k == rt_ntasks) return 0;
        {
            int found = 0;
            uint64_t best = 0;
            uint64_t base_ns = (uint64_t)rt_sim_mono0 * 1000000ull;
            uint64_t sig_tick = 0;
            for (k = 0; k < rt_nchans; k++) {
                rt_chan* c = rt_chans[k];
                if (c->count > 0 && c->vis[c->head] > rt_sim_tick && (!found || c->vis[c->head] < best)) {
                    best = c->vis[c->head];
                    found = 1;
                }
            }
            for (k = 0; k < rt_nghosts; k++) {
                rt_ghost* g = &rt_ghosts[k];
                if (g->count > 0 && g->tick[g->head] > rt_sim_tick && (!found || g->tick[g->head] < best)) {
                    best = g->tick[g->head];
                    found = 1;
                }
            }
            for (k = 0; k < rt_ntasks; k++) {
                rt_task* wt = rt_tasks[k];
                if (wt != &rt_dead_task && wt->status == ST_WSELECT && wt->wait_deadline_ns > 0) {
                    uint64_t tt = wt->wait_deadline_ns > base_ns ? (wt->wait_deadline_ns - base_ns + 999999ull) / 1000000ull : 0;
                    if (tt > rt_sim_tick && (!found || tt < best)) {
                        best = tt;
                        found = 1;
                    }
                }
            }
            if (rt_drain_active && rt_drain_phase == 1 && rt_drain_dl_ns > 0) {
                uint64_t tt = rt_drain_dl_ns > base_ns ? (rt_drain_dl_ns - base_ns + 999999ull) / 1000000ull : 0;
                if (tt > rt_sim_tick && (!found || tt < best)) {
                    best = tt;
                    found = 1;
                }
            }
            if (rt_sim_drain_next_tick(rt_sim_tick, &sig_tick)) {
                if (!found || sig_tick < best) {
                    best = sig_tick;
                    found = 1;
                }
            }
            if (found) {
                rt_sim_tick = best;
                if (rt_tracing()) {
                    memset(&m, 0, sizeof m);
                    rt_b_str(&m, "clock advances to tick ");
                    rt_b_int(&m, (int64_t)best);
                    rt_logbuf(&m);
                } else rt_untraced();
                continue;
            }
        }
        if (rt_poll_fds(0)) continue;
        rt_error = 1;
        if (rt_tracing()) {
            memset(&m, 0, sizeof m);
            rt_b_str(&m, "deadlock: every unfinished riverflow is blocked; halting");
            rt_logbuf(&m);
        } else rt_untraced();
        rt_halted = 1;
        return 0;
    }
}

/* Lane 396 (B-1062, L2): the body of a trace site is a call to a helper that stays out of line, so the test at the site is the
   whole cost of the site while nothing is traced. A helper builds the same line as the site did and ends in rt_logbuf. */
__attribute__((noinline, cold)) static void rt_trace_runs(int i) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, i);
    rt_b_str(&m, "runs");
    rt_logbuf(&m);
}
__attribute__((noinline, cold)) static void rt_trace_deadlock(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "deadlock: every unfinished riverflow is blocked; halting");
    rt_logbuf(&m);
}

static inline __attribute__((noinline, cold)) int rt_dispatch_slow(int i, rt_task* t, int st) {
    int woke = 0;
    if (st == ST_WSELECT) {
        rt_sel_detach_all(i);
        rt_cwait_detach(i);
        if (t->wait_deadline_ns != 0) {
            rt_dl_heap_remove(i);
            t->wait_deadline_ns = 0;
            rt_ndl--;
        }
        if (rt_forced(i)) {
            t->sel_winner = -1;
            t->sel_nodes = NULL;
            t->sel_n = 0;
            t->sel_after_arm = -1;
            t->sel_ctx_arm = -1;
        }
        t->sel_ctx_dl_ns = 0;
    } else if (st == ST_WFD) {
        woke = 1;
        rt_nwfd--;
        rt_cwait_detach(i);
        if (t->wait_deadline_ns != 0) {
            rt_dl_heap_remove(i);
            t->wait_deadline_ns = 0;
            rt_ndl--;
        }
        if (t->uring_slot < 0) {
            rt_fdent* ent = rt_fd_at_ro(t->wait_arg);
            if (ent != NULL) {
                if (ent->task == i + 1) ent->task = 0;
                if (t->poll_only) {
                    t->poll_only = 0;
                    rt_npollonly--;
                }
            } else if (t->poll_only) {
                t->poll_only = 0;
                rt_npollonly--;
            }
        }
        t->fd_ready = 0;
    } else if (st == ST_WJOIN || st == ST_WRACE || st == ST_WALL) {
        rt_njoin--;
    }
    t->status = ST_READY;
    return woke;
}

/* Runs the front of the ready queue. When the queue is empty and some riverflows wait on a descriptor, the scheduler
   waits with poll(2) (no timeout: the wait is only for those descriptors) and queues the ready ones in slot order (the
   index in rt_tasks, which is the riverflow-number order only while no slot was reused; the epoll path queues them in the
   order the kernel reports them, and rt_dl_expire queues the timed-out ones in slot order too). */
static inline void rt_dispatch(int from) {
    int k;
    (void)from;
    if (__builtin_expect(rt_seeded, 0) && !rt_sim_pick()) return; /* lane 077: the seeded pick leaves the riverflow to run in the queue */
    for (;;) {
        while (rt_qn > 0) {
            int i = rt_q[rt_qhead];
            rt_task* t = rt_tasks[i];
            int st, woke = 0;
            rt_qhead = (rt_qhead + 1) & (rt_qcap - 1);
            rt_qn--;
            if (t == &rt_dead_task) continue; /* a freed record's id: the shared placeholder is never written (B-510) */
            t->queued = 0;
            st = t->status;
            if (st == ST_DONE) continue;
            if (__builtin_expect(st >= ST_WJOIN, 0)) {
                woke = rt_dispatch_slow(i, t, st);
            } else if (st != ST_READY) {
                /* lane 470 (B-838): a sender woken by a receive is dispatched in ST_WSEND: its claim ends here, and the slice names the
                   channel it was woken for (rt_woken_now) */
                if (__builtin_expect(st == ST_WSEND, 0)) {
                    rt_woken_for = t->wait_arg;
                    rt_woken_disp = rt_st_dispatches + 1; /* the dispatch that is under way counts next */
                }
                t->status = ST_READY;
            }
            rt_cur = i;
            rt_st_dispatches++;
            if (!woke) {
                if (rt_tracing()) rt_trace_runs(i);
                else rt_untraced();
            }
            return;
        }
        if (!rt_poll_fds(0)) break;
    }
    for (k = 0; k < rt_ntasks; k++)
        if (rt_tasks[k]->status != ST_DONE) break;
    if (k == rt_ntasks) return;
    rt_error = 1;
    if (rt_tracing()) rt_trace_deadlock();
    else rt_untraced();
    rt_halted = 1;
}

#pragma GCC diagnostic ignored "-Wattributes"
/* The wait it describes is already recorded in the riverflow's record (rt_suspend_on stores it first), so one argument is enough. */
__attribute__((noinline, cold)) static void rt_trace_blocks(int me) {
    rt_task* t = rt_tasks[me];
    int st = t->status, arg = t->wait_arg, n = t->wait_n;
    int* ids = t->wait_ids;
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    if (st == ST_WSEND) {
        rt_b_str(&m, "blocks on send to channel ");
        rt_b_int(&m, rt_cnum(arg));
    } else if (st == ST_WRECV) {
        rt_b_str(&m, "blocks on recv from channel ");
        rt_b_int(&m, rt_cnum(arg));
    } else if (st == ST_WJOIN) {
        rt_b_str(&m, "blocks on join of riverflow ");
        rt_b_int(&m, rt_tasks[arg]->num);
    } else if (st == ST_WRACE) {
        int k;
        rt_b_str(&m, "blocks in race over riverflows [");
        for (k = 0; k < n; k++) {
            if (k > 0) rt_b_str(&m, ", ");
            rt_b_int(&m, rt_tasks[ids[k]]->num);
        }
        rt_b_str(&m, "]");
    } else {
        int k;
        rt_b_str(&m, "waits for cancelled riverflows [");
        for (k = 0; k < n; k++) {
            if (k > 0) rt_b_str(&m, ", ");
            rt_b_int(&m, rt_tasks[ids[k]]->num);
        }
        rt_b_str(&m, "]");
    }
    rt_logbuf(&m);
}

/* A join, race or cancel-wait registers its waiter itself, right before it calls this (rt_jw_add in rt_block_join, rt_race_block
   and rt_race_step): with the registration in here gcc stopped inlining rt_chan_recv into the step functions (lane 134, K3:
   +5.2 percent instructions). rt_jw_add never reads the status of the riverflow that registers, so the order is free. */
static inline __attribute__((noinline, cold)) void rt_suspend_on(int me, int st, int arg, int* ids, int n) {
    rt_task* t = rt_tasks[me];
    t->status = st;
    t->wait_arg = arg;
    t->wait_ids = ids;
    t->wait_n = n;
    if (st == ST_WSEND) {
        /* lane 470 (B-838): blocking again on the channel this slice was woken for keeps the head of the list (D2) */
        if (rt_woken_now() == arg) rt_wl_add_front(rt_chans[arg], 1, me);
        else rt_wl_add(rt_chans[arg], 1, me);
    }
    else if (st == ST_WRECV) rt_wl_add(rt_chans[arg], 0, me);
    else rt_njoin++;
    if (rt_tracing()) rt_trace_blocks(me);
    else rt_untraced();
    rt_dispatch(me);
}

static inline int rt_slot_mark(void) {
    return rt_tasks[rt_cur]->nslots;
}

static inline void rt_slot_pop(int mark) {
    rt_tasks[rt_cur]->nslots = mark;
}

static inline void rt_slot_push(void* val, int64_t* serial, size_t sz, int k) {
    rt_task* t = rt_tasks[rt_cur];
    if (t->slots == NULL) { t->slots = t->slots_inl; t->capslots = 8; }
    else if (t->nslots == t->capslots) {
        int nc = t->capslots * 2;
        rt_slot* ns = (rt_slot*)rt_alloc(sizeof(rt_slot) * (size_t)nc);
        if (t->nslots > 0) memcpy(ns, t->slots, sizeof(rt_slot) * (size_t)t->nslots);
        if (t->slots != t->slots_inl) rt_free_block(t->slots);
        t->slots = ns; t->capslots = nc;
    }
    t->slots[t->nslots].val = val;
    t->slots[t->nslots].serial = serial;
    t->slots[t->nslots].sz = sz;
    t->slots[t->nslots].k = k;
    t->nslots++;
}

__attribute__((noinline, cold)) static void rt_pclean_drain(rt_task* t) {
    while (t->pclean != NULL) {
        rt_pclean* c = t->pclean;
        t->pclean = c->next;
        c->fn(c);
    }
}

__attribute__((noinline, cold)) static void rt_trace_abandon(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "exceeds the deadline of its on_unwind; abandoned");
    rt_logbuf(&m);
}

/* The deadline of the running on_unwind is spent by the operations it runs (interp.rs `exec`): each operation
   costs one, and an operation with no budget left abandons the unwind. `k` operations run together. */
static inline void rt_abandon_log(void) {
    rt_task* t = rt_tasks[rt_cur];
    int i, nf = t->nframes;
    if (rt_tracing()) rt_trace_abandon();
    else rt_untraced();
    t->nframes = 0;
    t->has_budget = 0;
    __asm__ volatile("" ::: "memory");
    if (t->pclean != NULL) rt_pclean_drain(t);
    for (i = 0; i < nf; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
    if (rt_woken_now() >= 0) rt_slot_hand_on(rt_woken_now()); /* lane 470 (B-838, BD1): a woken sender that gives up before it sends passes its slot on */
}

static inline void rt_tick(int64_t k) {
    rt_task* t = rt_tasks[rt_cur];
    if (!t->unwinding || !t->has_budget) return;
    if (t->budget >= k) {
        t->budget -= k;
        return;
    }
    rt_abandon_log();
    longjmp(rt_abandon_jb, 1);
}

__attribute__((noinline, cold)) static void rt_trace_unwinds(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "is cancelled; it unwinds");
    rt_logbuf(&m);
}

static inline void rt_begin_unwind(void) {
    rt_task* t = rt_tasks[rt_cur];
    int i, j;
    if (t->failed) {
        /* Lane 284: a failed riverflow (rt_main, after rt_fail_b) unwinds the same way; its `fails:` line was its trace line. */
    } else if (rt_tracing()) rt_trace_unwinds();
    else rt_untraced();
    t->unwinding = 1;
    /* Innermost binding first; a value is unwound once (by serial); a moved value (serial 0) is not. The values
       are copied before the frames that hold them are freed. */
    for (i = t->nslots - 1; i >= 0; i--) {
        rt_slot* sl = &t->slots[i];
        int64_t sv = *sl->serial;
        int dup = 0;
        void* copy;
        rt_uwq* q;
        if (sv == 0) continue;
        for (j = t->nslots - 1; j > i; j--)
            if (*t->slots[j].serial == sv) dup = 1;
        if (dup) continue;
        copy = rt_alloc(sl->sz);
        memcpy(copy, sl->val, sl->sz);
        q = (rt_uwq*)rt_alloc(sizeof(rt_uwq));
        q->k = sl->k;
        q->val = copy;
        q->fname = rt_uwtab[sl->k].fname;
        q->tname = rt_uwtab[sl->k].tname;
        q->has_dl = rt_uwtab[sl->k].has_dl;
        q->dl = rt_uwtab[sl->k].dl;
        q->next = NULL;
        if (t->uwq_tail) t->uwq_tail->next = q;
        else t->uwq_head = q;
        t->uwq_tail = q;
    }
    {
        int nf = t->nframes;
        t->nframes = 0;
        t->nslots = 0;
        __asm__ volatile("" ::: "memory");
        if (t->pclean != NULL) rt_pclean_drain(t);
        for (i = 0; i < nf; i++) { rt_frame_drop(t->frames[i]); rt_frame_free(t->frames[i]); }
    }
}

__attribute__((noinline, cold)) static void rt_trace_uwrun(const rt_uwq* q) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "runs ");
    rt_b_str(&m, q->fname);
    rt_b_str(&m, " for ");
    rt_b_str(&m, q->tname);
    rt_logbuf(&m);
}

/* Start the next on_unwind of a riverflow that is unwinding. False when none is left. A host resource (an empty
   name) has no on_unwind: its descriptor is closed here, and the next entry is taken. */
static inline int rt_next_unwind(rt_task* t) {
    rt_uwq* q;
  again:
    q = t->uwq_head;
    if (q == NULL) return 0;
    t->uwq_head = q->next;
    if (t->uwq_head == NULL) t->uwq_tail = NULL;
    if (q->fname[0] == 0) {
        rt_host_close(*(int64_t*)q->val);
        rt_free_block(q->val);
        rt_free_block(q);
        goto again;
    }
    t->has_budget = q->has_dl;
    t->budget = q->dl;
    if (rt_tracing()) rt_trace_uwrun(q);
    else rt_untraced();
    rt_push_frame(t, rt_uw_new(q->k, q->val)); /* the frame holds its own copy of the value */
    rt_free_block(q->val);
    rt_free_block(q);
    return 1;
}

/* The frames still on a riverflow's stack (abandoned or failed riverflows) are freed at exit. */
static inline void rt_free_frames(void) {
    int i, k;
    for (i = 0; i < rt_ntasks; i++) {
        int nf;
        if (rt_tasks[i] == &rt_dead_task) continue;
        nf = rt_tasks[i]->nframes;
        rt_tasks[i]->nframes = 0;
        __asm__ volatile("" ::: "memory");
        for (k = 0; k < nf; k++) rt_frame_free(rt_tasks[i]->frames[k]);
        /* Lane 492: a riverflow that never finished (abandoned, deadlocked) still owns the block of its third and later held channels. */
        if (rt_tasks[i]->heldx != NULL) { rt_free_block(rt_tasks[i]->heldx); rt_tasks[i]->heldx = NULL; }
        if (rt_tasks[i]->ctx_stk != NULL) { rt_free_block(rt_tasks[i]->ctx_stk); rt_tasks[i]->ctx_stk = NULL; rt_tasks[i]->ctx_depth = 0; rt_tasks[i]->ctx_cap = 0; }
        rt_tasks[i]->pclean = NULL;
    }
    if (rt_sim_pickbuf != NULL) { free(rt_sim_pickbuf); rt_sim_pickbuf = NULL; rt_sim_pickcap = 0; }
}

/* A riverflow that finished frees what it owns: its frame list, slot array, race lists and (when nobody will join it)
   its result and its record; rt_tasks[id] then points to rt_dead_task (done, not cancelled), which every status read
   accepts. Lane 029: 6 blocks per accepted connection were never freed before exit. Lane 134: the freed record's slot is
   given back (rt_free_slot) for the next riverflow; a handle to the old occupant is then stale (rt_th). */
static inline void rt_reclaim_parts(rt_task* t) {
    rt_fhdr** old_frames = t->frames;
    rt_slot* old_slots = t->slots;
    int* old_race = t->race_ids;
    int* old_rest = t->rest;
    rt_ctx_frame* old_ctx = t->ctx_stk;
    t->frames = NULL; t->slots = NULL; t->race_ids = NULL; t->rest = NULL; t->wait_ids = NULL; t->pclean = NULL;
    t->ctx_stk = NULL; t->ctx_depth = t->ctx_cap = 0;
    t->nframes = t->nslots = t->capframes = t->capslots = 0;
    __asm__ volatile("" ::: "memory");
    if (old_frames != NULL) rt_free_block(old_frames);
    if (old_slots != NULL && old_slots != t->slots_inl) rt_free_block(old_slots);
    if (old_race != NULL) rt_free_block(old_race);
    if (old_rest != NULL) rt_free_block(old_rest);
    if (old_ctx != NULL) rt_free_block(old_ctx);
}

static inline void rt_reclaim_all(int id) {
    rt_task* t = rt_tasks[id];
    void (*rdrop)(void*); int has;
    if (t == &rt_dead_task) return;
    rt_cwait_detach(id);
    rt_sel_detach_all(id);
    if (t->dl_heap_idx >= 0) rt_dl_heap_remove(id);
    if (t->uring_slot >= 0) {
        rt_os_uring_cancel_slot(t->uring_slot);
        t->uring_slot = -1;
        t->uring_dl_ns = 0;
    }
    rdrop = t->rdrop; has = t->has_result;
    t->rdrop = NULL;
    if (t->result != NULL && rdrop != NULL && has) rdrop(t->result);
    rt_tasks[id] = &rt_dead_task; __asm__ volatile("" ::: "memory");
    rt_reclaim_parts(t);
    if (t->result != NULL) rt_free_block(t->result);
    rt_free_block(t); if (id > 0) rt_free_slot(id);
}

/* The channels a finishing riverflow created and the compiler proved nobody else can receive on (rt_chan_new, local):
   freed, buffered messages dropped (DECISIONS 21.7); a sender blocked on a full one stays blocked, as in the interpreter.
   A later send to one follows rt_dead_info (rt_send_dead). A channel with a receiver still waiting is kept.
   Lane 134: a sealed channel (local 2: its value never left the creating riverflow, so no sender can exist once that
   finished) leaves a tombstone no send can reach (policy -1: a send on it is a compiler bug) and its slot goes on the free
   list for the next channel; a local one (1) keeps its tombstone and its slot, since a sender elsewhere may still name it. */
static inline void rt_reclaim_chans(rt_task* t) {
    rt_chan* c = t->chans;
    t->chans = NULL;
    while (c != NULL) {
        rt_chan* n = c->onext;
        if (c->rw_head < 0 && c->sel_rw.head == NULL) {
            size_t i;
            int cid = c->id;
            int sealed = c->local == 2 && c->sw_head < 0 && c->sel_sw.head == NULL;
            if (cid >= rt_dead_cap) {
                int nc = rt_dead_cap ? rt_dead_cap * 2 : 16;
                rt_dead_info* nt;
                while (nc <= cid) nc *= 2;
                nt = (rt_dead_info*)rt_alloc(sizeof(rt_dead_info) * (size_t)nc);
                memset(nt, 0, sizeof(rt_dead_info) * (size_t)nc);
                if (rt_dead_tab != NULL) {
                    memcpy(nt, rt_dead_tab, sizeof(rt_dead_info) * (size_t)rt_dead_cap);
                    rt_free_block(rt_dead_tab);
                }
                rt_dead_tab = nt;
                rt_dead_cap = nc;
            }
            rt_dead_tab[cid].room = c->cap - (int64_t)c->count;
            rt_dead_tab[cid].policy = sealed ? -1 : c->policy;
            rt_dead_tab[cid].drop = c->drop;
            rt_dead_tab[cid].num = c->num;
            /* Lane 077: the interpreter keeps the messages of a freed channel; their ticks still move the clock (rt_sim_pick). A sealed
               channel with nothing buffered can never hold one. */
            rt_dead_tab[cid].ghost1 = (rt_seeded && (c->count > 0 || !sealed)) ? rt_sim_ghost_new(c) : 0;
            if (c->drop != NULL)
                for (i = 0; i < c->count; i++) c->drop(c->buf + ((c->head + i) % c->bcap) * c->esz);
            rt_st_chans_freed++;
            /* Lane 470 (B-838, BD2): a sender still listed has not been woken (a receive wakes one); with room left it retries against the
               dead channel's room as it did when every receive woke them all, so the list of a freed channel never keeps one. */
            if (c->sw_head >= 0 && c->cap - (int64_t)c->count > 0) rt_wl_wake(c, 1);
            if (c->sel_sw.head != NULL && c->cap - (int64_t)c->count > 0) rt_sel_wake_list(&c->sel_sw, 1);
            rt_chans[cid] = &rt_dead_chan;
            if (c->buf != NULL) rt_free_block(c->buf);
            if (c->vis != NULL) rt_free_block(c->vis); /* lane 077: the ticks of a seeded run go with the buffer */
            rt_free_block(c);
#ifndef RT_NO_CHAN_REUSE
            if (sealed) {
                rt_cfree[cid] = -1;
                if (rt_cft < 0) rt_cfh = cid;
                else rt_cfree[rt_cft] = cid;
                rt_cft = cid;
            }
#endif
        }
        c = n;
    }
}

/* A handle was dropped (lane 134): the spawn statement's, a handle binding at its scope end, a frame dropped by a cancel, and
   the race branches of a cancelled racer. Nobody can join or cancel the riverflow through it any more: a finished one is
   freed now (its slot is reused), a running one when it finishes. A stale handle, or 0 (a moved-from place), does nothing. */
static inline void rt_detach(int64_t h) {
    rt_task* t = rt_th(h);
    if (t == &rt_dead_task) return;
    if (t->status == ST_DONE) rt_reclaim_all((int)(h >> 32));
    else t->detached = 1;
}

/* Lane 916 (B-2201, B-2202): the spawn of a riverflow whose result owns a buffer, or is counted, attaches the result's by-tag drop `rd` at
   once. The result block has one owner, the task record, until rt_result_copy moves it out (which clears rdrop): a result nobody takes
   is freed through rd when the record is reclaimed (a detach, a finished task, a race loser). A handle that is never joined keeps it. */
static inline void rt_result_drop(int64_t h, void (*rd)(void*)) {
    rt_task* t = rt_th(h);
    if (t != &rt_dead_task) t->rdrop = rd;
}

__attribute__((noinline, cold)) static void rt_trace_spawns(int me, int64_t num, const char* name) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    rt_b_str(&m, "spawns riverflow ");
    rt_b_int(&m, num);
    rt_b_str(&m, " (");
    rt_b_str(&m, name);
    rt_b_str(&m, ")");
    rt_logbuf(&m);
}

static inline int64_t rt_spawn(const char* name, rt_fhdr* fr) {
    int me = rt_cur;
    int s;
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
    t->name = name;
    t->status = ST_READY;
    t->dl_heap_idx = -1;
    t->uring_slot = -1;
    t->num = ++rt_nspawned;
    t->jw = -1;
    t->rdrop = NULL; /* Lane 904 (B-1934) */
    t->cwait_slot = -1;
    t->cwait_prev = -1;
    t->cwait_next = -1;
    t->sel_winner = -1;
    t->sel_after_arm = -1;
    t->sel_ctx_arm = -1;
    t->sel_ctx_dl_ns = 0;
    if (me >= 0 && me < rt_ntasks && rt_tasks[me] != &rt_dead_task && rt_tasks[me]->ctx_depth > 0) {
        t->ctx_inl[0] = *rt_ctx_frame_at(rt_tasks[me], rt_tasks[me]->ctx_depth - 1);
        t->ctx_depth = 1;
    }
    rt_push_frame(t, fr);
    s = rt_add_task(t);
    rt_enqueue(s);
    if (__builtin_expect(rt_seeded, 0)) rt_sim_skew_draw(t->num); /* lane 077: after the riverflow exists, before the `spawns` line */
    rt_st_frames_spawn++;
    if (rt_tracing()) rt_trace_spawns(me, t->num, name);
    else rt_untraced();
    return rt_handle(s);
}

__attribute__((noinline, cold)) static void rt_trace_cancels(int64_t num) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "cancels riverflow ");
    rt_b_int(&m, num);
    rt_logbuf(&m);
}

static inline void rt_cancel(int64_t h) {
    rt_task* t = rt_th(h);
    if (t->status != ST_DONE) {
        int slot = (int)(h >> 32);
        t->cancelled = 1;
        if (t->status == ST_WSELECT) rt_sel_cancel_cleanup(slot);
        rt_wake_cancelled(slot);
        if (rt_tracing()) rt_trace_cancels(t->num);
        else rt_untraced();
    }
}

__attribute__((noinline, cold)) static void rt_trace_yields(void) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, "yields");
    rt_logbuf(&m);
}

#define RT_YIELD_POLL_EVERY 64
static unsigned rt_yield_n = 0;
static inline void rt_yield(void) {
    if (rt_tracing()) rt_trace_yields();
    else rt_untraced();
    /* B-1173 (lane 396): rt_dispatch polls descriptors only when the ready queue is empty, which a loop of yields never lets happen. While a
       riverflow waits on a descriptor, every RT_YIELD_POLL_EVERYth yield asks the reactor without waiting; the ready waiters are queued ahead
       of the yielder. A seeded run is left alone: its pick asks the host only when nothing else can run. */
    if ((rt_nwfd > 0 || rt_term_waiting()) && !__builtin_expect(rt_seeded, 0) && ++rt_yield_n % RT_YIELD_POLL_EVERY == 0) rt_poll_fds(1);
    rt_enqueue(rt_cur);
    rt_dispatch(rt_cur);
}

static inline int rt_task_done(int64_t h) {
    return rt_th(h)->status == ST_DONE;
}

static inline void rt_block_join(int64_t h) {
    int s = (int)(h >> 32);
    rt_jw_add(rt_cur, &s, 1);
    rt_suspend_on(rt_cur, ST_WJOIN, s, NULL, 0);
}

static inline void rt_join_check(int64_t h) {
    rt_task* t = rt_th(h);
    /* Lane 284 (F2): a failed riverflow has no result either. The join consumes the handle, so the record is freed before the
       joiner fails (its failure may be contained, lane 284 F1). */
    if (t->cancelled || t->failed) {
        rt_buf m;
        memset(&m, 0, sizeof m);
        rt_b_str(&m, "riverflow ");
        rt_b_int(&m, t->num);
        rt_b_str(&m, t->cancelled ? " was cancelled and has no result to join" : " failed and has no result to join");
        rt_reclaim_all((int)(h >> 32));
        rt_fail_b(&m);
    }
}

/* Lane 916 (B-2201): the join or the race winner moves the result out, so the drop is disarmed before the record is reclaimed (the only reader
   of t->result that moves it out; rt_reclaim_all is the only one that frees it). */
static inline void rt_result_copy(int64_t h, void* out, size_t n) {
    rt_task* t = rt_th(h);
    if (t->has_result) memcpy(out, t->result, n);
    else memset(out, 0, n);
    if (t != &rt_dead_task) {
        t->rdrop = NULL; /* the result was moved out */
        rt_reclaim_all((int)(h >> 32)); /* a join consumes the handle (R-SCP-1), and a race takes the winner once */
    }
}

static inline int rt_race_active(void) {
    return rt_tasks[rt_cur]->race_active;
}

static inline void rt_race_start(int n) {
    rt_task* t = rt_tasks[rt_cur];
    t->race_active = 1;
    t->race_n = n;
    if (t->race_ids != NULL) rt_free_block(t->race_ids);
    t->race_ids = (int*)rt_alloc(sizeof(int) * (size_t)(n > 0 ? n : 1));
    t->race_winner = -1;
}

static inline void rt_race_set(int i, int64_t h) {
    rt_tasks[rt_cur]->race_ids[i] = (int)(h >> 32); /* the branch's slot: a race holds its branches until it ends */
}

/* Lane 916 (B-2202): the spawn of a race attaches the result's by-tag drop to every branch: the losers and the branches of a cancelled racer
   are freed through it; the winner is moved out by rt_result_copy, which clears it. */
static inline void rt_race_drop(void (*rd)(void*)) {
    rt_task* t = rt_tasks[rt_cur];
    int k;
    for (k = 0; k < t->race_n; k++) {
        int id = t->race_ids[k];
        if (id >= 0 && id < rt_ntasks && rt_tasks[id] != &rt_dead_task) rt_tasks[id]->rdrop = rd;
    }
}

static inline void rt_race_block(void) {
    rt_task* t = rt_tasks[rt_cur];
    rt_jw_add(rt_cur, t->race_ids, t->race_n);
    rt_suspend_on(rt_cur, ST_WRACE, -1, t->race_ids, t->race_n);
}

__attribute__((noinline, cold)) static void rt_trace_takes(int me, int64_t num) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, me);
    rt_b_str(&m, "takes riverflow ");
    rt_b_int(&m, num);
    rt_b_str(&m, " first and cancels the others");
    rt_logbuf(&m);
}

/* The retry of a race (R-SCP-2). Returns the winner's handle, or -1 when it has suspended again. */
static inline int64_t rt_race_step(void) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    int w = t->race_winner;
    int k;
    int* rest;
    int nrest = 0;
    if (w < 0) {
        for (k = 0; k < t->race_n; k++) {
            if (rt_tasks[t->race_ids[k]]->status == ST_DONE) {
                w = t->race_ids[k];
                break;
            }
        }
    }
    if (w < 0) {
        rt_jw_add(me, t->race_ids, t->race_n);
        rt_suspend_on(me, ST_WRACE, -1, t->race_ids, t->race_n);
        return -1;
    }
    if (t->rest != NULL) rt_free_block(t->rest);
    rest = (int*)rt_alloc(sizeof(int) * (size_t)(t->race_n > 0 ? t->race_n : 1));
    t->rest = rest;
    for (k = 0; k < t->race_n; k++) {
        int id = t->race_ids[k];
        if (id != w && rt_tasks[id]->status != ST_DONE) rest[nrest++] = id;
    }
    if (t->race_winner < 0) {
        for (k = 0; k < nrest; k++) {
            rt_tasks[rest[k]]->cancelled = 1;
            if (rt_tasks[rest[k]]->status == ST_WSELECT) rt_sel_cancel_cleanup(rest[k]);
            rt_wake_cancelled(rest[k]);
        }
        if (rt_tracing()) rt_trace_takes(me, rt_tasks[w]->num);
        else rt_untraced();
    }
    t->race_winner = w;
    if (nrest > 0) {
        rt_jw_add(me, rest, nrest);
        rt_suspend_on(me, ST_WALL, -1, rest, nrest);
        return -1;
    }
    if (rt_tasks[w]->cancelled || rt_tasks[w]->failed) {
        rt_buf m;
        memset(&m, 0, sizeof m);
        rt_b_str(&m, "race branch riverflow ");
        rt_b_int(&m, rt_tasks[w]->num);
        rt_b_str(&m, rt_tasks[w]->cancelled ? " was cancelled and has no result" : " failed and has no result");
        rt_fail_b(&m);
    }
    t->race_active = 0;
    /* The losers are done and nobody holds their handles. */
    for (k = 0; k < t->race_n; k++)
        if (t->race_ids[k] != w) rt_reclaim_all(t->race_ids[k]);
    return rt_handle(w);
}

/* Lane B-2220 (DECISIONS 118.72): unwind a resource held inside an abandoned riverflow result (dropped handle,
   cancelled holder, or race loser) before the result block is freed. Host resources close their handle directly;
   user `resource type` values run their `on_unwind` state machine synchronously under the active task `rt_cur`. */
static inline __attribute__((noinline, cold)) void rt_uw_drop(int k, void* val) {
    rt_task* me;
    rt_fhdr* frame;
    rt_fhdr** saved_frames;
    int saved_cap, saved_nf, saved_unw, saved_hb, saved_st, saved_nslots;
    int64_t saved_b;
    rt_pclean* saved_pclean;
    jmp_buf saved_jb;
    if (rt_uwtab[k].fname[0] == 0) {
        rt_host_close(*(int64_t*)val);
        return;
    }
    me = rt_tasks[rt_cur];
    if (me == &rt_dead_task) return;
    frame = rt_uw_new(k, val);
    if (frame == NULL) return;
    if (rt_tracing()) {
        rt_uwq tmp;
        tmp.fname = rt_uwtab[k].fname;
        tmp.tname = rt_uwtab[k].tname;
        rt_trace_uwrun(&tmp);
    } else rt_untraced();
    saved_frames = me->frames;
    saved_cap = me->capframes;
    saved_nf = me->nframes;
    saved_unw = me->unwinding;
    saved_hb = me->has_budget;
    saved_b = me->budget;
    saved_st = me->status;
    saved_nslots = me->nslots;
    saved_pclean = me->pclean;
    memcpy(saved_jb, rt_abandon_jb, sizeof(jmp_buf));
    me->frames = NULL;
    me->capframes = 0;
    me->nframes = 0;
    me->pclean = NULL;
    me->unwinding = 1;
    me->has_budget = rt_uwtab[k].has_dl;
    me->budget = rt_uwtab[k].dl;
    rt_push_frame(me, frame);
    if (setjmp(rt_abandon_jb) != 0) {
        me = rt_tasks[rt_cur];
        if (me->pclean != NULL) rt_pclean_drain(me);
        while (me->nframes > 0) {
            rt_fhdr* f = me->frames[--me->nframes];
            rt_frame_drop(f);
            rt_frame_free(f);
        }
    } else {
        while (me->nframes > 0) {
            int b = me->nframes - 1;
            rt_fhdr* top;
            int r;
            while (b > 0 && me->frames[b - 1]->state < 0) b--;
            top = me->frames[b];
            if (me->has_budget && me->budget <= 0) {
                rt_abandon_log();
                longjmp(rt_abandon_jb, 1);
            }
            rt_st_steps++;
            r = rt_step_dispatch(top);
            if (r == RT_CALL || r == RT_UNWOUND) continue;
            if (r == RT_RET) {
                me->nframes--;
                rt_frame_free(top);
                continue;
            }
            if (me->status == ST_WSEND || me->status == ST_WRECV) rt_wl_remove(rt_cur);
            if (me->pclean != NULL) rt_pclean_drain(me);
            while (me->nframes > 0) {
                rt_fhdr* f = me->frames[--me->nframes];
                rt_frame_drop(f);
                rt_frame_free(f);
            }
            break;
        }
    }
    if (me->frames != NULL) rt_free_block(me->frames);
    me->frames = saved_frames;
    me->capframes = saved_cap;
    me->nframes = saved_nf;
    memcpy(rt_abandon_jb, saved_jb, sizeof(jmp_buf));
    me->nslots = saved_nslots;
    me->pclean = saved_pclean;
    me->unwinding = saved_unw;
    me->has_budget = saved_hb;
    me->budget = saved_b;
    me->status = saved_st;
}

static inline int64_t rt_now(void) {
    if (__builtin_expect(rt_seeded, 0)) {
        /* Lane 077: the tick plus the skew of the calling riverflow, never below 0 (interp.rs `now`). */
        int64_t num = rt_tasks[rt_cur]->num;
        int64_t v = (int64_t)rt_sim_tick + (num >= 0 && num < rt_sim_nskew ? rt_sim_skew[num] : 0);
        return v < 0 ? 0 : v;
    }
    return (int64_t)rt_step;
}

/* Lane 078 (DECISIONS 103.76 AD1, AD3): the two real clocks, distinct from rt_now (the scheduler step count). wall_clock_ms is
   milliseconds since the Unix epoch; monotonic_ms never decreases and counts from an arbitrary start (the host's CLOCK_MONOTONIC).
   Lane 077: a seeded run reads a virtual time instead, the start the seed gives (rt_sim_clock_start, as the interpreter) plus one
   millisecond per tick; the skew of a riverflow does not move them. */
static inline int64_t rt_wall_clock_ms(void) {
    if (__builtin_expect(rt_seeded, 0)) return rt_sim_wall0 + (int64_t)rt_sim_tick;
    return rt_os_wall_ms();
}
static inline int64_t rt_monotonic_ms(void) {
    if (__builtin_expect(rt_seeded, 0)) return rt_sim_mono0 + (int64_t)rt_sim_tick;
    return (int64_t)(rt_os_clock_ns() / 1000000ull);
}
static inline uint64_t rt_dl_clock_ns(void) {
#ifdef RT_DL_VIRTUAL_CLOCK
    return rt_dl_clock_ns_impl();
#else
    return rt_dl_virt_clock != NULL ? rt_dl_virt_clock() : rt_os_clock_ns();
#endif
}
static inline int rt_dl_has_virtual_clock(void) {
#ifdef RT_DL_VIRTUAL_CLOCK
    return 1;
#else
    return rt_dl_virt_clock != NULL;
#endif
}

/* Lane 077: a message is accepted on the channel with creation number `cnum` (a send that queues it, the new value of a DropOldest
   send, or a send into a freed channel's free room): the seeded model draws its delay, 0 to 2 ticks (max_delay 2; loss is not ported),
   and says so when it is above 0. Returns the tick the message becomes visible at (interp.rs `push_msg`). */
static inline __attribute__((noinline, cold)) uint64_t rt_sim_stamp(int64_t cnum) {
    uint64_t k = rt_sim_below(3);
    if (k > 0) {
        if (rt_tracing()) {
            rt_buf m;
            memset(&m, 0, sizeof m);
            rt_b_str(&m, "fault: ");
            rt_rf(&m, rt_cur);
            rt_b_str(&m, "message to channel ");
            rt_b_int(&m, cnum);
            rt_b_str(&m, " delayed ");
            rt_b_int(&m, (int64_t)k);
            rt_b_str(&m, " tick(s)");
            rt_logbuf(&m);
        } else rt_untraced();
    }
    return rt_sim_tick + k;
}

static inline void rt_sel_link(rt_sel_list* list, rt_sel_node* node, int tid, int arm_idx) {
    node->task_id = (int32_t)tid;
    node->arm_idx = (int32_t)arm_idx;
    node->list = list;
    node->next = NULL;
    node->prev = list->tail;
    if (list->tail != NULL) list->tail->next = node;
    else list->head = node;
    list->tail = node;
}

static inline void rt_sel_link_chan(rt_chan* c, int send, rt_sel_node* node, int tid, int arm_idx) {
    rt_sel_link(send ? &c->sel_sw : &c->sel_rw, node, tid, arm_idx);
    if (send && c->sw_head == -1) c->sw_head = -2;
}

static inline __attribute__((noinline, cold)) void rt_sel_wake_list(rt_sel_list* list, int wake_all) {
    rt_sel_node* n = list->head;
    while (n != NULL) {
        rt_sel_node* nx = n->next;
        if (rt_sel_try_claim_raw((int)n->task_id, (int)n->arm_idx)) {
            if (!wake_all) return;
        } else if (n->list == list) {
            if (n->prev != NULL) n->prev->next = n->next;
            else list->head = n->next;
            if (n->next != NULL) n->next->prev = n->prev;
            else list->tail = n->prev;
            n->prev = NULL;
            n->next = NULL;
            n->list = NULL;
        }
        n = nx;
    }
}

static uint64_t rt_sel_rng = 0x9E3779B97F4A7C15ull;

static inline int rt_sel_pick_ready(uint64_t mask) {
    if ((mask & (mask - 1)) == 0) return __builtin_ctzll(mask);
    {
        int k = __builtin_popcountll(mask);
        uint64_t pick;
        int idx = 0;
        if (__builtin_expect(rt_seeded, 0)) {
            pick = rt_sim_below((uint64_t)k);
        } else {
            uint64_t x = rt_sel_rng;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            rt_sel_rng = x;
            pick = (x * 0x2545F4914F6CDD1Dull) % (uint64_t)k;
        }
        while (mask != 0) {
            int bit = __builtin_ctzll(mask);
            if ((uint64_t)idx == pick) return bit;
            idx++;
            mask &= mask - 1;
        }
        return 0;
    }
}

/* Lane 134: the channel's creation number (c->num, what traces and `<channel N>` print: the interpreter's channel index) is
   separate from its slot in rt_chans (c->id), which a sealed channel's successor may take (rt_reclaim_chans). */
static inline int rt_chan_new(int64_t cap, int pol, size_t esz, int local, void (*drop)(void*)) {
    rt_chan* c;
    int s;
    /* Lane 492: bit 2 of the compiler's flag says the creation site may be counted (cgen.rs `chan_counted`); bits 0 and 1 are `local`. */
    int cnt = (local & 4) != 0;
    local &= 3;
    if (cap < 1) rt_fail_s("channel capacity must be at least 1");
    c = (rt_chan*)rt_alloc(sizeof(rt_chan));
    c->cap = cap;
    c->policy = pol;
    c->seeded = rt_seeded;
    c->esz = esz;
    c->sw_head = c->sw_tail = c->rw_head = c->rw_tail = -1;
    c->sel_rw.head = c->sel_rw.tail = NULL;
    c->sel_sw.head = c->sel_sw.tail = NULL;
    c->local = (unsigned char)local;
    /* A channel on its creator's list (local, made by another riverflow than main) is freed when that riverflow finishes, as before; the others
       that the compiler says are counted are freed when their last hold goes. */
    c->counted = (unsigned char)(cnt && !(local && rt_cur != 0));
    c->num = rt_nchanmade++;
    c->drop = drop;
    if (rt_cfh >= 0) {
        s = rt_cfh;
        rt_cfh = rt_cfree[s];
        if (rt_cfh < 0) rt_cft = -1;
    } else {
        if (rt_nchans == rt_capchans) {
            int nc = rt_capchans ? rt_capchans * 2 : 8;
            rt_chan** nch = (rt_chan**)rt_alloc(sizeof(rt_chan*) * (size_t)nc);
            int* nf = (int*)rt_alloc(sizeof(int) * (size_t)nc);
            if (rt_nchans > 0) {
                memcpy(nch, rt_chans, sizeof(rt_chan*) * (size_t)rt_nchans);
                memcpy(nf, rt_cfree, sizeof(int) * (size_t)rt_nchans);
            }
            if (rt_chans != NULL) rt_free_block(rt_chans);
            if (rt_cfree != NULL) rt_free_block(rt_cfree);
            rt_chans = nch;
            rt_cfree = nf;
            rt_capchans = nc;
        }
        s = rt_nchans++;
        rt_cfree[s] = -1;
    }
    c->id = s;
    if (local && rt_cur != 0) {
        c->onext = rt_tasks[rt_cur]->chans;
        rt_tasks[rt_cur]->chans = c;
    }
    rt_chans[s] = c;
    return s;
}

/* Lane 492 (B-473 first slice, DECISIONS 117.492 D3): the free of a counted channel, when its last hold has gone: the buffered messages are
   dropped first-in first-out (decision 21.7), the ring, the ticks of a seeded run and the record are freed, the slot gets the dead sentinel and
   goes on the free list (never under RT_NO_CHAN_REUSE), and the free is counted in `chans_freed`. No tombstone: nobody can name the channel. A
   channel that a riverflow still waits on, or (seeded run) one with a message the interpreter still holds, is kept as it was (counted 0:
   never freed, as before the lane). */
static inline __attribute__((noinline, cold)) void rt_chan_free_counted(int ci) {
    rt_chan* c = rt_chans[ci];
    size_t i;
    if (c->rw_head >= 0 || c->sw_head >= 0 || c->sel_rw.head != NULL || c->sel_sw.head != NULL || (c->seeded && c->count > 0)) {
        c->counted = 0;
        return;
    }
    if (c->drop != NULL)
        for (i = 0; i < c->count; i++) c->drop(c->buf + ((c->head + i) % c->bcap) * c->esz);
    rt_st_chans_freed++;
    rt_chans[ci] = &rt_dead_chan;
    if (c->buf != NULL) rt_free_block(c->buf);
    if (c->vis != NULL) rt_free_block(c->vis);
    rt_free_block(c);
#ifndef RT_NO_CHAN_REUSE
    rt_cfree[ci] = -1;
    if (rt_cft < 0) rt_cfh = ci;
    else rt_cfree[rt_cft] = ci;
    rt_cft = ci;
#endif
}

/* One more hold of the channel in slot `ci` (a `let` binding of it); nothing for a channel that is not counted. */
static inline void rt_chan_hold(int ci) {
    rt_chan* c = rt_chans[ci];
    if (c->counted) c->holds++;
}

/* One hold less; the channel is freed when the count reaches 0. */
static inline void rt_chan_release(int ci) {
    rt_chan* c = rt_chans[ci];
    if (c->counted && --c->holds == 0) rt_chan_free_counted(ci);
}

/* The spawn of a riverflow names a channel as an argument: the new riverflow holds it from the spawn until it finishes (`h` is the handle
   rt_spawn returned; nothing runs between the two calls). A channel that is not counted is not recorded. */
static inline void rt_task_hold(int64_t h, int ci) {
    rt_chan* c = rt_chans[ci];
    rt_task* t;
    if (!c->counted) return;
    t = rt_th(h);
    c->holds++;
    if (t->nheld < 2) {
        t->held[t->nheld++] = ci;
    } else {
        int n = t->nheld - 2;
        int* nh = (int*)rt_alloc(sizeof(int) * (size_t)(n + 1));
        if (n > 0) memcpy(nh, t->heldx, sizeof(int) * (size_t)n);
        if (t->heldx != NULL) rt_free_block(t->heldx);
        nh[n] = ci;
        t->heldx = nh;
        t->nheld++;
    }
}

/* A riverflow has finished (rt_finish), or was cancelled and has unwound: the channels it held as spawn arguments are released. */
static inline void rt_release_held(rt_task* t) {
    int i;
    int* x = t->heldx;
    int n = t->nheld;
    int first[2];
    first[0] = t->held[0];
    first[1] = t->held[1];
    t->heldx = NULL;
    t->nheld = 0;
    for (i = 0; i < n; i++) rt_chan_release(i < 2 ? first[i] : x[i - 2]);
    if (x != NULL) rt_free_block(x);
}

/* Lane 077: the push of a seeded run. The delay draw and its line come before the message is queued, and the tick the message becomes
   visible at is kept in step with the buffer (the same ring, grown with it). Out of line (noinline, cold): the seeded code inside
   rt_chan_push made gcc 16 -O2 stop inlining the unseeded push into rt_chan_send and rt_chan_send into its callers (train T33, B-1262:
   ch_forward_add +11.0, sem_new +9.7 percent instructions), so the unseeded push is the text it was before lane 077 plus one test, on the
   channel's own `seeded` byte (two instructions: a compare of memory with 0 and a jump). always_inline keeps it in rt_chan_send. */
static inline __attribute__((noinline, cold)) void rt_chan_push_seeded(rt_chan* c, const void* v) {
    uint64_t at = rt_sim_stamp(c->num);
    if (c->count == c->bcap) {
        size_t nc = c->bcap == 0 ? 4 : c->bcap * 2;
        unsigned char* nb;
        uint64_t* nv;
        size_t i;
        if ((int64_t)nc > c->cap) nc = (size_t)c->cap;
        nb = (unsigned char*)rt_alloc(nc * c->esz);
        for (i = 0; i < c->count; i++)
            memcpy(nb + i * c->esz, c->buf + ((c->head + i) % c->bcap) * c->esz, c->esz);
        if (c->buf != NULL) rt_free_block(c->buf);
        nv = (uint64_t*)rt_alloc(nc * sizeof(uint64_t));
        for (i = 0; i < c->count; i++) nv[i] = c->vis[(c->head + i) % c->bcap];
        if (c->vis != NULL) rt_free_block(c->vis);
        c->vis = nv;
        c->buf = nb;
        c->bcap = nc;
        c->head = 0;
    }
    c->vis[(c->head + c->count) % c->bcap] = at;
    memcpy(c->buf + ((c->head + c->count) % c->bcap) * c->esz, v, c->esz);
    c->count++;
    if (__builtin_expect(c->sel_rw.head != NULL, 0)) rt_sel_wake_list(&c->sel_rw, 0);
    rt_wl_wake(c, 0);
}

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Warray-bounds"
#pragma GCC diagnostic ignored "-Wstringop-overflow"
#pragma GCC diagnostic ignored "-Wstringop-overread"
/* Lane 453 (B-874): an element is copied by a constant-size move for the sizes most channels carry (8, 16 and 24 bytes: an Int, a pair, a
   small record); any other size goes through memcpy with the run-time size, as before. A compare on c->esz replaces a library call per
   send and per receive (K3: 40,003 memcpy calls at the small scale). The tests are in this order (8, above 24, 16, 24) so that the
   common small channel pays one compare and a large element (the broker's 48 and 72 bytes) two; a switch on 8, 16, 24 made K3 gain
   5.8 instead of 7.5 percent and the broker's Produce row pay three compares. c->esz stays the allocation size of the ring. The
   pragmas keep -Warray-bounds and the string warnings quiet in the branches for sizes that a caller's object (a local Int) is too small
   for: they are dead code for that channel, but gcc cannot prove it. */
static inline __attribute__((always_inline)) void rt_chan_copy(void* dst, const void* src, size_t esz) {
    if (esz == 8) memcpy(dst, src, 8);
    else if (esz > 24) memcpy(dst, src, esz);
    else if (esz == 16) memcpy(dst, src, 16);
    else if (esz == 24) memcpy(dst, src, 24);
    else memcpy(dst, src, esz);
}
#pragma GCC diagnostic pop

/* Append to a channel buffer. The caller has checked there is room. */
static inline __attribute__((always_inline)) void rt_chan_push(rt_chan* c, const void* v) {
    if (__builtin_expect(c->seeded, 0)) { rt_chan_push_seeded(c, v); return; } /* lane 077: the one test the unseeded push pays */
    if (c->count == c->bcap) {
        size_t nc = c->bcap == 0 ? 4 : c->bcap * 2;
        unsigned char* nb;
        size_t i;
        if ((int64_t)nc > c->cap) nc = (size_t)c->cap;
        nb = (unsigned char*)rt_alloc(nc * c->esz);
        for (i = 0; i < c->count; i++)
            memcpy(nb + i * c->esz, c->buf + ((c->head + i) % c->bcap) * c->esz, c->esz);
        if (c->buf != NULL) rt_free_block(c->buf);
        c->buf = nb;
        c->bcap = nc;
        c->head = 0;
    }
    rt_chan_copy(c->buf + ((c->head + c->count) % c->bcap) * c->esz, v, c->esz);
    c->count++;
    if (__builtin_expect(c->sel_rw.head != NULL, 0)) rt_sel_wake_list(&c->sel_rw, 0);
    rt_wl_wake(c, 0);
}

static inline __attribute__((noinline, cold)) void rt_chan_pop_wake(rt_chan* c) {
    if (c->sw_head >= 0) rt_wl_wake_one(c);
    if (c->sel_sw.head != NULL) {
        rt_sel_wake_list(&c->sel_sw, 0);
        if (c->sw_head < 0) c->sw_head = (c->sel_sw.head != NULL) ? -2 : -1;
    } else if (c->sw_head < 0) {
        c->sw_head = -1;
    }
}

static inline void rt_chan_pop(rt_chan* c, void* out) {
    if (out != NULL) rt_chan_copy(out, c->buf + c->head * c->esz, c->esz);
    c->head = (c->head + 1) % c->bcap;
    c->count--;
    if (__builtin_expect(c->sw_head != -1, 0)) rt_chan_pop_wake(c);
}

/* Lane 396 (B-1062, L2): the trace line of a full channel is built out of line, so a send pays only the test of rt_tracing() for it. */
enum { RT_FULL_NEW, RT_FULL_OLD, RT_FULL_ERR };
__attribute__((noinline, cold)) static void rt_trace_full(int what, int64_t num) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_rf(&m, rt_cur);
    rt_b_str(&m, what == RT_FULL_NEW ? "drops the new value on full channel " : what == RT_FULL_OLD ? "drops the oldest value on full channel " : "gets Err(Full) from full channel ");
    rt_b_int(&m, num);
    rt_logbuf(&m);
}

/* A send to a freed channel (rt_reclaim_chans): the channel acts as one nobody receives on, as in the interpreter. */
static inline int rt_send_dead(int ci, void* v) {
    rt_dead_info* d = &rt_dead_tab[ci];
    if (d->policy < 0) { rt_fail_fatal = 1; rt_fail_s("send on a freed channel: internal error"); } /* a sealed channel (lane 134): no sender can exist */
    if (d->room > 0) {
        d->room--;
        /* Lane 077: the interpreter never frees a channel, so this send is an accepted one there: it draws its delay. */
        if (__builtin_expect(rt_seeded, 0)) rt_sim_ghost_push(d->ghost1, rt_sim_stamp(d->num));
        if (d->drop != NULL) d->drop(v);
        return 0;
    }
    switch (d->policy) {
        case POL_BLOCK:
            rt_suspend_on(rt_cur, ST_WSEND, ci, NULL, 0);
            return 1;
        case POL_DROPNEWEST:
        case POL_DROPOLDEST:
            if (__builtin_expect(rt_seeded, 0) && d->policy == POL_DROPOLDEST) { /* the interpreter pops the front and pushes: a draw */
                rt_sim_ghost_pop(d->ghost1);
                rt_sim_ghost_push(d->ghost1, rt_sim_stamp(d->num));
            }
            if (rt_tracing()) rt_trace_full(d->policy == POL_DROPNEWEST ? RT_FULL_NEW : RT_FULL_OLD, d->num);
            else rt_untraced();
            if (d->drop != NULL) d->drop(v);
            return 0;
        default:
            if (rt_tracing()) rt_trace_full(RT_FULL_ERR, d->num);
            else rt_untraced();
            if (d->drop != NULL) d->drop(v);
            return 2;
    }
}

/* 0: queued (or dropped by policy), 1: blocked (the riverflow has suspended), 2: Err(Full).
   Lane 537 (B-1292): a send that does not suspend leaves nothing behind. The runtime frees, through the channel's drop helper (when it is not
   NULL, as rt_send_dead does for a freed channel), what it does not keep: the value a full Fail channel refuses (2), the new value a full
   DropNewest channel drops (0), the oldest value a full DropOldest channel pushes out (0). A blocked send (1) keeps its value with the frame. */
static inline int rt_chan_send(int ci, const void* v) {
    rt_chan* c = rt_chans[ci];
    if (c == &rt_dead_chan) return rt_send_dead(ci, (void*)v);
    if (rt_has_room(ci)) {
        rt_chan_push(c, v);
        return 0;
    }
    switch (c->policy) {
        case POL_BLOCK:
            rt_suspend_on(rt_cur, ST_WSEND, ci, NULL, 0);
            return 1;
        case POL_DROPNEWEST:
            if (rt_tracing()) rt_trace_full(RT_FULL_NEW, c->num);
            else rt_untraced();
            if (c->drop != NULL) c->drop((void*)v);
            return 0;
        case POL_DROPOLDEST:
            if (c->drop != NULL) c->drop(c->buf + c->head * c->esz); /* the oldest value, in its slot, before the pop moves head */
            rt_chan_pop(c, NULL);
            rt_chan_push(c, v);
            if (rt_tracing()) rt_trace_full(RT_FULL_OLD, c->num);
            else rt_untraced();
            return 0;
        default:
            if (rt_tracing()) rt_trace_full(RT_FULL_ERR, c->num);
            else rt_untraced();
            if (c->drop != NULL) c->drop((void*)v);
            return 2;
    }
}

/* Lane 135 N3: 1 when a message was taken into *out, 0 when the channel is empty. Never suspends. */
static inline int rt_chan_try_recv(int ci, void* out) {
    rt_chan* c = rt_chans[ci];
    if (c == &rt_dead_chan) { rt_fail_fatal = 1; rt_fail_s("receive on a freed channel: internal error"); }
    if (rt_front_visible(c)) {
        rt_chan_pop(c, out);
        return 1;
    }
    return 0;
}

/* 0: received, 1: blocked (the riverflow has suspended). */
static inline int rt_chan_recv(int ci, void* out) {
    rt_chan* c = rt_chans[ci];
    /* The compiler proved nobody receives after the creator finished: a receive here is a wrong proof, and loud. */
    if (c == &rt_dead_chan) { rt_fail_fatal = 1; rt_fail_s("receive on a freed channel: internal error"); }
    if (rt_front_visible(c)) {
        rt_chan_pop(c, out);
        return 0;
    }
    rt_suspend_on(rt_cur, ST_WRECV, ci, NULL, 0);
    return 1;
}

static inline void rt_vec_push(rt_str** arr, size_t* n, size_t* cap, rt_str s) {
    if (*n == *cap) {
        size_t nc = *cap ? *cap * 2 : 8;
        rt_str* na = (rt_str*)rt_alloc(sizeof(rt_str) * nc);
        if (*n > 0) memcpy(na, *arr, sizeof(rt_str) * *n);
        if (*arr != NULL) rt_free_block(*arr);
        *arr = na;
        *cap = nc;
    }
    (*arr)[(*n)++] = s;
}

/* Lane 077: the simulated disk draws from the interpreter's generator (a tick per operation, a crash point, the fate of each unsynced
   write) and the C runtime has none of that, so a seeded run that reaches it stops rather than run with a different draw sequence. */
static inline void rt_disk_refuse(void) {
    rt_fail_fatal = 1;
    rt_fail_s("disk simulation is interpreter only: a seeded compiled program (CAIMAN_SEED) cannot call disk_write or disk_sync");
}

static inline void rt_disk_write(void) {
    rt_buf m;
    rt_str s;
    char* p;
    if (__builtin_expect(rt_seeded, 0)) rt_disk_refuse();
    memset(&m, 0, sizeof m);
    if (rt_tracing()) {
        rt_rf(&m, rt_cur);
        rt_b_str(&m, "writes ");
        rt_b_bytes(&m, rt_sb.p, rt_sb.n);
        rt_b_str(&m, " to disk (unsynced)");
        rt_logbuf(&m);
    } else rt_untraced();
    p = (char*)rt_alloc(rt_sb.n > 0 ? rt_sb.n : 1);
    if (rt_sb.n > 0) memcpy(p, rt_sb.p, rt_sb.n);
    s.p = p;
    s.n = rt_sb.n;
    s.h = NULL;
    rt_vec_push(&rt_pend, &rt_npend, &rt_cappend, s);
}

static inline void rt_disk_sync(void) {
    size_t i;
    rt_buf m;
    if (__builtin_expect(rt_seeded, 0)) rt_disk_refuse();
    memset(&m, 0, sizeof m);
    for (i = 0; i < rt_npend; i++) rt_vec_push(&rt_dur, &rt_ndur, &rt_capdur, rt_pend[i]);
    rt_npend = 0;
    if (rt_tracing()) {
        rt_rf(&m, rt_cur);
        rt_b_str(&m, "syncs the disk: durable [");
        for (i = 0; i < rt_ndur; i++) {
            if (i > 0) rt_b_str(&m, ", ");
            rt_b_bytes(&m, rt_dur[i].p, rt_dur[i].n);
        }
        rt_b_str(&m, "]");
        rt_logbuf(&m);
    } else rt_untraced();
}

/* B-2395: deterministic virtual signal schedule for --seed / CAIMAN_SEED runs. One global per line. */
static int rt_sim_sig_active[8];
static int rt_sim_sig_val[8];
static uint64_t rt_sim_sig_tick[8];

static inline void rt_drain_fire_sig(int sig);

static inline void rt_sim_drain_reset(void) {
    int k;
    for (k = 0; k < 8; k++) rt_sim_sig_active[k] = 0;
}

static inline void rt_sim_schedule_signal(int sig, int64_t at_tick) {
    int k;
    uint64_t t;
    if (!rt_seeded) return;
    t = at_tick < 0 ? 0 : (uint64_t)at_tick;
    for (k = 0; k < 8; k++) {
        if (!rt_sim_sig_active[k]) {
            rt_sim_sig_active[k] = 1;
            rt_sim_sig_val[k] = sig;
            rt_sim_sig_tick[k] = t;
            return;
        }
    }
}

static inline int rt_sim_drain_next_tick(uint64_t now_tick, uint64_t* out_tick) {
    int k, found = 0;
    uint64_t best = 0;
    for (k = 0; k < 8; k++) {
        if (rt_sim_sig_active[k] && rt_sim_sig_tick[k] > now_tick) {
            if (!found || rt_sim_sig_tick[k] < best) {
                best = rt_sim_sig_tick[k];
                found = 1;
            }
        }
    }
    if (found) *out_tick = best;
    return found;
}

static inline void rt_sim_drain_fire_due(uint64_t now_tick) {
    for (;;) {
        int k, pick = -1;
        uint64_t best = 0;
        for (k = 0; k < 8; k++) {
            if (rt_sim_sig_active[k] && rt_sim_sig_tick[k] <= now_tick) {
                if (pick < 0 || rt_sim_sig_tick[k] < best) {
                    best = rt_sim_sig_tick[k];
                    pick = k;
                }
            }
        }
        if (pick < 0) break;
        rt_sim_sig_active[pick] = 0;
        rt_drain_fire_sig(rt_sim_sig_val[pick]);
    }
}

/* ---- Host I/O (DECISIONS.md 25.4): real files and sockets, all descriptors non-blocking. Every host call returns
   0 (done), 1 (failed: the program gets Err(IoError)) or 2 (the riverflow suspended on a descriptor; the call is
   retried when it is ready). A wait is not traced, and the scheduler's wait (rt_poll_fds) is the only place the process sleeps. */
static int rt_argc = 0;
static char** rt_argv = NULL;

static inline rt_str rt_arg(int64_t i) {
    rt_str s;
    s.p = "";
    s.n = 0;
    s.h = NULL;
    if (i >= 0 && i + 1 < (int64_t)rt_argc) {
        s.p = rt_argv[i + 1];
        s.n = strlen(rt_argv[i + 1]);
    }
    return s;
}

/* Text as a NUL-terminated string (rt_alloc: the caller frees it with rt_free_block, else it lives until exit). */
static inline char* rt_cstr(rt_str s) {
    char* z = (char*)rt_alloc(s.n + 1);
    if (s.n > 0) memcpy(z, s.p, s.n);
    z[s.n] = 0;
    return z;
}

static inline void rt_fd_nonblock(int fd) {
    rt_os_fd_nonblock(fd);
}

/* The riverflow waits until `fd` is ready; the scheduler runs another one meanwhile (returns 2, the suspend code). */
static inline int rt_suspend_fd(int64_t fd, int write) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    rt_fdent* ent;
    t->status = ST_WFD;
    t->wait_arg = (int)fd;
    t->wait_write = write;
    t->fd_ready = 0;
    t->poll_only = 0;
    t->timed_out = 0;
    if (t->dl_ms_next > 0) {
        uint64_t add_ns = (uint64_t)t->dl_ms_next * 1000000ull, dl;
        t->wait_deadline_ns = __builtin_add_overflow(rt_dl_clock_ns(), add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
        t->dl_ms_next = 0;
        rt_ndl++;
        rt_dl_heap_push(me);
    }
    rt_nwfd++;
    ent = rt_fd_at((int)fd);
    if (ent != NULL) {
        ent->task = (int32_t)(me + 1);
        if (rt_ep_on()) {
            unsigned char want = write ? 2 : 1;
            if (ent->ep_mode != want) {
                RT_SYS(RT_SYS_OTHER);
                if (rt_os_rx_set(rt_ep_fd, (int)fd, write, ent->ep_mode != 0) != 0) {
                    /* Persistent reactor refused this descriptor (e.g. EPERM on regular file): count, trace, degrade to poll(2). */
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

/* Suspends the current riverflow awaiting an in-flight io_uring send CQE on `slot` (B-2429). Flushes batched SQEs
   when the submission ring reaches RT_OS_URING_FLUSH_THRESH. */
static inline int rt_suspend_uring(int fd, int slot) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    t->status = ST_WFD;
    t->wait_arg = fd;
    t->wait_write = 1;
    t->fd_ready = 0;
    t->poll_only = 0;
    t->timed_out = 0;
    t->uring_slot = slot;
    t->uring_dl_ns = 0;
    if (t->dl_ms_next > 0) {
        uint64_t add_ns = (uint64_t)t->dl_ms_next * 1000000ull, dl;
        t->wait_deadline_ns = __builtin_add_overflow(rt_dl_clock_ns(), add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
        t->uring_dl_ns = t->wait_deadline_ns;
        t->dl_ms_next = 0;
        rt_ndl++;
        rt_dl_heap_push(me);
    }
    rt_nwfd++;
    if (rt_os_uring_pending_count() >= RT_OS_URING_FLUSH_THRESH) rt_uring_flush();
    rt_dispatch(me);
    return 2;
}

/* A path with an embedded NUL byte is refused by every path call before any system call (lane 074, lane 370): the C library would
   stop at the first NUL and use a shorter path than the program holds. */
static inline int rt_path_has_nul(rt_str path) {
    return path.n > 0 && memchr(path.p, 0, path.n) != NULL;
}

/* file_open and file_open_append: creates a missing file, keeps the contents of one that exists (R-IO-1). */
static inline int rt_file_open(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    /* Append mode: every write is an append (file_append is the only write), so the position is the kernel's. */
    cp = rt_cstr(path);
    fd = rt_os_open(cp, RT_OS_OPEN_APPEND);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* file_create: creates the file, or empties an existing one (R-IO-1). */
static inline int rt_file_create(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    fd = rt_os_open(cp, RT_OS_OPEN_CREATE);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* file_open_read: opens read-only and fails when the file does not exist (R-IO-1). */
static inline int rt_file_open_read(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    fd = rt_os_open(cp, RT_OS_OPEN_READ);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* parse_int (R-CNV-1): 0 with the value, or 1 Range, 2 Format, 3 Short. Mirrors parse_int_value in interp.rs. */
static inline int rt_parse_int(rt_str s, int64_t* out) {
    size_t i = 0, j;
    int neg = 0, over = 0;
    uint64_t acc = 0, limit;
    if (s.n == 0) return 3;
    if (s.p[0] == '-' || s.p[0] == '+') {
        neg = s.p[0] == '-';
        i = 1;
    }
    if (i == s.n) return 2;
    for (j = i; j < s.n; j++) {
        if (s.p[j] < '0' || s.p[j] > '9') return 2;
    }
    limit = neg ? UINT64_C(9223372036854775808) : UINT64_C(9223372036854775807);
    for (j = i; j < s.n; j++) {
        if (!over) {
            if (__builtin_mul_overflow(acc, (uint64_t)10, &acc) || __builtin_add_overflow(acc, (uint64_t)(s.p[j] - '0'), &acc) || acc > limit) over = 1;
        }
    }
    if (over) return 1;
    *out = neg ? (int64_t)((uint64_t)0 - acc) : (int64_t)acc;
    return 0;
}

/* int_str (R-CNV-2): the decimal digits of n, with a leading minus when negative. */
static inline rt_str rt_int_str(int64_t n) {
    char buf[24];
    int len = snprintf(buf, sizeof buf, "%lld", (long long)n);
    char* p;
    rt_str r = rt_str_new((size_t)len, &p);
    memcpy(p, buf, (size_t)len);
    return r;
}

/* True when fd was opened read-only (file_open_read): every write on it fails (R-IO-1). */
static inline int rt_fd_read_only(int64_t fd) {
    RT_SYS(RT_SYS_OTHER);
    return rt_os_fd_read_only((int)fd);
}

/* Appends at the end of the file; returns the count written, all of n. The file was opened in append mode
   (rt_file_open, rt_file_create), so the write appends and no position is read first (no lseek). A file opened
   read-only refuses a write with EBADF, which is the read-only guard (R-IO-1); an empty append still checks the
   flag, since it writes nothing. */
static inline int rt_file_append(int64_t h, rt_bytes b, int64_t off, int64_t n, int64_t* out) {
    int64_t done = 0;
    int fd = rt_h_fd(h);
    rt_bytes_chk(b, off, n);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; } /* a closed handle (lane 487): Failed, before any system call */
    if (n == 0 && rt_fd_read_only(fd)) return 1;
    while (done < n) {
        int64_t w = rt_os_write(fd, b.p + off + done, (size_t)(n - done));
        RT_SYS(RT_SYS_WRITE);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            return 1;
        }
        done += w;
    }
    rt_stat_copy((uint64_t)n);
    *out = n;
    return 0;
}

/* Vectored file append (B-2426): batches up to RT_OS_IOV_MAX non-empty slices per writev(2), advancing across partial
   writes without heap allocation. Checks read-only on empty writes and refuses stale handles before any syscall. */
#define RT_WRITEV_BATCH (RT_OS_IOV_MAX < 1024 ? RT_OS_IOV_MAX : 1024)
static inline int rt_file_writev(int64_t h, const rt_bytes* parts, int nparts, int64_t* out) {
    int fd = rt_h_fd(h);
    int i, idx = 0;
    int64_t off = 0, total = 0, done = 0;
    rt_os_iov iov[RT_WRITEV_BATCH];
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (nparts < 0 || (nparts > 0 && parts == NULL)) { rt_os_clear_err(); return 1; }
    for (i = 0; i < nparts; i++) {
        if (parts[i].n < 0 || (parts[i].n > 0 && parts[i].p == NULL)) { rt_os_clear_err(); return 1; }
        if (__builtin_add_overflow(total, parts[i].n, &total)) { rt_os_clear_err(); return 1; }
    }
    if (total == 0) {
        if (rt_fd_read_only(fd)) return 1;
        *out = 0;
        return 0;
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
        w = rt_os_file_writev(fd, iov, niov);
        RT_SYS(RT_SYS_WRITE);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            return 1;
        }
        if (w == 0) return 1;
        done += w;
        {
            int64_t rem = w;
            while (rem > 0 && idx < nparts) {
                int64_t avail = parts[idx].n - off;
                if (avail <= 0) {
                    idx++;
                    off = 0;
                    continue;
                }
                if (rem < avail) {
                    off += rem;
                    rem = 0;
                } else {
                    rem -= avail;
                    idx++;
                    off = 0;
                }
            }
        }
    }
    rt_stat_copy((uint64_t)done);
    *out = done;
    return 0;
}

/* The read fills [off, off + r) of the buffer, r the count read: the filled length becomes max(len, off + r). An
   error leaves the length unchanged (R-BYT-1, DESIGN 002 C). */
static inline int rt_file_read_at(int64_t h, int64_t pos, rt_bytes* b, int64_t off, int64_t n, int64_t* out) {
    int fd = rt_h_fd(h);
    rt_bytes_wchk(*b, off, n);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (pos < 0) return 1;
    if (n == 0) {
        *out = 0;
        return 0;
    }
    for (;;) {
        int64_t r = rt_os_pread(fd, b->p + off, (size_t)n, pos);
        RT_SYS(RT_SYS_PREAD);
        if (r >= 0) {
            rt_stat_copy((uint64_t)r);
            rt_bytes_wext(b, off, (int64_t)r);
            *out = r;
            return 0;
        }
        if (rt_os_err() != RT_OS_E_INTR) return 1;
    }
}

static inline int rt_file_sync(int64_t h) {
    int fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    for (;;) {
        int r;
        RT_SYS(RT_SYS_FSYNC);
        r = rt_os_sync(fd);
        if (r == 0 || rt_os_err() != RT_OS_E_INTR) return r;
    }
}

static inline int rt_file_size(int64_t h, int64_t* out) {
    int fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    RT_SYS(RT_SYS_OTHER);
    return rt_os_file_size(fd, out);
}

static inline int rt_file_truncate(int64_t h, int64_t size) {
    int fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (size < 0 || rt_fd_read_only(fd)) return 1;
    RT_SYS(RT_SYS_OTHER);
    return rt_os_truncate(fd, size);
}

/* Directories, names and metadata (lane 074). Each returns 0 (done) or 1 (failed; errno is the failing call's, or 0 when
   the failure has no OS cause). A path with an embedded NUL byte is refused before any call. */
/* mkdir -p: each level from the top is made (an existing directory is done); a file at the path is 1 (errno EEXIST),
   a file at a parent level is 1 (errno ENOTDIR). */
static inline int rt_dir_create(rt_str path) {
    char* cp;
    size_t i;
    int r = 0, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    for (i = 1; i < path.n && r == 0; i++) {
        if (cp[i] != '/') continue;
        cp[i] = 0;
        RT_SYS(RT_SYS_OTHER);
        r = rt_os_mkdir_parent(cp);
        cp[i] = '/';
    }
    if (r == 0) {
        RT_SYS(RT_SYS_OTHER);
        r = rt_os_mkdir(cp);
    }
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* fsync of a directory, so a rename or a create inside it is on stable storage (open, fsync, close). */
static inline int rt_dir_sync(rt_str path) {
    char* cp;
    int r, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    for (;;) {
        RT_SYS(RT_SYS_OPEN);
        RT_SYS(RT_SYS_FSYNC);
        RT_SYS(RT_SYS_CLOSE);
        r = rt_os_dir_sync(cp);
        if (r == 0 || rt_os_err() != RT_OS_E_INTR) break;
    }
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* The directory a path names a file in (lane 075): the text before the last '/', "/" when that text is empty and there is
   a slash, "." when there is no slash. The result points into `p` or at a literal. */
static inline rt_str rt_parent_of(rt_str p) {
    size_t i = p.n;
    rt_str r;
    r.h = NULL;
    while (i > 0 && p.p[i - 1] != '/') i--;
    if (i == 0) {
        r.p = ".";
        r.n = 1;
    } else if (i == 1) {
        r.p = "/";
        r.n = 1;
    } else {
        r.p = p.p;
        r.n = i - 1;
    }
    return r;
}

/* dir_lock: an exclusive, non-blocking lock on a directory, held by the File it returns until that File is closed (an
   unwind closes it too) or the process dies. A second holder is 1 with errno EWOULDBLOCK (Failed); a missing directory
   is 1 with ENOENT (NotFound). */
static inline int rt_dir_lock(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    fd = rt_os_dir_lock(cp);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_DIR_LOCK_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* file_rename: renames inside one directory, replacing `to`, then syncs that directory. The two paths must have the same
   parent text, else the call fails before any system call (errno 0, cause Failed). 1 after a successful rename means the
   directory sync failed: the rename has happened. */
static inline int rt_file_rename(rt_str from, rt_str to) {
    rt_str pf = rt_parent_of(from);
    rt_str pt = rt_parent_of(to);
    char* cf;
    char* ct;
    int r, e;
    if (rt_path_has_nul(from) || rt_path_has_nul(to) || pf.n != pt.n || memcmp(pf.p, pt.p, pf.n) != 0) {
        rt_os_clear_err();
        return 1;
    }
    cf = rt_cstr(from);
    ct = rt_cstr(to);
    RT_SYS(RT_SYS_OTHER);
    r = rt_os_rename(cf, ct);
    e = errno;
    rt_free_block(cf);
    rt_free_block(ct);
    errno = e;
    if (r != 0) return 1;
    return rt_dir_sync(pf);
}

/* file_replace: `path` holds exactly b[off, off + n) or its old contents. Writes `<path>.tmp` (created or emptied), all n
   bytes, fdatasync, close, rename onto `path`, then a sync of the directory. A failure before the rename leaves the
   temporary file (the next replace overwrites it) and `path` untouched. The bounds are those of file_append. */
static inline int rt_file_replace(rt_str path, rt_bytes b, int64_t off, int64_t n) {
    char* cp;
    char* tmp;
    int fd, e = 0, bad = 0;
    int64_t done = 0;
    rt_str dir;
    rt_bytes_chk(b, off, n);
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    dir = rt_parent_of(path);
    cp = rt_cstr(path);
    tmp = (char*)rt_alloc(path.n + 5);
    memcpy(tmp, path.p, path.n);
    memcpy(tmp + path.n, ".tmp", 5);
    fd = rt_os_open(tmp, RT_OS_OPEN_CREATE_PRIVATE);
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) {
        e = errno;
        bad = 1;
    } else {
        RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
        while (done < n) {
            int64_t w = rt_os_write(fd, b.p + off + done, (size_t)(n - done));
            RT_SYS(RT_SYS_WRITE);
            if (w < 0) {
                if (rt_os_err() == RT_OS_E_INTR) continue;
                e = errno;
                bad = 1;
                break;
            }
            done += w;
        }
        if (!bad) {
            rt_stat_copy((uint64_t)n);
            for (;;) {
                RT_SYS(RT_SYS_FSYNC);
                if (rt_os_sync(fd) == 0) break;
                if (rt_os_err() != RT_OS_E_INTR) {
                    e = errno;
                    bad = 1;
                    break;
                }
            }
        }
        RT_SYS(RT_SYS_CLOSE);
        rt_os_close(fd);
        if (!bad) {
            RT_SYS(RT_SYS_OTHER);
            if (rt_os_rename(tmp, cp) != 0) {
                e = errno;
                bad = 1;
            }
        }
    }
    rt_free_block(tmp);
    rt_free_block(cp);
    errno = e;
    if (bad) return 1;
    return rt_dir_sync(dir);
}

/* Removes a file. A missing file is done (0); a directory is 1 (EISDIR or EPERM). */
static inline int rt_file_unlink(rt_str path) {
    char* cp;
    int r, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    RT_SYS(RT_SYS_OTHER);
    r = rt_os_unlink(cp);
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* The modification time of a file, in milliseconds since the epoch (stat). */
static inline int rt_file_mtime(rt_str path, int64_t* out) {
    char* cp;
    int r, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    RT_SYS(RT_SYS_OTHER);
    r = rt_os_mtime_ms(cp, out);
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* Bytewise order of two names: memcmp over the common prefix, then the shorter one first (no locale collation). */
static inline int rt_name_cmp(const void* a, const void* b) {
    const rt_str* x = (const rt_str*)a;
    const rt_str* y = (const rt_str*)b;
    size_t m = x->n < y->n ? x->n : y->n;
    int c = m > 0 ? memcmp(x->p, y->p, m) : 0;
    if (c != 0) return c;
    return x->n < y->n ? -1 : (x->n > y->n ? 1 : 0);
}

/* The names held by rt_dir_list (each an rt_alloc block, the list itself too). */
static inline void rt_dir_names_free(rt_str* ents, size_t cnt) {
    size_t i;
    for (i = 0; i < cnt; i++) rt_free_block((void*)ents[i].p);
    if (ents != NULL) rt_free_block(ents);
}

/* The entries of a directory except . and .., sorted bytewise, in one new Bytes: for each name a two-byte big-endian
   length, then the name (an empty directory gives an empty buffer). 0 with *out, or 1: the directory cannot be opened or
   read (errno of the failing call), a name is longer than 65535 bytes, or the listing is above the Bytes limit (errno 0). */
static inline int rt_dir_list(rt_str path, rt_bytes* out) {
    char* cp;
    void* d;
    rt_str* ents = NULL;
    size_t cnt = 0, cap = 0, total = 0, i, off;
    const char* nm;
    rt_bytes b;
    int st = 0, r;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    RT_SYS(RT_SYS_OPEN);
    d = rt_os_dir_open(cp);
    {
        int e = errno;
        rt_free_block(cp);
        errno = e;
    }
    if (d == NULL) return 1;
    for (;;) {
        size_t ln;
        char* z;
        RT_SYS(RT_SYS_OTHER);
        r = rt_os_dir_next(d, &nm);
        if (r == 0) break;
        if (r < 0) {
            st = 1;
            break;
        }
        if (strcmp(nm, ".") == 0 || strcmp(nm, "..") == 0) continue;
        ln = strlen(nm);
        if (ln > 65535) {
            rt_os_clear_err();
            st = 1;
            break;
        }
        if (cnt == cap) {
            size_t nc = cap > 0 ? cap * 2 : 16;
            rt_str* ne = (rt_str*)rt_alloc(nc * sizeof *ne);
            if (cnt > 0) memcpy(ne, ents, cnt * sizeof *ne);
            if (ents != NULL) rt_free_block(ents);
            ents = ne;
            cap = nc;
        }
        z = (char*)rt_alloc(ln);
        memcpy(z, nm, ln);
        ents[cnt].p = z;
        ents[cnt].n = ln;
        ents[cnt].h = NULL;
        cnt++;
        total += 2 + ln;
    }
    rt_os_dir_close(d);
    if (st == 0 && total > (size_t)RT_BYTES_MAX) {
        rt_os_clear_err();
        st = 1;
    }
    if (st != 0) {
        int e = errno;
        rt_dir_names_free(ents, cnt);
        errno = e;
        return 1;
    }
    if (cnt > 1) qsort(ents, cnt, sizeof *ents, rt_name_cmp);
    b = rt_bytes_new((int64_t)total);
    off = 0;
    for (i = 0; i < cnt; i++) {
        size_t ln = ents[i].n;
        b.p[off] = (uint8_t)(ln >> 8);
        b.p[off + 1] = (uint8_t)(ln & 0xFF);
        memcpy(b.p + off + 2, ents[i].p, ln);
        off += 2 + ln;
    }
    rt_dir_names_free(ents, cnt);
    *out = b;
    return 0;
}

/* Closes a descriptor: wakes any riverflow waiting on it in ST_WFD (B-1788), removes any persistent reactor
   registration, clears its hints, bumps its 31-bit close generation, and closes the OS descriptor. */
static inline void rt_fd_close(int fd) {
    rt_fdent* ent;
    RT_SYS(RT_SYS_CLOSE);
    ent = rt_fd_at(fd);
    if (ent != NULL) {
        if (ent->task != 0) {
            int w = (int)ent->task - 1;
            ent->task = 0;
            if (w >= 0 && w < rt_ntasks && rt_tasks[w] != &rt_dead_task &&
                rt_tasks[w]->status == ST_WFD && rt_tasks[w]->wait_arg == fd) {
                rt_tasks[w]->fd_ready = 1;
                rt_enqueue(w);
            }
        }
        if (ent->ep_mode != 0 && rt_ep_fd >= 0) {
            rt_os_rx_forget(rt_ep_fd, fd);
        }
        ent->ep_mode = 0;
        ent->short_fd = 0;
        ent->gen = (ent->gen + 1u) & 0x7fffffffu;   /* 31 bits: a handle is never negative */
    }
    rt_os_close(fd);
}

/* close and the end of a `with`: the handle's descriptor is closed once. A stale handle (closed already, or its number taken by
   another file) closes nothing: the second close of a handle must not close what the number holds now (lane 487). */
static inline void rt_host_close(int64_t h) {
    int fd = rt_h_fd(h);
    if (fd >= 0) rt_fd_close(fd);
}

/* exit(code): the trace line, then the process ends with the code (the low eight bits, as a shell shows them). */
static inline void rt_host_exit(int64_t code) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    if (rt_tracing()) {
        rt_rf(&m, rt_cur);
        rt_b_str(&m, "exits with status ");
        rt_b_int(&m, code);
        rt_logbuf(&m);
    } else rt_untraced();
    rt_exit((int)code);
}

/* Lane 135 N4 (B-372): `net_deadline(ms)` sets the deadline of this riverflow's next socket wait, in milliseconds from the
   moment the wait starts (0 clears it); the wait is one suspend of tcp_accept, tcp_connect, tcp_read, tcp_write or
   tcp_sendfile. A wait that passes it ends and the retried call returns the IoError outcome (status 1), with a pending
   connect closed. A call that does not wait leaves the deadline set for the next wait. A deadline above 10^12 ms (about 31
   years) is 10^12 ms: the wait then adds at most 10^18 ns to the clock, which fits 64 bits (lane 369, B-1133). */
#define RT_NET_DEADLINE_MAX_MS 1000000000000
static inline void rt_net_deadline(int64_t ms) {
    rt_tasks[rt_cur]->dl_ms_next = ms > 0 ? (ms > RT_NET_DEADLINE_MAX_MS ? RT_NET_DEADLINE_MAX_MS : ms) : 0;
}

/* 1 when the wait this call is retrying ended by Context cancellation or deadline (flags cleared); sets ECANCELED or ETIMEDOUT. */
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
static inline int rt_ip4_of(rt_str host, uint32_t* addr_be) {
    char z[16];
    if (host.n < 7 || host.n > 15 || memchr(host.p, 0, host.n) != NULL) return 1;
    memcpy(z, host.p, host.n);
    z[host.n] = 0;
    return rt_os_ip4_parse(z, addr_be);
}

/* tcp_listen_at: a listener on the IPv4 address `host` (dotted-quad text), as rt_tcp_listen otherwise. A host that does not
   parse, or a port out of 0 to 65535, fails (status 1) with no descriptor opened. */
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
static inline int rt_tcp_peer_ip4(int64_t ch, int64_t* out) {
    int cfd = rt_h_fd(ch);
    int st;
    if (cfd < 0) { RT_OS_SET_STALE(); return 1; }
    st = rt_os_sock_peer_ip4(cfd, out);
    RT_SYS(RT_SYS_OTHER);
    return st != 0;
}

/* tcp_listener_port: the bound port of the listener `lfd` (0 to 65535; never 0 for a bound listener). As rt_tcp_peer_ip4. */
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
static inline int rt_tcp_connect(int64_t port, int64_t* out) {
    return rt_tcp_connect_at(rt_os_ip4_loopback(), port, out);
}

/* tcp_connect_to: as rt_tcp_connect_at, to the dotted-quad text `host`. The text is read on the first step only (the retry
   has the pending descriptor); a host that does not parse fails with no descriptor opened. */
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
/* The compiler lowers `bench f { rows }` to a function that calls __bench(0), runs a loop of N calls with __bench(2, x) after
   each call (an opaque sink: gcc may inline f but cannot hoist, fold or drop the call), and calls __bench(1, N). The region
   between start and stop is counted by rt_os_counters (user-space instructions, cycles; branch and cache misses with
   CAIMAN_BENCH_SET=full). Under callgrind the region is toggled by client requests. One line on stderr:
   @@BENCH n=<N> src=<counters|callgrind|wall> wall_ns=<ns> instr=<..> cycles=<..> branch_misses=<..> cache_misses=<..> cache_refs=<..> */
static int rt_bench_src = RT_OS_CTR_SRC_NONE;
static uint64_t rt_bench_t0 = 0;
#define RT_BENCH_KEEP(x) __asm__ volatile("" : : "r"(&(x)) : "memory")
static inline void rt_bench_start(void) {
    const char* set = getenv("CAIMAN_BENCH_SET");
    const char* off = getenv("CAIMAN_BENCH_NO_COUNTERS");
    rt_bench_src = rt_os_counters_open((off && off[0] == '1') ? RT_OS_CTRS_NOHW : (set && set[0] == 'f') ? RT_OS_CTRS_FULL : RT_OS_CTRS_BASIC);
    rt_bench_t0 = rt_os_clock_ns();
    rt_os_counters_start();
}
static inline void rt_bench_stop(int64_t n) {
    uint64_t c[RT_OS_CTR_N], t1;
    char buf[320];
    int len;
    rt_os_counters_stop(c);
    t1 = rt_os_clock_ns();
    rt_os_counters_close();
    len = snprintf(buf, sizeof buf, "@@BENCH n=%lld src=%s wall_ns=%llu instr=%llu cycles=%llu branch_misses=%llu cache_misses=%llu cache_refs=%llu\n",
                   (long long)n, rt_bench_src == RT_OS_CTR_SRC_HW ? "counters" : rt_bench_src == RT_OS_CTR_SRC_CALLGRIND ? "callgrind" : "wall",
                   (unsigned long long)(t1 - rt_bench_t0), (unsigned long long)c[RT_OS_CTR_INSTR], (unsigned long long)c[RT_OS_CTR_CYCLES],
                   (unsigned long long)c[RT_OS_CTR_BRANCH_MISS], (unsigned long long)c[RT_OS_CTR_CACHE_MISS], (unsigned long long)c[RT_OS_CTR_CACHE_REF]);
    if (len > 0 && rt_os_write(2, buf, (size_t)len) < 0) { /* nothing to report it to */ }
}
/* One step of riverflow `me`: run its frames until it suspends, finishes, or is unwound. */
/* Recursion of a function that cannot suspend runs on the C stack (decision 22.3 as amended by 103.60). The program runs on one
   stack of CAIMAN_STACK_MB megabytes (default 128, or the `stack_mb` number of the entry package's manifest, which the compiler
   passes as a #define ahead of this text; the environment variable overrides both); a recursive plain function compares its
   frame address with rt_stack_limit on entry (about three instructions) and fails with an explicit error before the stack
   is gone. */
#ifndef RT_STACK_MB_DEFAULT
#define RT_STACK_MB_DEFAULT 128
#endif
#define RT_STACK_RESERVE (256 * 1024) /* below the limit: room for the runtime and the C library while the error is reported */
#define RT_STACK_FALLBACK (4 * 1024 * 1024) /* when the big stack could not be made: stay inside a usual 8 MiB main stack */
static char* rt_stack_limit;
__attribute__((noinline, cold, noreturn, unused)) static void rt_deep(const char* fn) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    rt_b_str(&m, "recursion too deep in `");
    rt_b_str(&m, fn);
    rt_b_str(&m, "` (stack exhausted; CAIMAN_STACK_MB raises it)");
    rt_fail_b(&m);
    rt_exit(1);
    for (;;) {}
}
#define RT_STACK_CHECK(fn) do { if (__builtin_expect((char*)__builtin_frame_address(0) < rt_stack_limit, 0)) rt_deep(fn); } while (0)

/* Lane 285: the lowest frame of the run of frames under the top that wait in direct calls (a negative state), from top b. */
static inline __attribute__((noinline)) int rt_chain_base(rt_task* t, int b) {
    while (b > 0 && t->frames[b - 1]->state < 0) b--;
    return b;
}

static inline int rt_run_task(int me) {
    rt_task* t = rt_tasks[me];
    if (rt_forced(me)) {
        /* Lane 522 (B-1209): a riverflow cancelled before its first step holds a frame that never ran its state-0 prologue,
           which is what registers the frame's resource parameters for unwinding. The frame registers them here, so each one's
           on_unwind runs (a host resource closes its descriptor) as at a cancel after the first step. */
        if (t->nframes == 1 && t->frames[0]->state == 0) rt_frame_enter(t->frames[0]);
        rt_begin_unwind();
    }
    for (;;) {
        rt_fhdr* top;
        int r, b, n;
        /* An on_unwind whose deadline runs out longjmps back here; its frames are gone and the next one starts. Only an
           unwinding riverflow can be abandoned (rt_tick), so no other step pays for the jump buffer. */
        if (t->unwinding) (void)setjmp(rt_abandon_jb);
        /* Lane 285: a frame with a negative state waits on the frame above it in a direct call. The lowest frame of such a
           run is resumed, and it calls its callee's step again, down to the frame that suspended; so a task step is one
           dispatch, and a frame that returns is the top one (every frame above it returned to it directly). A riverflow
           with one frame pays one compare; the walk is out of line, so the step loop keeps its
           registers (K3). */
        n = t->nframes;
        if (__builtin_expect(n == 1, 1)) {
            b = 0;
        } else if (n > 1) {
            b = rt_chain_base(t, n - 1);
        } else {
            if (!t->unwinding) return STEP_FINISHED;
            if (t->has_budget && t->budget <= 0) rt_abandon_log();
            if (rt_next_unwind(t)) continue;
            return STEP_FINISHED;
        }
        top = t->frames[b];
        rt_st_steps++;
        r = rt_step_dispatch(top);
        if (r == RT_CALL || r == RT_UNWOUND) continue;
        if (r == RT_RET) {
            t->nframes--;
            if (t->nframes == 0) {
                if (!t->unwinding) {
                    t->result = rt_alloc(top->retsz);
                    memcpy(t->result, top->ret, top->retsz);
                    t->resultsz = top->retsz;
                    t->has_result = 1;
                    rt_frame_free(top);
                    return STEP_FINISHED;
                }
                rt_frame_free(top);
                continue;
            }
            /* The caller reads this frame's result and frees it. */
            continue;
        }
        if (r == RT_SUSP) return STEP_SUSPENDED;
        return STEP_FINISHED;
    }
}

/* A finished riverflow (lane 134): the main one ends the program (every riverflow still unfinished is abandoned, in
   number order); any other frees its local channels, lets go of the branches of a race it was cancelled in, wakes the
   riverflow waiting on it (before its record is reclaimed: the waiter field is in the record) and frees what it owns, its
   record too when it was detached; then the next riverflow runs. */
static inline void rt_finish(int id) {
    rt_task* t = rt_tasks[id];
    rt_buf m;
    t->status = ST_DONE;
    memset(&m, 0, sizeof m);
    if (rt_tracing()) {
        rt_rf(&m, id);
        rt_b_str(&m, !t->unwinding ? "finishes" : t->failed ? "finishes after failure" : "finishes after cancellation");
        rt_logbuf(&m);
    } else rt_untraced();
    if (id == 0) {
        int i, n = 0;
        rt_numslot* a = (rt_numslot*)malloc(sizeof(rt_numslot) * (size_t)(rt_ntasks > 0 ? rt_ntasks : 1));
        if (a == NULL) rt_fail_s("out of memory");
        for (i = 1; i < rt_ntasks; i++) {
            if (rt_tasks[i]->status != ST_DONE) {
                a[n].num = rt_tasks[i]->num;
                a[n].slot = i;
                n++;
            }
        }
        qsort(a, (size_t)n, sizeof *a, rt_cmp_numslot); /* the interpreter's order: by riverflow number, not by slot */
        for (i = 0; i < n; i++) {
            rt_buf b;
            memset(&b, 0, sizeof b);
            rt_tasks[a[i].slot]->status = ST_DONE;
            if (rt_tracing()) {
                rt_rf(&b, a[i].slot);
                rt_b_str(&b, "abandoned at exit");
                rt_logbuf(&b);
            } else rt_untraced();
        }
        free(a);
        rt_halted = 1;
    } else {
        if (rt_woken_now() >= 0) rt_slot_hand_on(rt_woken_now()); /* lane 470 (B-838): a woken sender that finishes without sending passes its slot on */
        rt_reclaim_chans(t);
        rt_release_held(t); /* lane 492: the counted channels named by this riverflow's spawn arguments; after the slot hand-on above, which may name one */
        if (t->race_active) {
            int k;
            /* Cancelled inside a race: its branches are no longer kept until exit; a finished one is freed, a running one
               when it finishes. */
            for (k = 0; k < t->race_n; k++) {
                int s = t->race_ids[k];
                if (rt_tasks[s] == &rt_dead_task) continue;
                if (rt_tasks[s]->status == ST_DONE) rt_reclaim_all(s);
                else rt_tasks[s]->detached = 1;
            }
        }
        rt_wake_done(id);
        if (t->detached) rt_reclaim_all(id);
        else rt_reclaim_parts(t);
        rt_dispatch(id);
    }
}

/* Process setup, run before main. stdout is line-buffered, so each print or trace line reaches a pipe as
   soon as it is written (a reader waiting for a READY line does not block). SIGTERM ends the process with
   status 0 (the clean stop of the broker, broker/FINDINGS.md). The handler writes the stats line and the stats record
   when they are asked for (write, open, getrusage and close; no allocation and no lock) and then calls rt_os_exit_now,
   which is async-signal-safe; it does not sync files, so a program must sync what it needs before the signal.
   In an AddressSanitizer build (gcc defines __SANITIZE_ADDRESS__; whether clang's ASan does is unverified here, and without the macro a build is unchanged) the
   leak check that _exit would skip (B-472) runs, but not in the handler (B-1147, lane 393): the check takes the allocator
   lock, which a signal that lands inside malloc or free holds, so it is not async-signal-safe. The handler writes the stats,
   records the request (rt_term_pending), arms the guard (rt_lsan_guard_ms, 3 seconds: the time the program may take to
   reach a safe point) and returns. RT_TERM_POINT, at the top of the scheduler loop (rt_main) and after an interrupted wait
   (rt_poll_fds), calls rt_term_safe_point: ordinary code, with no allocator lock held, which re-arms the guard for the check
   itself (RT_LSAN_CHECK_MS, 30 seconds), runs __lsan_do_leak_check (in rt_term_check, which first spills the callee-saved
   registers, 461v FINDING P1) and ends the process with status 0. Every Caiman block stays reachable from rt_blocks until
   rt_exit, so the check finds raw malloc memory that nothing points to, not Caiman blocks. A second SIGTERM while one is pending is absorbed. An AddressSanitizer build runs the scheduler on a thread of its own
   (rt_os_run_on_stack), and that function blocks SIGTERM on the main thread, which waits in the join, so a SIGTERM from outside
   is delivered to the scheduler thread: the handler runs there and a wait in epoll_wait or poll returns EINTR into the safe point
   (lane 461, 393v FINDING P1). A program that never reaches a safe point (one long plain
   function) ends at the guard (rt_on_guard: one line on stderr, status 0, no leak report). A plain build has no safe point
   (RT_TERM_POINT is empty) and the handler ends the process at once.
   runtime/tests/test_sigterm_lsan.c runs the cases 200 times. */
#if RT_ASAN
void __lsan_do_leak_check(void);
#define RT_LSAN_CHECK_MS 30000u
static volatile unsigned rt_lsan_guard_ms = 3000;
static volatile int rt_term_pending = 0;
/* inline: the split C build (cgen split_runtime) reads a plain `static` line as a global */
static inline void rt_on_guard(int sig) {
    static const char msg[] = "caiman: leak check cut at the guard, no leak report\n";
    (void)sig;
    if (rt_os_write(2, msg, sizeof msg - 1) < 0) { /* nothing to report it to */ }
    rt_os_exit_now(0);
}
/* The check itself (lane 461 fix round 461b, 461v FINDING P1). It runs on the thread it scans, and LeakSanitizer misses a
   block that only a callee-saved register of that thread holds (rt_poll_fds keeps pf in r14 across the safe point), so the
   check would report a live block as a leak. __builtin_unwind_init makes this function save every callee-saved register in
   its own frame, which the scan covers as stack. It has to sit in a function that is not inlined: in an inlined one the
   registers stay in the caller and nothing is spilled. It has no `// core:` entry: its cost is that of rt_term_safe_point, which
   calls it (the entry of a new function would need a baseline in bench/core_baselines.json, which only core_map.py writes). */
__attribute__((noinline, cold)) static void rt_term_check(void) {
    __builtin_unwind_init();
    rt_os_arm_exit_guard(RT_LSAN_CHECK_MS, rt_on_guard);
    __lsan_do_leak_check();
    rt_os_exit_now(0);
}
static inline void rt_term_safe_point(void) {
    if (!rt_term_pending) return;
    rt_term_check();
}
#endif
static inline void rt_on_sigterm(int sig) {
    (void)sig;
#if RT_ASAN
    if (rt_term_pending) return; /* a second request while the first waits for its safe point */
    rt_term_pending = 1;
#endif
    rt_stats_report(rt_stats_on);
#if RT_ASAN
    rt_os_arm_exit_guard(rt_lsan_guard_ms, rt_on_guard); /* unblocks SIGALRM (the guard must fire even when this signal came out of the profiler's SIGALRM handler), then one timer */
#else
    rt_os_exit_now(0);
#endif
}
static inline void rt_on_drain_guard(int sig) {
    static const char msg[] = "caiman: sigterm drain timed out at guard\n";
    (void)sig;
    if (rt_os_write(2, msg, sizeof msg - 1) < 0) { /* nothing to report it to */ }
    rt_os_exit_now(0);
}

static inline int rt_term_waiting(void) {
    if (rt_drain_active && rt_drain_phase < 2 && rt_term_fd >= 0) {
        if (rt_drain_ev_chan >= 0 && rt_chans != NULL && rt_drain_ev_chan < rt_nchans &&
            rt_chans[rt_drain_ev_chan] != &rt_dead_chan) {
            rt_chan* dc = rt_chans[rt_drain_ev_chan];
            if (dc->rw_head >= 0 || dc->sel_rw.head != NULL) return 1;
        }
        if (rt_cancel_tab != NULL) {
            int as = rt_cancel_lookup(rt_drain_accept_cancel);
            int is = rt_cancel_lookup(rt_drain_inflight_cancel);
            if ((as > 0 && rt_cancel_tab[as].waiter_head >= 0) ||
                (is > 0 && rt_cancel_tab[is].waiter_head >= 0)) return 1;
        }
    }
    return rt_term_fd >= 0 && !rt_term_delivered &&
           rt_term_chan >= 0 && rt_chans != NULL && rt_term_chan < rt_nchans &&
           rt_chans[rt_term_chan] != &rt_dead_chan &&
           rt_chans[rt_term_chan]->rw_head >= 0;
}

static inline void rt_drain_push_ev(int64_t ev) {
    if (rt_drain_ev_chan >= 0 && rt_chans != NULL && rt_drain_ev_chan < rt_nchans &&
        rt_chans[rt_drain_ev_chan] != &rt_dead_chan) {
        (void)rt_chan_send(rt_drain_ev_chan, &ev);
    }
}

static inline void rt_drain_to_draining(int sig, int64_t grace_ms) {
    uint64_t now, add_ns, dl;
    int64_t gms;
    if (!rt_drain_active || rt_drain_phase != 0) return;
    gms = grace_ms > 0 ? (grace_ms > 3600000 ? 3600000 : grace_ms) : 0;
    now = rt_dl_clock_ns();
    add_ns = (uint64_t)gms * 1000000ull;
    dl = __builtin_add_overflow(now, add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
    rt_drain_phase = 1;
    rt_drain_sig = sig;
    rt_drain_dl_ns = dl;
    if (!rt_seeded) {
        rt_os_arm_exit_guard((unsigned)(gms + 1000), rt_on_drain_guard);
        rt_drain_guard_armed = 1;
    }
    if (rt_drain_accept_cancel > 0) rt_cancel_fire(rt_drain_accept_cancel);
    rt_drain_push_ev(1);
}

static inline void rt_drain_to_stopped(int sig) {
    if (!rt_drain_active || rt_drain_phase >= 2) return;
    rt_drain_phase = 2;
    rt_drain_sig = sig;
    rt_drain_dl_ns = 0;
    if (rt_drain_accept_cancel > 0) rt_cancel_fire(rt_drain_accept_cancel);
    if (rt_drain_inflight_cancel > 0) rt_cancel_fire(rt_drain_inflight_cancel);
    rt_drain_push_ev(2);
    if (rt_term_fd >= 0) {
        if (rt_term_ep_reg && rt_ep_fd >= 0) {
            rt_os_rx_forget(rt_ep_fd, rt_term_fd);
            rt_term_ep_reg = 0;
        }
        rt_os_term_close(rt_term_fd);
        rt_term_fd = -1;
    }
}

static inline void rt_drain_fire_sig(int sig) {
    if (!rt_drain_active) return;
    if (rt_drain_phase == 0) {
        rt_drain_to_draining(sig, rt_drain_grace_ms);
    } else if (rt_drain_phase == 1) {
        rt_drain_to_stopped(sig);
    }
}

/* Consumes SIGTERM/SIGINT from rt_term_fd; routes to B-2395 two-phase drain when active, else legacy B-2412 single-shot channel. */
static inline void rt_term_on_ready(void) {
    int sig_got;
    int64_t sig15 = 15;
    if (rt_term_fd < 0) return;
    sig_got = rt_os_term_consume(rt_term_fd);
    if (sig_got == 0) return;
    if (rt_drain_active) {
        rt_drain_fire_sig(sig_got);
        return;
    }
    if (rt_term_delivered) return;
    rt_term_delivered = 1;
    if (rt_term_ep_reg && rt_ep_fd >= 0) {
        rt_os_rx_forget(rt_ep_fd, rt_term_fd);
        rt_term_ep_reg = 0;
    }
    rt_os_term_close(rt_term_fd);
    rt_term_fd = -1;
    rt_os_arm_exit_guard((unsigned)(rt_term_drain_ms + 1000), rt_on_drain_guard);
    if (rt_term_chan >= 0 && rt_chans != NULL && rt_term_chan < rt_nchans &&
        rt_chans[rt_term_chan] != &rt_dead_chan) {
        rt_chan* c = rt_chans[rt_term_chan];
        if ((int64_t)c->count < c->cap) rt_chan_push(c, &sig15);
    }
}

static inline int rt_drain_install(int64_t grace_ms) {
    int64_t gms, ac, ic;
    int fd, ch;
    if (grace_ms < 0) return -1;
    gms = grace_ms > 3600000 ? 3600000 : grace_ms;
    if (rt_drain_active) {
        rt_drain_grace_ms = gms;
        return 1;
    }
    ac = rt_cancel_new(0);
    ic = rt_cancel_new(0);
    if (ac <= 0 || ic <= 0) {
        if (ac > 0) rt_cancel_release(ac);
        if (ic > 0) rt_cancel_release(ic);
        return -1;
    }
    fd = rt_os_term_open();
    if (fd < 0 && !rt_seeded) {
        rt_cancel_release(ac);
        rt_cancel_release(ic);
        return -1;
    }
    ch = rt_chan_new(4, POL_DROPOLDEST, sizeof(int64_t), 0, NULL);
    rt_chans[ch]->seeded = 0; /* internal drain event channel delivers immediately without perturbing rt_sim_rng */
    rt_drain_accept_cancel = ac;
    rt_drain_inflight_cancel = ic;
    rt_drain_ev_chan = ch;
    rt_drain_phase = 0;
    rt_drain_sig = 0;
    rt_drain_dl_ns = 0;
    rt_drain_grace_ms = gms;
    rt_drain_guard_armed = 0;
    rt_term_delivered = 0;
    rt_term_ep_reg = 0;
    rt_term_fd = fd;
    rt_drain_active = 1;
    return 1;
}

static inline void rt_drain_trigger(int64_t grace_ms) {
    int64_t g;
    if (!rt_drain_active) return;
    g = grace_ms >= 0 ? (grace_ms > 3600000 ? 3600000 : grace_ms) : rt_drain_grace_ms;
    if (rt_drain_phase == 0) rt_drain_to_draining(0, g);
}

static inline void rt_drain_cleanup(void) {
    if (rt_drain_guard_armed) {
        rt_os_disarm_exit_guard();
        rt_drain_guard_armed = 0;
    }
    if (rt_drain_active) {
        rt_drain_active = 0;
        rt_drain_phase = 0;
        rt_drain_sig = 0;
        rt_drain_dl_ns = 0;
        if (rt_drain_accept_cancel > 0) {
            rt_cancel_release(rt_drain_accept_cancel);
            rt_drain_accept_cancel = 0;
        }
        if (rt_drain_inflight_cancel > 0) {
            rt_cancel_release(rt_drain_inflight_cancel);
            rt_drain_inflight_cancel = 0;
        }
        if (rt_drain_ev_chan >= 0 && rt_chans != NULL && rt_drain_ev_chan < rt_nchans &&
            rt_chans[rt_drain_ev_chan] != &rt_dead_chan) {
            rt_chan* c = rt_chans[rt_drain_ev_chan];
            c->sw_head = c->sw_tail = c->rw_head = c->rw_tail = -1;
            c->sel_rw.head = c->sel_rw.tail = c->sel_sw.head = c->sel_sw.tail = NULL;
            if (c->buf != NULL) rt_free_block(c->buf);
            if (c->vis != NULL) rt_free_block(c->vis);
            rt_free_block(c);
            rt_chans[rt_drain_ev_chan] = &rt_dead_chan;
        }
        rt_drain_ev_chan = -1;
    }
    if (rt_term_fd >= 0) {
        if (rt_term_ep_reg && rt_ep_fd >= 0) {
            rt_os_rx_forget(rt_ep_fd, rt_term_fd);
            rt_term_ep_reg = 0;
        }
        rt_os_term_close(rt_term_fd);
        rt_term_fd = -1;
    }
    rt_cancel_tab_release();
    rt_sim_drain_reset();
}

/* Program-visible SIGTERM drain channel (B-2412). Programs that never call this keep rt_on_sigterm unchanged. */
static inline int rt_term_signal_with_drain(int64_t drain_ms) {
    if (drain_ms >= 0) rt_term_drain_ms = drain_ms > 3600000 ? 3600000 : drain_ms;
    if (rt_term_chan >= 0) return rt_term_chan;
    rt_term_chan = rt_chan_new(1, POL_BLOCK, sizeof(int64_t), 0, NULL);
    rt_term_delivered = 0;
    rt_term_ep_reg = 0;
    rt_term_fd = rt_os_term_open();
    return rt_term_chan;
}

static inline int rt_term_signal(void) {
    return rt_term_signal_with_drain(25000);
}

static inline void rt_term_cleanup(void) {
    int i;
    rt_drain_cleanup();
    for (i = 0; i < rt_ntasks; i++) {
        if (rt_tasks[i] != &rt_dead_task && rt_tasks[i]->ctx_stk != NULL) {
            rt_free_block(rt_tasks[i]->ctx_stk);
            rt_tasks[i]->ctx_stk = NULL;
            rt_tasks[i]->ctx_depth = 0;
            rt_tasks[i]->ctx_cap = 0;
        }
    }
}

static inline void rt_init_process(void) {
    const char* tm = getenv("CAIMAN_TRACE");
    rt_stdin_ok = rt_os_sanitize_stdin();
    (void)rt_fd_cap_get();
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (tm != NULL && strcmp(tm, "off") == 0) rt_trace_mode = 0;
    if (tm != NULL && strcmp(tm, "stderr") == 0) rt_trace_mode = 2;
    if (tm != NULL && (strcmp(tm, "on") == 0 || strcmp(tm, "stdout") == 0)) rt_trace_mode = 1;
    {
        /* Lane 077: CAIMAN_SEED=<decimal u64> runs the interpreter's seeded model (rt_sim_init); the whole trace goes to stdout, as the
           interpreter's --seed prints it, unless CAIMAN_TRACE says otherwise. Anything else is refused before main runs. */
        const char* sd = getenv("CAIMAN_SEED");
        if (sd != NULL) {
            uint64_t seed = 0;
            if (!rt_sim_parse_seed(sd, &seed)) {
                fprintf(stderr, "error: CAIMAN_SEED expects a number, got %s\n", sd);
                exit(2);
            }
            rt_sim_init(seed);
            rt_dl_virt_clock = rt_sim_dl_clock_ns;
            if (tm == NULL) rt_trace_mode = 1;
        }
    }
    {
        const char* st = getenv("CAIMAN_STATS");
        const char* sj = getenv("CAIMAN_STATS_JSON"); /* the stats record's path (lane 209, docs/spec/STATS_JSON.md) */
        size_t k = sj != NULL ? strlen(sj) : 0;
        if (st != NULL && strcmp(st, "1") == 0) rt_stats_on = 1;
        if (k >= sizeof rt_stats_json_path) fprintf(stderr, "warning: CAIMAN_STATS_JSON is longer than %d bytes: no stats record\n", (int)sizeof rt_stats_json_path - 1);
        else if (k > 0) memcpy(rt_stats_json_path, sj, k + 1);
    }
    rt_crc_select();
    rt_os_on_term(rt_on_sigterm);
    rt_os_ignore_broken_pipe(); /* a closed peer must be an Err, not a signal (a send may not be able to say so itself) */
}

static inline int rt_main(rt_fhdr* root) {
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
    (void)rt_serial_ctr; /* read by the serial of each resource (MkRecord); a program may build none */
    rt_buf m;
    memset(&m, 0, sizeof m);
    t->name = "main";
    t->status = ST_READY;
    t->dl_heap_idx = -1;
    t->uring_slot = -1;
    t->num = 0;
    t->jw = -1;
    t->cwait_slot = -1;
    t->cwait_prev = -1;
    t->cwait_next = -1;
    t->sel_winner = -1;
    t->sel_after_arm = -1;
    t->sel_ctx_arm = -1;
    t->sel_ctx_dl_ns = 0;
    rt_push_frame(t, root);
    rt_add_task(t);
    rt_cur = 0;
    if (rt_tracing()) {
        rt_rf(&m, 0);
        rt_b_str(&m, "runs");
        rt_logbuf(&m);
    } else rt_untraced();
    /* Lane 284 (F1): a riverflow other than main failed; rt_fail_b logged it and jumped here. It unwinds like a cancelled riverflow
       (the on_unwind of its resource bindings, its frames freed), marked failed, and finishes when the unwind is done (rt_finish).
       rt_run_task calls setjmp too, so gcc never inlines it here: this loop stays a call per step. */
    rt_fail_armed = 1;
    if (setjmp(rt_fail_jb)) {
        /* rt_fail_b already set failed = 1 and ran rt_begin_unwind() + rt_pclean_drain() before longjmp popped C stack frames. */
    }
    while (!rt_halted) {
        int me = rt_cur;
        RT_TERM_POINT(); /* AddressSanitizer builds only: a SIGTERM waiting for its leak check (B-1147) */
        if (rt_run_task(me) == STEP_FINISHED) rt_finish(me);
    }
    if (rt_error) {
        fprintf(stderr, "error: deadlock: every unfinished riverflow is blocked\n");
        rt_exit(1);
    }
    rt_exit(0);
    return 0;
}

/* rt_main on a stack of the configured budget; the limit is set from the frame address where the program starts. */
static inline size_t rt_stack_bytes(void) {
    const char* e = getenv("CAIMAN_STACK_MB");
    long mb = RT_STACK_MB_DEFAULT;
    if (e != NULL && atol(e) > 0) mb = atol(e);
    return (size_t)mb * 1024 * 1024;
}
static int rt_big_ret;
/* Lane 256: with CAIMAN_TRACE on (stdout or stderr) one line on stderr says which stack the program runs on, so the silent
   fallback is visible; the quiet default and CAIMAN_TRACE=off print nothing, and stdout never changes. */
static inline void rt_stack_note(size_t bytes, const char* path) {
    if (rt_tracing()) fprintf(stderr, "trace: stack %lu MiB (%s)\n", (unsigned long)(bytes / (1024 * 1024)), path);
}
static inline void rt_big_run(void* root) {
    size_t b = rt_stack_bytes();
    rt_stack_limit = (char*)__builtin_frame_address(0) - (b - RT_STACK_RESERVE - 4096);
    rt_stack_note(b, "big");
    rt_big_ret = rt_main((rt_fhdr*)root);
}
static inline int rt_main_big(rt_fhdr* root) {
    if (rt_os_run_on_stack(rt_stack_bytes(), rt_big_run, root) != 0) {
        rt_stack_limit = (char*)__builtin_frame_address(0) - RT_STACK_FALLBACK;
        rt_stack_note(RT_STACK_FALLBACK, "fallback");
        rt_big_ret = rt_main(root);
    }
    return rt_big_ret;
}

/* Lane 528 (B-473, DECISIONS 117.528): at exit, when no channel record is left (every used slot of rt_chans is the dead sentinel), the three
   tables the channels lived in are freed: the slot table rt_chans and its free list rt_cfree (the first channel of a program allocates them)
   and the tombstone table rt_dead_tab (the first creator-finish reclaim allocates it). Without it a test unit whose channels are all freed
   still measures 2 or 3 live blocks, and a program leaves 3 more than its channel-free twin. A program that still holds a channel record
   keeps its tables and its numbers. rt_exit calls it after the profiler's final write (the one exit-time reader of the tables) and before
   every report that counts blocks. The pointers are cleared before the first free, so a re-entry of rt_exit (the debug heap's bad-free path)
   finds nothing to free, and a second call does nothing; rt_capchans and rt_dead_cap keep their values (they print as chan_cap and dead_cap);
   rt_nchans is cleared too, so a loop over the used slots reads no slot. Nothing makes a channel after it: the process ends. Not
   async-signal-safe: the SIGTERM handler does not call it. */
#define RT_HAS_SYNCX_CLEANUP 1
static void (*rt_syncx_cleanup_fn)(void) = NULL;

static inline void rt_chan_tables_release(void) {
    rt_chan** chans;
    int* cfree;
    rt_dead_info* dead;
    int k;
    rt_drain_cleanup();
    if (rt_syncx_cleanup_fn != NULL) rt_syncx_cleanup_fn();
    if (rt_chans == NULL) return;
    for (k = 0; k < rt_nchans; k++)
        if (rt_chans[k] != &rt_dead_chan) return;
    chans = rt_chans;
    cfree = rt_cfree;
    dead = rt_dead_tab;
    rt_chans = NULL;
    rt_cfree = NULL;
    rt_dead_tab = NULL;
    rt_nchans = 0;
    rt_free_block(chans);
    if (cfree != NULL) rt_free_block(cfree);
    if (dead != NULL) rt_free_block(dead);
}
