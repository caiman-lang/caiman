// area: os/macos/sys: process, signals, clock, sampling timer, error kinds (POSIX.1-2008 plus Darwin)
// Part of the embedded C runtime (runtime/os/macos/index.h lists the order). Lines starting with // are not embedded.
// The macos implementation of rt_os: the portable platform's calls (lane 025), built with the Darwin names visible.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <time.h>
#include <unistd.h>
#include <sys/types.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <dirent.h>
#include <sys/socket.h>
#include <sys/event.h>
#include <sys/sysctl.h>
#include <limits.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#define RT_OS_NAME "macos"
typedef void (*rt_os_sig_fn)(int);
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
static inline int rt_os_is_canceled_err(int e) { return e == ECANCELED; }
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
/* Runs fn(arg) on a new stack of `bytes` bytes and returns 0 when fn has returned, or -1 when no such stack could be made (nothing
   ran: the caller runs fn on the current stack). POSIX.1-2008 has no stack switch on one thread (ucontext was removed from it), so
   this layer runs fn on a thread with a stack size; the cost is that the C library takes its multithreaded paths for blocking calls
   (about 17 instructions each, lane 063). The Linux layer switches stacks on the same thread. */
static void (*rt_os_stack_fn)(void*);
static void* rt_os_stack_arg;
/* Why the caller blocks SIGTERM and SIGUSR1 (lane 461, 393v FINDING P1; the same idea as in the Linux layer, here in every build:
   the Linux layer runs fn on the same thread unless AddressSanitizer is on, this one always runs it on a thread): the calling
   thread blocks both signals before the create and restores its mask after the join, and the new thread unblocks them first
   thing, so a signal from outside reaches the thread that runs fn, which owns the state the handlers read and write (the
   scheduler's stop flag, the stats), and not the one asleep in the join. A signal before the unblock stays pending for the
   process. SIGALRM stays unmasked on purpose: the exit guard must fire even when the worker is stuck. A signal the caller had
   blocked already stays blocked in both threads. */
