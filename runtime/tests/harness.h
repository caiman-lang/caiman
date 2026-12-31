/* Test harness for the C runtime alone (no compiler, no generated program). A test file includes this header, which
   includes the whole runtime (../rt.h) and defines the five symbols a generated program provides. The runtime state is
   static, so the tests of one file run in order in one process and share it; a test that expects the runtime to stop
   (rt_fail_s, rt_exit) runs in a forked child (t_expect_fail). Build and run: runtime/tests/run.sh. */
#ifndef T_HARNESS_H
#define T_HARNESS_H
#include "../rt.h"
/* T_OS_POSIX: the rt_os under test is a POSIX-only one (portable, or macos, which is portable plus the Darwin names): no persistent
   reactor, no zero-copy send, no hardware CRC, no counters, no sampling timer. Linux is the other case. */
#if defined(RT_OS_PORTABLE) || defined(RT_OS_MACOS)
#define T_OS_POSIX 1
#endif
#include <sys/wait.h>
#include <sys/resource.h>
#include <time.h>
#include <pthread.h>
/* The directory that lists this process's open descriptors: /proc/self/fd on Linux, /dev/fd on macOS. */
#if defined(__APPLE__)
#define T_FD_DIR "/dev/fd"
#else
#define T_FD_DIR "/proc/self/fd"
#endif

#pragma GCC diagnostic ignored "-Wunused-variable"
#pragma GCC diagnostic ignored "-Wunused-function"

/* What a generated program provides to the runtime (declared extern in rt_types.h and rt_task.h). The step function is
   reached through the settable hook t_step (B-128): a test scripts the results of the frames it runs. The default finishes
   at once, as the plain stub did, so the tests that do not set it are unchanged. rt_frame_drop counts the frames it drops
   (t_drops). */
static int t_step_default(rt_fhdr* h) { (void)h; return STEP_FINISHED; }
static int (*t_step)(rt_fhdr*) = t_step_default;
static int t_drops = 0;
int rt_step_dispatch(rt_fhdr* h) { return t_step(h); }
void rt_frame_drop(rt_fhdr* h) { (void)h; t_drops++; }
static int t_enters = 0; /* lane 522: rt_frame_enter is counted too (a forced riverflow whose only frame is at state 0 enters it once) */
void rt_frame_enter(rt_fhdr* h) { (void)h; t_enters++; }
const rt_uwinfo rt_uwtab[1] = {{"", "", 0, 0}};
rt_fhdr* rt_uw_new(int k, void* v) { (void)k; (void)v; return NULL; }

