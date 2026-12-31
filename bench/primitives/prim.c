/* Primitive cost microbenchmarks for the Caiman cost model (DECISIONS 87.2).
   Build: gcc -O2 -o prim prim.c   (no extra flags; hardware CRC uses a target attribute like the runtime)
   Run:   taskset -c N ./prim [--reps R] [--only substring]   -> one JSON object per line on stdout.
   Counters: perf_event_open of cycles:u and instructions:u for this process (same events as
   `perf stat -e cycles:u,instructions:u`), read around each repetition; the empty-repetition overhead is
   subtracted. Kernel time is invisible to user-only counters (perf_event_paranoid=2), so syscall cells also
   report wall nanoseconds per call (TSC around the call, min and median over repetitions). */
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <poll.h>
#include <time.h>
#include <sys/syscall.h>
#include <sys/socket.h>
#include <sys/epoll.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <arpa/inet.h>
#include <linux/perf_event.h>
#include <immintrin.h>
#include <x86intrin.h>

#define BARRIER() __asm__ volatile("" ::: "memory")
#define KEEP(p) __asm__ volatile("" : "+r"(p)::"memory")
static volatile uint64_t g_sink;

/* ---------- counters ---------- */
static int fd_cyc = -1, fd_ins = -1;
static void pc_open(void) {
    struct perf_event_attr a;
    memset(&a, 0, sizeof a);
    a.type = PERF_TYPE_HARDWARE; a.size = sizeof a; a.config = PERF_COUNT_HW_CPU_CYCLES;
    a.exclude_kernel = 1; a.exclude_hv = 1; a.disabled = 1; a.read_format = PERF_FORMAT_GROUP;
    fd_cyc = (int)syscall(SYS_perf_event_open, &a, 0, -1, -1, 0);
    if (fd_cyc < 0) { perror("perf_event_open cycles"); exit(2); }
    a.config = PERF_COUNT_HW_INSTRUCTIONS; a.disabled = 0;
    fd_ins = (int)syscall(SYS_perf_event_open, &a, 0, -1, fd_cyc, 0);
    if (fd_ins < 0) { perror("perf_event_open instructions"); exit(2); }
    ioctl(fd_cyc, PERF_EVENT_IOC_ENABLE, PERF_IOC_FLAG_GROUP);
}
static inline void pc_read(uint64_t* cyc, uint64_t* ins) {
    uint64_t b[3];
    if (read(fd_cyc, b, sizeof b) != (ssize_t)sizeof b) { perror("pc_read"); exit(2); }
    *cyc = b[1]; *ins = b[2];
}
static inline uint64_t now_ns(void) {
    struct timespec t; clock_gettime(CLOCK_MONOTONIC_RAW, &t);
    return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec;
}
static double ns_per_tick = 0;
static long g_fixk = 0; /* --k N: fixed repetition length, no calibration (for the perf stat cross-check) */
static void tsc_calibrate(void) {
    uint64_t n0 = now_ns(), t0 = __rdtsc(), n1;
    do { n1 = now_ns(); } while (n1 - n0 < 20000000ull); /* one 20 ms spin at start-up, not a wait on a condition */
    uint64_t t1 = __rdtsc();
    ns_per_tick = (double)(n1 - n0) / (double)(t1 - t0);
}
static uint64_t tsc_over = 0; /* rdtsc pair overhead, ticks */
static uint64_t g_acc;        /* ticks spent inside timed syscalls in this repetition */
#define TS_BEGIN() uint64_t _t0; _mm_lfence(); _t0 = __rdtsc(); _mm_lfence()
#define TS_END() do { unsigned _a; _mm_lfence(); uint64_t _t1 = __rdtscp(&_a); _mm_lfence(); g_acc += _t1 - _t0 - tsc_over; } while (0)

/* ---------- cell registry ---------- */
typedef struct Cell {
    const char* grp; const char* name; long size; const char* var;
    void (*setup)(long); void (*run)(long); void (*after)(void); void (*teardown)(void);
    int sys; long kmax;
} Cell;
static Cell cells[512];
static int ncells = 0;
static void add(const char* grp, const char* name, long size, const char* var, void (*setup)(long), void (*run)(long),
                void (*after)(void), void (*teardown)(void), int sys, long kmax) {
    Cell c = {grp, name, size, var, setup, run, after, teardown, sys, kmax};
    cells[ncells++] = c;
}

static long g_n;           /* size of the current cell */
static uint8_t *g_a, *g_b; /* generic buffers */
static void* xalloc(size_t n) { void* p = aligned_alloc(4096, (n + 4095) & ~(size_t)4095); if (!p) { perror("alloc"); exit(2); } memset(p, 0x5a, n); return p; }