static sigset_t rt_os_unmask; /* the signals this call blocked (not blocked before), set before the create, read by the new thread */
static inline void* rt_os_stack_tramp(void* unused) {
    (void)unused;
    pthread_sigmask(SIG_UNBLOCK, &rt_os_unmask, NULL);
    rt_os_stack_fn(rt_os_stack_arg);
    return NULL;
}
static inline int rt_os_run_on_stack(size_t bytes, void (*fn)(void*), void* arg) {
    pthread_attr_t at;
    pthread_t th;
    int ok;
    sigset_t blk, old;
    if (pthread_attr_init(&at) != 0) return -1;
    if (pthread_attr_setstacksize(&at, bytes) != 0) {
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
    pthread_sigmask(SIG_SETMASK, &old, NULL); /* also on a failed create: the caller runs fn itself, with the signals as they were */
    return ok ? 0 : -1;
}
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
/* Here there is no per-call way to suppress the signal (no MSG_NOSIGNAL), so the process ignores it. */
static inline void rt_os_ignore_broken_pipe(void) { signal(SIGPIPE, SIG_IGN); }
static inline void rt_os_exit_now(int code) { _exit(code); }
/* Raises RLIMIT_NOFILE soft limit up to min(rlim_max, kern.maxfilesperproc, max_cap), falling back to OPEN_MAX if needed. */
static inline int rt_os_fd_cap_init(int max_cap) {
    struct rlimit rl;
    rlim_t cap_u = (rlim_t)(max_cap > 64 ? max_cap : 64);
    rlim_t target, eff;
    if (getrlimit(RLIMIT_NOFILE, &rl) != 0) return cap_u < 1024 ? (int)cap_u : 1024;
    target = cap_u;
    if (rl.rlim_max != RLIM_INFINITY && rl.rlim_max < target) target = rl.rlim_max;
    if (rl.rlim_max == RLIM_INFINITY) {
        int kmax = 0;
        size_t klen = sizeof kmax;
        if (sysctlbyname("kern.maxfilesperproc", &kmax, &klen, NULL, 0) == 0 && kmax > 0) {
            if (target > (rlim_t)kmax) target = (rlim_t)kmax;
        }
#ifdef OPEN_MAX
        else if (target > (rlim_t)OPEN_MAX) target = (rlim_t)OPEN_MAX;
#endif
    }
    if (rl.rlim_cur != RLIM_INFINITY && rl.rlim_cur < target) {
        struct rlimit nr = rl;
        nr.rlim_cur = target;
        if (setrlimit(RLIMIT_NOFILE, &nr) != 0) {
#ifdef OPEN_MAX
            if (target > (rlim_t)OPEN_MAX && rl.rlim_cur < (rlim_t)OPEN_MAX) {
                nr.rlim_cur = (rlim_t)OPEN_MAX;
                (void)setrlimit(RLIMIT_NOFILE, &nr);
            }
#endif
        }
        (void)getrlimit(RLIMIT_NOFILE, &rl);
    }
    eff = rl.rlim_cur;
    if (eff == RLIM_INFINITY || eff > cap_u) eff = cap_u;
    if (eff < 64) eff = 64;
    return (int)eff;
}
/* Non-polling SIGTERM/SIGINT descriptor (B-2412, B-2395): kqueue EVFILT_SIGNAL on macOS. */
static inline int rt_os_term_open(void) {
    int kq = kqueue();
    struct kevent kev[2];
    if (kq < 0) return -1;
    fcntl(kq, F_SETFD, FD_CLOEXEC);
    EV_SET(&kev[0], SIGTERM, EVFILT_SIGNAL, EV_ADD | EV_ENABLE, 0, 0, NULL);
    EV_SET(&kev[1], SIGINT, EVFILT_SIGNAL, EV_ADD | EV_ENABLE, 0, 0, NULL);
    if (kevent(kq, kev, 2, NULL, 0, NULL) != 0) {
        close(kq);
        return -1;
    }
    signal(SIGTERM, SIG_IGN);
    signal(SIGINT, SIG_IGN);
    return kq;
}
static inline int rt_os_term_consume(int fd) {
    struct kevent ev;
    struct timespec z = {0, 0};
    for (;;) {
        int r = kevent(fd, NULL, 0, &ev, 1, &z);
        if (r > 0) return (ev.ident == SIGINT) ? 2 : 15;
        if (r < 0 && errno == EINTR) continue;
        return 0;
    }
}
static inline void rt_os_term_close(int fd) {
    if (fd >= 0) close(fd);
}
static inline void rt_os_disarm_exit_guard(void) {
    signal(SIGALRM, SIG_IGN);
    alarm(0);
}
/* Arms a one-shot guard that calls on_fire(SIGALRM) once after `ms` milliseconds, rounded up to whole seconds (B-472, lane 328: the
   exit guard of the SIGTERM handler under AddressSanitizer). POSIX.1-2008 has alarm (a second is its resolution) and sigprocmask but no
   interval timer, so the default 3000 ms is exact and any other value is rounded up. SIGALRM is unblocked first. This layer has no
   repeating profiler timer (rt_os_wall_start is unavailable), so the order problem of the Linux layer (B-1148: a tick between
   installing on_fire and replacing the timer) does not exist here and the function is left as it is. */
static inline void rt_os_arm_exit_guard(unsigned ms, rt_os_sig_fn on_fire) {
    sigset_t alrm;
    sigemptyset(&alrm);
    sigaddset(&alrm, SIGALRM);
    sigprocmask(SIG_UNBLOCK, &alrm, NULL);
    signal(SIGALRM, on_fire);
    alarm((ms + 999u) / 1000u);
}
/* User and system CPU time of the process so far, in nanoseconds (getrusage is POSIX; lane 209). 0 and 0 if it fails. */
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
/* CLOCK_MONOTONIC (B-2444, AUD-CE04): matches Linux monotonic semantics across sleep/suspend for leases and deadlines. */
static inline uint64_t rt_os_clock_ns(void) { return clock_gettime_nsec_np(CLOCK_MONOTONIC); }
static inline int rt_os_timespec_to_ms(int64_t sec, int64_t nsec, int64_t* out) {
    int64_t ms;
    if (__builtin_mul_overflow(sec, (int64_t)1000, &ms) ||
        __builtin_add_overflow(ms, nsec / 1000000, out)) {
        errno = EOVERFLOW;
        return 1;
    }
    return 0;
}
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
/* No sampling timer here (the CPU-time interval timer is not in the strict standard): the profiler reports itself as
   unavailable. */
static inline int rt_os_sample_start(uint32_t hz, rt_os_sig_fn h) {
    (void)hz;
    (void)h;
    return 1;
}
static inline void rt_os_sample_stop(void) {}
#ifdef RT_PROFILER
/* The profiler's timers and context reads (lane 024): no timers and no stack walk here, so the profiler reports both
   timers as unavailable and walks nothing. */
typedef void (*rt_os_ctx_fn)(void* ctx);
static inline int rt_os_prof_start(uint32_t hz, rt_os_ctx_fn h) { (void)hz; (void)h; return 1; }
static inline void rt_os_prof_stop(void) {}
static inline int rt_os_wall_start(uint32_t hz, rt_os_ctx_fn h) { (void)hz; (void)h; return 1; }
static inline void rt_os_wall_stop(void) {}
static inline uint64_t rt_os_ctx_pc(void* ctx) { (void)ctx; return 0; }
static inline int rt_os_ctx_walk(void* ctx, uint64_t* out, int max) { (void)ctx; (void)out; (void)max; return 0; }
/* The heap sampler's native stack (lane 024): no walk on this platform. */
static inline int rt_os_here_walk(uint64_t* out, int max) { (void)out; (void)max; return 0; }
#endif
// LeakSanitizer on macOS (Homebrew LLVM; Apple's clang has none on Apple Silicon) reports blocks libSystem allocates once per
// thread or per process and never frees: dyld's thread-local variables (reached through qsort), gmtime's buffer and dtoa's
// lists, and the tables libSystem's fork handler makes in a forked child (libSystem_atfork_child: notify, os_set and os_map
// init; a child that exits normally reports them once the leak check is on by default). None is Caiman's. These two hooks exist
// only in AddressSanitizer builds and drop those frames; a leak of the runtime
// or of the program is still reported: the patterns are anchored (^name$), since a bare pattern matches any frame that contains
// it, and Caiman functions are emitted as <module>__<name> (num__format_gmtime). print_suppressions=0 keeps stderr the same as on Linux.
#ifdef __SANITIZE_ADDRESS__
#if defined(__GNUC__) || defined(__clang__)
#define RT_SAN_HOOK_ATTR __attribute__((weak, visibility("default")))
#else
#define RT_SAN_HOOK_ATTR
#endif
RT_SAN_HOOK_ATTR const char* __lsan_default_suppressions(void);
RT_SAN_HOOK_ATTR const char* __lsan_default_suppressions(void) { return "leak:^_tlv_get_addr$\nleak:^gmtime$\nleak:^__Balloc_D2A$\nleak:^libSystem_atfork_child$\n"; }
RT_SAN_HOOK_ATTR const char* __lsan_default_options(void);
RT_SAN_HOOK_ATTR const char* __lsan_default_options(void) { return "print_suppressions=0"; }
#endif
#if defined(__SANITIZE_ADDRESS__) && !defined(__apple_build_version__)
/* A non-Apple clang (Homebrew LLVM) leaves leak detection off by default on macOS; the leak check needs it on. The environment
   (ASAN_OPTIONS) still overrides this. Apple's clang has no LeakSanitizer, and detect_leaks=1 is an error there. */
RT_SAN_HOOK_ATTR const char* __asan_default_options(void);
RT_SAN_HOOK_ATTR const char* __asan_default_options(void) { return "detect_leaks=1"; }
#endif