static int t_checks = 0;
static int t_tests = 0;
static int t_skips = 0;
#define CHECK(c) do { t_checks++; if (!(c)) { fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); exit(1); } } while (0)
#define CHECK_EQ(a, b) do { long long t_a = (long long)(a), t_b = (long long)(b); t_checks++; \
    if (t_a != t_b) { fprintf(stderr, "FAIL %s:%d: %s == %s (%lld vs %lld)\n", __FILE__, __LINE__, #a, #b, t_a, t_b); exit(1); } } while (0)
/* Lane 145 (B-124): a test that cannot run on this host says why with T_SKIP; the file then ends with exit code 77, so a
   skip is never a silent pass. */
#define T_SKIP(...) do { t_skips++; printf("SKIP: " __VA_ARGS__); printf("\n"); fflush(stdout); return; } while (0)
#define RUN(f) do { int t_sk0 = t_skips; t_tests++; f(); if (t_skips > t_sk0) printf("skip %s\n", #f); else printf("ok   %s\n", #f); fflush(stdout); } while (0)
#define T_DONE() do { if (t_skips > 0) { printf("SKIP %s: %d tests, %d skipped, %d checks\n", __FILE__, t_tests, t_skips, t_checks); return 77; } printf("PASS %s: %d tests, %d checks\n", __FILE__, t_tests, t_checks); return 0; } while (0)

static double t_now_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec * 1e6 + (double)ts.tv_nsec / 1e3;
}

/* A riverflow made by hand: its record in the table (the first one, with the table empty, is "main", which the failure
   messages and the scheduler need; call once per process), numbered as rt_spawn does (main 0, then one per call), and the
   slot rt_add_task gave it (lane 134: a freed slot is reused, so the slot is not the count of tasks made). */
static int t_new_slot(const char* name) {
    rt_task* t = (rt_task*)rt_alloc(sizeof(rt_task));
    t->name = name;
    t->status = ST_READY;
    t->wnext = -1;
    t->dl_heap_idx = -1;
    t->uring_slot = -1;
    t->num = rt_ntasks == 0 ? 0 : ++rt_nspawned;
    t->jw = -1;
    return rt_add_task(t);
}
static rt_task* t_new_task(const char* name) {
    int s = t_new_slot(name); /* a separate statement: the table may move while the slot is made */
    return rt_tasks[s];
}
static void t_init(void) {
    rt_trace_mode = 0;
    rt_init_process();
    if (rt_ntasks == 0) t_new_task("main");
    rt_cur = 0;
}

typedef void (*t_fn)(void);
/* Runs f in a forked child with stderr captured: true when the child stopped with exit status 1 and its message
   contains `needle` (the runtime's run-time errors and `rt_exit(1)` end that way). */
static int t_expect_fail(t_fn f, const char* needle) {
    int fds[2];
    pid_t pid;
    char buf[4096];
    size_t n = 0;
    int st = 0;
    CHECK(pipe(fds) == 0);
    fflush(stdout);
    fflush(stderr);
    pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], 2);
        rt_trace_mode = 0;
        f();
        _exit(77); /* it did not stop */
    }
    close(fds[1]);
    for (;;) {
        ssize_t r = read(fds[0], buf + n, sizeof buf - 1 - n);
        if (r <= 0) break;
        n += (size_t)r;
        if (n >= sizeof buf - 1) break;
    }
    buf[n] = 0;
    close(fds[0]);
    CHECK(waitpid(pid, &st, 0) == pid);
    if (!(WIFEXITED(st) && WEXITSTATUS(st) == 1)) {
        fprintf(stderr, "t_expect_fail: child status %d (exit %d), stderr: %s\n", st, WIFEXITED(st) ? WEXITSTATUS(st) : -1, buf);
        return 0;
    }
    if (strstr(buf, needle) == NULL) {
        fprintf(stderr, "t_expect_fail: wanted `%s`, got: %s\n", needle, buf);
        return 0;
    }
    return 1;
}

/* Waits up to 5 s until `fd` is readable (data, end of input or a waiting connection). Linux delivers loopback data inside
   send(2), so this returns at once there; macOS delivers it a moment later, and a test that reads right after a send waits here. */
static void t_readable(int fd) {
    struct pollfd p;
    p.fd = fd;
    p.events = POLLIN;
    p.revents = 0;
    CHECK(poll(&p, 1, 5000) == 1);
}

/* A loopback TCP pair through the runtime's own listen and accept: *srv is the accepted end (non-blocking), *cli the
   connecting end (plain socket). *lfd is the listener. */
static void t_tcp_pair(int64_t* lfd, int* cli, int64_t* srv, int rcvbuf) {
    struct sockaddr_in a;
    socklen_t al = sizeof a;
    int c;
    CHECK(rt_tcp_listen(0, lfd) == 0);
    CHECK(getsockname(rt_h_fd(*lfd), (struct sockaddr*)&a, &al) == 0);
    c = socket(AF_INET, SOCK_STREAM, 0);
    if (rcvbuf > 0) setsockopt(c, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof rcvbuf);
    CHECK(connect(c, (struct sockaddr*)&a, sizeof a) == 0);
    t_readable(rt_h_fd(*lfd));
    CHECK(rt_tcp_accept(*lfd, srv) == 0);
    *cli = c;
}
#endif