/* ---------- loop / calls / dispatch ---------- */
static void loop_run(long K) { long i; for (i = 0; i < K; i++) { BARRIER(); } }
static int __attribute__((noinline)) f_direct(int x) { __asm__ volatile("" : "+r"(x)); return x * 3 + 1; }
static int __attribute__((noinline)) f_ind0(int x) { __asm__ volatile("" : "+r"(x)); return x * 3 + 1; }
static int __attribute__((noinline)) f_ind1(int x) { __asm__ volatile("" : "+r"(x)); return x * 5 + 1; }
static int __attribute__((noinline)) f_ind2(int x) { __asm__ volatile("" : "+r"(x)); return x * 7 + 1; }
static int __attribute__((noinline)) f_ind3(int x) { __asm__ volatile("" : "+r"(x)); return x * 9 + 1; }
static int (*volatile ftab[4])(int) = {f_ind0, f_ind1, f_ind2, f_ind3};
static void call_direct_run(long K) { long i; int x = 1; for (i = 0; i < K; i++) x = f_direct(x); g_sink = (uint64_t)x; }
static void call_indirect_run(long K) { long i; int x = 1; for (i = 0; i < K; i++) x = ftab[i & 3](x); g_sink = (uint64_t)x; }
/* state-machine step like rt_step_dispatch: a frame with a state, one switch, small work, next state */
typedef struct { int st; int64_t a, b; } frame;
static int __attribute__((noinline)) step(frame* f) {
    switch (f->st) {
    case 0: f->a += 3; f->st = 1; return 0;
    case 1: f->b ^= f->a; f->st = 2; return 0;
    case 2: f->a += f->b; f->st = 3; return 0;
    case 3: f->b += 7; f->st = 4; return 0;
    case 4: f->a ^= 11; f->st = 5; return 0;
    case 5: f->b += f->a; f->st = 6; return 0;
    case 6: f->a -= 5; f->st = 7; return 0;
    default: f->b ^= 13; f->st = 0; return 1;
    }
}
static int __attribute__((noinline)) step_rand(frame* f, unsigned nxt) {
    int r = step(f);
    f->st = (int)(nxt & 7);
    return r;
}
static void sm_seq_run(long K) { long i; frame f = {0, 1, 2}; for (i = 0; i < K; i++) step(&f); g_sink = (uint64_t)f.a; }
static void sm_rand_run(long K) {
    long i; frame f = {0, 1, 2}; uint32_t x = 12345;
    for (i = 0; i < K; i++) { x = x * 1664525u + 1013904223u; step_rand(&f, x >> 16); }
    g_sink = (uint64_t)f.a;
}

/* ---------- bounds-checked byte accessor loop (10 KB) ---------- */
typedef struct { uint8_t* p; int64_t n; } bytes;
static void __attribute__((noreturn, cold, noinline)) rt_fail_s(const char* m) { fprintf(stderr, "%s\n", m); abort(); }
static inline void rt_bytes_chk(bytes b, int64_t off, int64_t n) {
    if (off < 0 || n < 0 || off > b.n || n > b.n - off) rt_fail_s("bytes index out of range");
}
static bytes g_bytes;
static volatile int64_t g_nloop;
static void bc_setup(long n) { g_a = xalloc((size_t)n); g_bytes.p = g_a; g_bytes.n = n; g_n = n; g_nloop = n; }
/* The loop bound g_nloop is a run-time value the compiler cannot relate to b.n, so the check stays inside the loop
   (as in emitted code for `while i < n { bytes_get(b, i) }`); with n == b.n gcc removes the check entirely. */
#define BC_BODY(CHK, STEP) \
    long k; uint64_t s = 0; \
    for (k = 0; k < K; k++) { \
        bytes b = g_bytes; int64_t i, n = g_nloop; \
        for (i = 0; i < n; i++) { CHK; STEP; } \
    } \
    g_sink = s;
static void bc_hash_checked_run(long K) { BC_BODY(rt_bytes_chk(b, i, 1), s = s * 31 + b.p[i]) }
static void bc_hash_unchecked_run(long K) { BC_BODY((void)0, s = s * 31 + b.p[i]) }
static void bc_sum_checked_run(long K) { BC_BODY(rt_bytes_chk(b, i, 1), s += b.p[i]) }
static void bc_sum_unchecked_run(long K) { BC_BODY((void)0, s += b.p[i]) }
static void bc_td(void) { free(g_a); }

/* ---------- CRC-32C (the runtime's code) ---------- */
static uint32_t rt_crc_tab[256];
static void crc_tab_init(void) {
    uint32_t i, k, c;
    for (i = 0; i < 256; i++) { c = i; for (k = 0; k < 8; k++) c = (c & 1u) ? (0x82F63B78u ^ (c >> 1)) : (c >> 1); rt_crc_tab[i] = c; }
}
__attribute__((target("sse4.2"))) static inline uint32_t rt_crc_hw(const uint8_t* p, int64_t n, uint32_t crc) {
    uint64_t c = crc;
    while (n >= 8) { uint64_t v; memcpy(&v, p, 8); c = _mm_crc32_u64(c, v); p += 8; n -= 8; }
    while (n > 0) { c = _mm_crc32_u8((uint32_t)c, *p); p++; n--; }
    return (uint32_t)c;
}
/* three independent chains over thirds: a throughput bound for the three-way scheme of SQUEEZE_RUNTIME 6;
   the partial results are NOT combined, so the value is not a CRC. */
__attribute__((target("sse4.2"))) static uint32_t crc_hw3_bound(const uint8_t* p, int64_t n) {
    int64_t t = (n / 24) * 8, i;
    uint64_t c0 = ~0u, c1 = ~0u, c2 = ~0u;
    for (i = 0; i < t; i += 8) {
        uint64_t v0, v1, v2;
        memcpy(&v0, p + i, 8); memcpy(&v1, p + t + i, 8); memcpy(&v2, p + 2 * t + i, 8);
        c0 = _mm_crc32_u64(c0, v0); c1 = _mm_crc32_u64(c1, v1); c2 = _mm_crc32_u64(c2, v2);
    }
    return (uint32_t)(c0 ^ c1 ^ c2);
}
static uint32_t crc_table_fn(bytes b, int64_t off, int64_t n) {
    uint32_t crc = 0xFFFFFFFFu; int64_t i;
    rt_bytes_chk(b, off, n);
    for (i = 0; i < n; i++) crc = rt_crc_tab[(crc ^ b.p[off + i]) & 0xFFu] ^ (crc >> 8);
    return ~crc;
}
static uint32_t crc_hw_fn(bytes b, int64_t off, int64_t n) { rt_bytes_chk(b, off, n); return ~rt_crc_hw(b.p + off, n, 0xFFFFFFFFu); }
static void crc_setup(long n) { crc_tab_init(); g_a = xalloc((size_t)n + 64); for (long i = 0; i < n; i++) g_a[i] = (uint8_t)(i * 2654435761u >> 24); g_bytes.p = g_a; g_bytes.n = n; g_n = n; }
static void crc_table_run(long K) { long k; uint32_t s = 0; for (k = 0; k < K; k++) { bytes b = g_bytes; KEEP(b.p); s += crc_table_fn(b, 0, b.n); } g_sink = s; }
static void crc_hw_run(long K) { long k; uint32_t s = 0; for (k = 0; k < K; k++) { bytes b = g_bytes; KEEP(b.p); s += crc_hw_fn(b, 0, b.n); } g_sink = s; }
static void crc_hw3_run(long K) { long k; uint32_t s = 0; for (k = 0; k < K; k++) { bytes b = g_bytes; KEEP(b.p); s += crc_hw3_bound(b.p, b.n); } g_sink = s; }

/* ---------- memcpy / memset hot and cold ---------- */
static size_t g_cold_bytes = 32u << 20;
static long g_nbuf, g_idx;
static void mc_hot_setup(long n) { g_n = n; g_a = xalloc((size_t)n); g_b = xalloc((size_t)n); }
static void mc_hot_run(long K) { long k; long n = g_n; for (k = 0; k < K; k++) { uint8_t *d = g_b, *s = g_a; KEEP(d); KEEP(s); memcpy(d, s, (size_t)n); BARRIER(); } }
static void ms_hot_run(long K) { long k; long n = g_n; for (k = 0; k < K; k++) { uint8_t* d = g_b; KEEP(d); memset(d, k & 0xff, (size_t)n); BARRIER(); } }
static void mc_cold_setup(long n) {
    g_n = n; g_nbuf = (long)(g_cold_bytes / (size_t)n); if (g_nbuf < 2) g_nbuf = 2;
    g_a = xalloc((size_t)n * (size_t)g_nbuf); g_b = xalloc((size_t)n * (size_t)g_nbuf); g_idx = 0;
}
static inline long next_idx(void) { g_idx = (g_idx + 1009) % g_nbuf; return g_idx; }
static void mc_cold_run(long K) { long k; long n = g_n; for (k = 0; k < K; k++) { long i = next_idx(); uint8_t *d = g_b + i * n, *s = g_a + i * n; KEEP(d); KEEP(s); memcpy(d, s, (size_t)n); BARRIER(); } }
static void ms_cold_run(long K) { long k; long n = g_n; for (k = 0; k < K; k++) { long i = next_idx(); uint8_t* d = g_b + i * n; KEEP(d); memset(d, k & 0xff, (size_t)n); BARRIER(); } }
static void mc_td(void) { free(g_a); free(g_b); }

/* ---------- malloc / calloc pairs (glibc defaults) ---------- */
static void ma_setup(long n) { g_n = n; }
static void malloc_free_run(long K) { long k; size_t n = (size_t)g_n; for (k = 0; k < K; k++) { volatile uint8_t* p = malloc(n); void* q = (void*)p; KEEP(q); ((volatile uint8_t*)q)[0] = 1; free(q); } }
static void calloc_free_run(long K) { long k; size_t n = (size_t)g_n; for (k = 0; k < K; k++) { void* q = calloc(1, n); KEEP(q); ((volatile uint8_t*)q)[0] = 1; free(q); } }

/* per-request allocation pattern: 2 blocks of 11,000 B and 33 small blocks (24 to 323 B), allocated together, then freed in
   allocation order (about 30 KB requested, 35 blocks: the B2 profile) */
#define PAT_N 35
static size_t pat_sz[PAT_N];
static void pat_init(void) { int i; for (i = 0; i < PAT_N; i++) pat_sz[i] = i < 2 ? 11000 : 24 + ((size_t)i * 37) % 300; }
static void pat_setup(long n) { (void)n; pat_init(); }
static void pat_glibc_run(long K) {
    long k; void* q[PAT_N]; int i;
    for (k = 0; k < K; k++) {
        for (i = 0; i < PAT_N; i++) { q[i] = calloc(1, pat_sz[i]); KEEP(q[i]); ((volatile uint8_t*)q[i])[0] = 1; }
        for (i = 0; i < PAT_N; i++) free(q[i]);
    }
}

/* ---------- the runtime's size-class pool (cgen.rs rt_blk_get / rt_blk_release / link / unlink), copied ---------- */
typedef struct rt_blk { struct rt_blk* next; struct rt_blk* prev; size_t size; struct rt_blk* anext; void* arena; unsigned char cls; } rt_blk;
static rt_blk* rt_blocks = NULL;
static volatile int rt_stats_on = 0;
static inline void rt_link_blk(rt_blk* b) { b->prev = NULL; b->next = rt_blocks; if (rt_blocks != NULL) rt_blocks->prev = b; rt_blocks = b; }
static inline void rt_unlink_blk(rt_blk* b) { if (b->prev != NULL) b->prev->next = b->next; else rt_blocks = b->next; if (b->next != NULL) b->next->prev = b->prev; }
#define RT_POOL_MIN_LOG 6
#define RT_POOL_MAX_LOG 16
#define RT_POOL_KEEP 256
static rt_blk* rt_pool[RT_POOL_MAX_LOG + 1];
static unsigned rt_pool_n[RT_POOL_MAX_LOG + 1];
static inline rt_blk* rt_blk_get(size_t n) {
    size_t total = sizeof(rt_blk) + n; int k = 0; rt_blk* b;
    if (total <= ((size_t)1 << RT_POOL_MAX_LOG)) { k = RT_POOL_MIN_LOG; while (((size_t)1 << k) < total) k++; }
    if (k != 0 && rt_pool[k] != NULL) {
        b = rt_pool[k]; rt_pool[k] = b->anext; rt_pool_n[k]--;
        memset((void*)(b + 1), 0, n); b->anext = NULL; b->arena = NULL;
    } else { b = (rt_blk*)calloc(1, k != 0 ? ((size_t)1 << k) : total); if (b == NULL) return NULL; }
    b->size = n; b->cls = (unsigned char)k;
    return b;
}
static inline void rt_blk_release(rt_blk* b) {
    int k = b->cls;
    if (k != 0 && rt_pool_n[k] < RT_POOL_KEEP) { b->anext = rt_pool[k]; rt_pool[k] = b; rt_pool_n[k]++; return; }
    free(b);
}
static inline void* pool_alloc(size_t n) { rt_blk* b = rt_blk_get(n); if (!b) abort(); if (rt_stats_on) g_sink++; rt_link_blk(b); return (void*)(b + 1); }
static inline void pool_free(void* p) { rt_blk* blk = (rt_blk*)p - 1; rt_unlink_blk(blk); if (rt_stats_on) g_sink++; rt_blk_release(blk); }
static void pool_run(long K) { long k; size_t n = (size_t)g_n; for (k = 0; k < K; k++) { void* q = pool_alloc(n); KEEP(q); ((volatile uint8_t*)q)[0] = 1; pool_free(q); } }
static void pat_pool_run(long K) {
    long k; void* q[PAT_N]; int i;
    for (k = 0; k < K; k++) {
        for (i = 0; i < PAT_N; i++) { q[i] = pool_alloc(pat_sz[i]); KEEP(q[i]); ((volatile uint8_t*)q[i])[0] = 1; }
        for (i = 0; i < PAT_N; i++) pool_free(q[i]);
    }
}

/* ---------- syscalls ---------- */
static int lfd = -1, sa = -1, sb = -1, ep = -1, ff = -1, fa = -1; /* listener, socket A (client), B (server), epoll, file, append file */
static int lport;
static char fname[512], aname[512];
static uint8_t* iobuf;
static const char* g_dir = ".";
static void sock_pair_open(void) {
    struct sockaddr_in addr; socklen_t al = sizeof addr; int one = 1;
    lfd = socket(AF_INET, SOCK_STREAM, 0);
    memset(&addr, 0, sizeof addr); addr.sin_family = AF_INET; addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(lfd, (struct sockaddr*)&addr, sizeof addr) || listen(lfd, 128)) { perror("bind/listen"); exit(2); }
    getsockname(lfd, (struct sockaddr*)&addr, &al); lport = ntohs(addr.sin_port);
    sa = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(sa, (struct sockaddr*)&addr, sizeof addr)) { perror("connect"); exit(2); }
    sb = accept4(lfd, NULL, NULL, SOCK_NONBLOCK);
    setsockopt(sa, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    setsockopt(sb, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
}
static void sock_close(void) { if (sa >= 0) close(sa); if (sb >= 0) close(sb); if (lfd >= 0) close(lfd); if (ep >= 0) close(ep); sa = sb = lfd = ep = -1; }
static void drain(void) { char tmp[65536]; while (read(sb, tmp, sizeof tmp) > 0) {} }
static void sys_setup(long n) { g_n = n; iobuf = xalloc(1 << 20); }
static void sys_td(void) { free(iobuf); }
static void sock_setup(long n) { sys_setup(n); sock_pair_open(); }
static void sock_td(void) { sock_close(); sys_td(); }

static void getppid_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); syscall(SYS_getppid); TS_END(); } }
static void ts_empty_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); BARRIER(); TS_END(); } }
static void sock_write_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); ssize_t r = write(sa, iobuf, (size_t)g_n); TS_END(); if (r != g_n) { perror("sock write"); exit(2); } drain(); } }
static void sock_read_run(long K) {
    long k;
    for (k = 0; k < K; k++) {
        if (write(sa, iobuf, (size_t)g_n) != g_n) { perror("w"); exit(2); }
        TS_BEGIN(); ssize_t r = read(sb, iobuf + 4096, (size_t)g_n); TS_END();
        if (r != g_n) { /* TCP may deliver in pieces: finish untimed */ ssize_t t = r; while (t < g_n) { ssize_t u = read(sb, iobuf + 4096, (size_t)(g_n - t)); if (u > 0) t += u; } }
    }
}
static void sock_eagain_run(long K) { long k; drain(); for (k = 0; k < K; k++) { TS_BEGIN(); ssize_t r = read(sb, iobuf, 64); TS_END(); if (r >= 0 || errno != EAGAIN) { perror("expected EAGAIN"); exit(2); } } }
static void poll_setup(long n) { sock_setup(n); if (write(sa, iobuf, 50) != 50) exit(2); usleep(1000); }
static void poll_run(long K) { long k; struct pollfd p; for (k = 0; k < K; k++) { p.fd = sb; p.events = POLLIN; p.revents = 0; TS_BEGIN(); int r = poll(&p, 1, 0); TS_END(); if (r != 1) { fprintf(stderr, "poll r=%d\n", r); exit(2); } } }
static void epoll_setup(long n) {
    struct epoll_event ev; poll_setup(n);
    ep = epoll_create1(0); ev.events = EPOLLIN; ev.data.u64 = 1; epoll_ctl(ep, EPOLL_CTL_ADD, sb, &ev);
}
static void epoll_run(long K) { long k; struct epoll_event ev; for (k = 0; k < K; k++) { TS_BEGIN(); int r = epoll_wait(ep, &ev, 1, 0); TS_END(); if (r != 1) { fprintf(stderr, "epoll r=%d\n", r); exit(2); } } }
static void accept_run(long K) {
    long k; struct sockaddr_in addr; socklen_t al = sizeof addr;
    getsockname(lfd, (struct sockaddr*)&addr, &al);
    for (k = 0; k < K; k++) {
        int c = socket(AF_INET, SOCK_STREAM, 0);
        if (connect(c, (struct sockaddr*)&addr, sizeof addr)) { perror("connect"); exit(2); }
        TS_BEGIN(); int s = accept4(lfd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC); TS_END();
        if (s < 0) { perror("accept4"); exit(2); }
        close(s); close(c);
    }
}
static void file_open_all(void) {
    snprintf(fname, sizeof fname, "%s/prim_f_%d.bin", g_dir, (int)getpid());
    snprintf(aname, sizeof aname, "%s/prim_a_%d.bin", g_dir, (int)getpid());
    ff = open(fname, O_RDWR | O_CREAT | O_TRUNC, 0600); fa = open(aname, O_RDWR | O_CREAT | O_TRUNC | O_APPEND, 0600);
    if (ff < 0 || fa < 0) { perror("open"); exit(2); }
    if (pwrite(ff, iobuf, 1 << 20, 0) != (1 << 20)) { perror("prefill"); exit(2); }
}
static void file_setup(long n) { sys_setup(n); file_open_all(); }
static void file_td(void) { close(ff); close(fa); unlink(fname); unlink(aname); sys_td(); }
static long fpos;
static void pread_run(long K) { long k; for (k = 0; k < K; k++) { fpos = (fpos + 65537) % (900000); TS_BEGIN(); ssize_t r = pread(ff, iobuf, (size_t)g_n, fpos); TS_END(); if (r != g_n) { perror("pread"); exit(2); } } }
static void pwrite_run(long K) { long k; for (k = 0; k < K; k++) { fpos = (fpos + 65537) % (900000); TS_BEGIN(); ssize_t r = pwrite(ff, iobuf, (size_t)g_n, fpos); TS_END(); if (r != g_n) { perror("pwrite"); exit(2); } } }
static void append_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); ssize_t r = write(fa, iobuf, (size_t)g_n); TS_END(); if (r != g_n) { perror("append"); exit(2); } } }
static void append_after(void) { if (ftruncate(fa, 0)) exit(2); }
static long epos;
static void pextend_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); ssize_t r = pwrite(fa, iobuf, (size_t)g_n, epos); TS_END(); if (r != g_n) { perror("pextend"); exit(2); } epos += g_n; } }
static void pextend_after(void) { if (ftruncate(fa, 0)) exit(2); epos = 0; }
static void fcntl_get_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); int r = fcntl(ff, F_GETFL); TS_END(); g_sink = (uint64_t)r; } }
static void fcntl_set_run(long K) { long k; int fl = fcntl(ff, F_GETFL); for (k = 0; k < K; k++) { TS_BEGIN(); int r = fcntl(ff, F_SETFL, fl); TS_END(); g_sink = (uint64_t)r; } }
static void lseek_run(long K) { long k; for (k = 0; k < K; k++) { TS_BEGIN(); off_t r = lseek(ff, 0, SEEK_END); TS_END(); g_sink = (uint64_t)r; } }

/* ---------- harness ---------- */
static int cmpd(const void* a, const void* b) { double x = *(const double*)a, y = *(const double*)b; return x < y ? -1 : x > y; }
static void stats(double* v, int n, double* mn, double* med, double* p90) {
    qsort(v, (size_t)n, sizeof(double), cmpd);
    *mn = v[0]; *med = v[n / 2]; *p90 = v[(n * 9) / 10];
}
static void measure(Cell* c, int reps) {
    uint64_t c0, i0, c1, i1;
    long K = 1, k;
    if (c->setup) c->setup(c->size);
    /* choose K so that one repetition lasts at least about 40 microseconds */
    for (; g_fixk == 0;) {
        uint64_t t0 = now_ns(); g_acc = 0; c->run(K); uint64_t t1 = now_ns();
        if (c->after) c->after();
        if (t1 - t0 >= 40000 || K >= c->kmax) break;
        K *= 2;
    }
    if (g_fixk > 0) K = g_fixk;
    else if (K > c->kmax) K = c->kmax;
    double *dc = malloc(sizeof(double) * (size_t)reps), *di = malloc(sizeof(double) * (size_t)reps), *dn = malloc(sizeof(double) * (size_t)reps);
    /* empty repetition overhead (counter read cost) */
    uint64_t oc = ~0ull, oi = ~0ull;
    for (k = 0; k < 50; k++) { pc_read(&c0, &i0); pc_read(&c1, &i1); if (c1 - c0 < oc) oc = c1 - c0; if (i1 - i0 < oi) oi = i1 - i0; }
    for (k = 0; k < 3; k++) { c->run(K); if (c->after) c->after(); } /* warm-up */
    int r;
    for (r = 0; r < reps; r++) {
        g_acc = 0;
        pc_read(&c0, &i0);
        c->run(K);
        pc_read(&c1, &i1);
        if (c->after) c->after();
        dc[r] = ((double)(c1 - c0) - (double)oc) / (double)K;
        di[r] = ((double)(i1 - i0) - (double)oi) / (double)K;
        dn[r] = c->sys ? (double)g_acc * ns_per_tick / (double)K : 0;
        if (dc[r] < 0) dc[r] = 0;
        if (di[r] < 0) di[r] = 0;
    }
    double cm, cmed, cp, im, imed, ip, nm = 0, nmed = 0, np = 0;
    stats(dc, reps, &cm, &cmed, &cp); stats(di, reps, &im, &imed, &ip);
    if (c->sys) stats(dn, reps, &nm, &nmed, &np);
    char nsa[64], nsb[64];
    if (c->sys) { snprintf(nsa, sizeof nsa, "%.1f", nm); snprintf(nsb, sizeof nsb, "%.1f", nmed); } else { strcpy(nsa, "null"); strcpy(nsb, "null"); }
    printf("{\"group\":\"%s\",\"name\":\"%s\",\"size\":%ld,\"variant\":\"%s\",\"K\":%ld,\"reps\":%d,"
           "\"cyc_min\":%.2f,\"cyc_med\":%.2f,\"cyc_p90\":%.2f,\"ins_min\":%.2f,\"ins_med\":%.2f,\"ins_p90\":%.2f,"
           "\"ns_min\":%s,\"ns_med\":%s,\"ns_p90\":%.1f}\n",
           c->grp, c->name, c->size, c->var, K, reps, cm, cmed, cp, im, imed, ip, nsa, nsb, np);
    free(dc); free(di); free(dn);
    if (c->teardown) c->teardown();
    fflush(stdout);
}

static void reg_all(void) {
    long crcs[] = {100, 1000, 10000, 11000, 100000};
    long cps[] = {64, 1000, 10000, 11000, 100000, 1000000};
    long mas[] = {48, 64, 1000, 4096, 10000, 11000, 100000, 1000000};
    long pls[] = {48, 4096, 11000, 100000};
    unsigned i;
    add("call", "loop_empty", 0, "baseline", NULL, loop_run, NULL, NULL, 0, 1 << 20);
    add("call", "call_direct", 0, "net_of_loop_empty", NULL, call_direct_run, NULL, NULL, 0, 1 << 20);
    add("call", "call_indirect", 0, "net_of_loop_empty", NULL, call_indirect_run, NULL, NULL, 0, 1 << 20);
    add("call", "sm_step_seq", 0, "net_of_loop_empty", NULL, sm_seq_run, NULL, NULL, 0, 1 << 20);
    add("call", "sm_step_random_state", 0, "net_of_loop_empty", NULL, sm_rand_run, NULL, NULL, 0, 1 << 20);
    add("bounds", "bytes_loop_hash", 10240, "checked", bc_setup, bc_hash_checked_run, NULL, bc_td, 0, 64);
    add("bounds", "bytes_loop_hash", 10240, "unchecked", bc_setup, bc_hash_unchecked_run, NULL, bc_td, 0, 64);
    add("bounds", "bytes_loop_sum", 10240, "checked", bc_setup, bc_sum_checked_run, NULL, bc_td, 0, 64);
    add("bounds", "bytes_loop_sum", 10240, "unchecked", bc_setup, bc_sum_unchecked_run, NULL, bc_td, 0, 64);
    for (i = 0; i < sizeof crcs / sizeof *crcs; i++) {
        add("crc", "crc_table", crcs[i], "one_byte_per_step", crc_setup, crc_table_run, NULL, bc_td, 0, 4096);
        add("crc", "crc_hw", crcs[i], "rt_crc_hw_crc32q", crc_setup, crc_hw_run, NULL, bc_td, 0, 4096);
        add("crc", "crc_hw3_bound", crcs[i], "three_chains_not_combined", crc_setup, crc_hw3_run, NULL, bc_td, 0, 4096);
    }
    for (i = 0; i < sizeof cps / sizeof *cps; i++) {
        add("mem", "memcpy", cps[i], "hot", mc_hot_setup, mc_hot_run, NULL, mc_td, 0, 4096);
        add("mem", "memset", cps[i], "hot", mc_hot_setup, ms_hot_run, NULL, mc_td, 0, 4096);
        add("mem", "memcpy", cps[i], "cold", mc_cold_setup, mc_cold_run, NULL, mc_td, 0, 4096);
        add("mem", "memset", cps[i], "cold", mc_cold_setup, ms_cold_run, NULL, mc_td, 0, 4096);
    }
    for (i = 0; i < sizeof mas / sizeof *mas; i++) {
        add("alloc", "calloc_free", mas[i], "glibc_default", ma_setup, calloc_free_run, NULL, NULL, 0, 4096);
        if (mas[i] == 48 || mas[i] == 4096 || mas[i] == 11000 || mas[i] == 100000 || mas[i] == 1000000)
            add("alloc", "malloc_free", mas[i], "glibc_default", ma_setup, malloc_free_run, NULL, NULL, 0, 4096);
    }
    for (i = 0; i < sizeof pls / sizeof *pls; i++) add("alloc", "pool_alloc_free", pls[i], "runtime_size_class_pool", ma_setup, pool_run, NULL, NULL, 0, 4096);
    add("alloc", "request_pattern_35", 35, "glibc_calloc_free", pat_setup, pat_glibc_run, NULL, NULL, 0, 1024);
    add("alloc", "request_pattern_35", 35, "runtime_pool", pat_setup, pat_pool_run, NULL, NULL, 0, 1024);
    /* syscalls */
    add("sys", "ts_overhead_empty", 0, "rdtsc_pair", sys_setup, ts_empty_run, NULL, sys_td, 1, 4096);
    add("sys", "getppid", 0, "floor", sys_setup, getppid_run, NULL, sys_td, 1, 4096);
    add("sys", "sock_write", 50, "tcp_loopback", sock_setup, sock_write_run, NULL, sock_td, 1, 256);
    add("sys", "sock_write", 11000, "tcp_loopback", sock_setup, sock_write_run, NULL, sock_td, 1, 64);
    add("sys", "sock_read", 50, "tcp_loopback_nonblock", sock_setup, sock_read_run, NULL, sock_td, 1, 256);
    add("sys", "sock_read", 11000, "tcp_loopback_nonblock", sock_setup, sock_read_run, NULL, sock_td, 1, 64);
    add("sys", "sock_read_eagain", 0, "tcp_loopback_nonblock", sock_setup, sock_eagain_run, NULL, sock_td, 1, 1024);
    add("sys", "poll_1fd_ready", 1, "timeout0", poll_setup, poll_run, NULL, sock_td, 1, 1024);
    add("sys", "epoll_wait_1_ready", 1, "level_triggered_timeout0", epoll_setup, epoll_run, NULL, sock_td, 1, 1024);
    add("sys", "accept4", 0, "nonblock_cloexec", sock_setup, accept_run, NULL, sock_td, 1, 64);
    add("sys", "pread", 50, "page_cache", file_setup, pread_run, NULL, file_td, 1, 256);
    add("sys", "pread", 11000, "page_cache", file_setup, pread_run, NULL, file_td, 1, 256);
    add("sys", "pwrite", 50, "overwrite_page_cache", file_setup, pwrite_run, NULL, file_td, 1, 256);
    add("sys", "pwrite", 11000, "overwrite_page_cache", file_setup, pwrite_run, NULL, file_td, 1, 256);
    add("sys", "write_o_append", 50, "grow_file", file_setup, append_run, append_after, file_td, 1, 256);
    add("sys", "write_o_append", 11000, "grow_file", file_setup, append_run, append_after, file_td, 1, 64);
    add("sys", "pwrite_extend", 11000, "grow_file", file_setup, pextend_run, pextend_after, file_td, 1, 64);
    add("sys", "fcntl_getfl", 0, "file", file_setup, fcntl_get_run, NULL, file_td, 1, 1024);
    add("sys", "fcntl_setfl", 0, "file", file_setup, fcntl_set_run, NULL, file_td, 1, 1024);
    add("sys", "lseek_end", 0, "file", file_setup, lseek_run, NULL, file_td, 1, 1024);
}

int main(int argc, char** argv) {
    int reps = 40, i, a;
    const char* only = NULL;
    for (a = 1; a < argc; a++) {
        if (!strcmp(argv[a], "--reps") && a + 1 < argc) reps = atoi(argv[++a]);
        else if (!strcmp(argv[a], "--only") && a + 1 < argc) only = argv[++a];
        else if (!strcmp(argv[a], "--k") && a + 1 < argc) g_fixk = atol(argv[++a]);
        else if (!strcmp(argv[a], "--dir") && a + 1 < argc) g_dir = argv[++a];
        else if (!strcmp(argv[a], "--list")) { reg_all(); for (i = 0; i < ncells; i++) printf("%s:%s:%ld:%s\n", cells[i].grp, cells[i].name, cells[i].size, cells[i].var); return 0; }
    }
    pc_open();
    if (g_fixk == 0) tsc_calibrate(); else ns_per_tick = 1.0; /* --k: counters only, no start-up spin, so process totals are repeatable */
    /* rdtsc pair overhead */
    { uint64_t best = ~0ull; int k; for (k = 0; k < 2000; k++) { unsigned au; _mm_lfence(); uint64_t t0 = __rdtsc(); _mm_lfence(); _mm_lfence(); uint64_t t1 = __rdtscp(&au); _mm_lfence(); if (t1 - t0 < best) best = t1 - t0; } tsc_over = best; }
    reg_all();
    for (i = 0; i < ncells; i++) {
        char key[256];
        snprintf(key, sizeof key, "%s:%s:%ld:%s", cells[i].grp, cells[i].name, cells[i].size, cells[i].var);
        if (only) {
            char tmp[512], *tok, *sp; int hit = 0;
            snprintf(tmp, sizeof tmp, "%s", only);
            for (tok = strtok_r(tmp, ",", &sp); tok; tok = strtok_r(NULL, ",", &sp)) if (strstr(key, tok)) hit = 1;
            if (!hit) continue;
        }
        measure(&cells[i], reps);
    }
    return 0;
}

