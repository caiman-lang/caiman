// area: dheap: the debug-heap profile, per-block records in a side table and the heap dump (lane 395; compiled only with RT_DEBUG_HEAP)
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
#ifdef RT_DEBUG_HEAP
/* The debug-heap profile (docs/spec/DEBUG_HEAP.md, DECISIONS 103.8 and 117.395). A build with `caiman-proto --emit-c --debug-heap`
   defines RT_ALLOC_PROFILE (the site numbering of the allocation profile), then RT_DEBUG_HEAP. Every block and frame gets a
   56-byte record (address, size, kind, site, riverflow, arena, allocation sequence, free sequence). Live records sit in an
   open-addressing table keyed by the payload address; a freed record moves to a ring of the last RT_DH_RING frees. The table is
   allocated with libc malloc, not rt_alloc, so it is no program block and is in none of the program's counts. A free of an
   address that is not live is reported at once and ends the run. The dump (JSON lines) is written at exit, on SIGTERM and on
   SIGUSR1. The default build never sees any of this text (prototype/build.rs removes the blocks of RT_DEBUG_HEAP). */
#define RT_DH_RING 1024
#define RT_DH_SLOTS0 4096
typedef struct rt_dh_rec {
    uint64_t addr;   /* the payload address; 0 marks an empty table slot */
    uint64_t size;   /* the requested payload size */
    uint64_t arena;  /* the arena object's payload address of a buffer made in an arena, else 0 */
    uint64_t seq;    /* allocation sequence, from 1 */
    uint64_t fseq;   /* free sequence, from 1; 0 while live */
    uint32_t site;   /* the slot of the allocation profile's site table (0 = the runtime; the id is rt_prof_site_key(slot)) */
    uint32_t task;   /* the number of the riverflow that allocated it */
    uint32_t kind;   /* RT_DH_BLOCK or RT_DH_FRAME */
} rt_dh_rec;
static rt_dh_rec* rt_dh_tab = NULL;      /* RT_DH_SLOTS0 slots at first, doubled when half full; libc malloc */
static uint64_t rt_dh_cap = 0;           /* slots in the table, a power of two */
static uint64_t rt_dh_live = 0;          /* live records */
static uint64_t rt_dh_grows = 0;         /* how many times the table was doubled */
static uint64_t rt_dh_seq = 0;           /* allocations recorded */
static uint64_t rt_dh_fseq = 0;          /* frees recorded */
static rt_dh_rec rt_dh_ring[RT_DH_RING]; /* the last RT_DH_RING frees, a circular buffer */
static uint64_t rt_dh_ring_n = 0;        /* records in the ring (at most RT_DH_RING) */
static uint64_t rt_dh_ring_head = 0;     /* the next slot to write */
static const char* rt_dh_path = "heap_dump.jsonl";
static int rt_dh_busy = 0;
static int rt_dh_dying = 0;              /* set when a bad free is being reported: the exit path frees frames again, and a second bad free ends the run at once */
/* Defined by later areas: tentative declarations. The riverflow number of an allocation is rt_prof_rf (rt_prof.h). */
static int rt_fail_fatal;
static inline void rt_fail_s(const char* s);
static inline void rt_exit(int code);

// core: id=runtime.rt_dheap.rt_dh_hash cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_dh_hash(uint64_t a) {
    a >>= 4;                          /* payloads are 16-byte aligned */
    a *= 0x9E3779B97F4A7C15ULL;
    return a ^ (a >> 29);
}

/* Makes the table bigger (or first); libc calloc, so the allocation is not counted and the program's blocks are untouched. */
// core: id=runtime.rt_dheap.rt_dh_resize cost=On alloc=yes syscalls=0 hot=none tune=debug-heap build only; the table is libc memory, not a program block
static void rt_dh_resize(uint64_t cap) {
    rt_dh_rec* old = rt_dh_tab;
    uint64_t oldcap = rt_dh_cap, i;
    rt_dh_rec* t = (rt_dh_rec*)calloc((size_t)cap, sizeof(rt_dh_rec));
    if (t == NULL) { fprintf(stderr, "error: out of memory (debug-heap table)\n"); exit(1); }
    rt_dh_tab = t;
    rt_dh_cap = cap;
    for (i = 0; i < oldcap; i++) {
        if (old[i].addr != 0) {
            uint64_t j = rt_dh_hash(old[i].addr) & (cap - 1);
            while (t[j].addr != 0) j = (j + 1) & (cap - 1);
            t[j] = old[i];
        }
    }
    if (old != NULL) { free(old); rt_dh_grows++; }
}

/* The live record of a payload address, or NULL. */
// core: id=runtime.rt_dheap.rt_dh_find cost=O1 alloc=no syscalls=0 hot=none tune=none
static const rt_dh_rec* rt_dh_find(uint64_t addr) {
    uint64_t j;
    if (rt_dh_tab == NULL || addr == 0) return NULL;
    j = rt_dh_hash(addr) & (rt_dh_cap - 1);
    while (rt_dh_tab[j].addr != 0) {
        if (rt_dh_tab[j].addr == addr) return &rt_dh_tab[j];
        j = (j + 1) & (rt_dh_cap - 1);
    }
    return NULL;
}

/* A block or frame of `size` payload bytes at `payload` was allocated for the current site and riverflow. */
// core: id=runtime.rt_dheap.rt_dh_on_alloc cost=alloc alloc=yes syscalls=0 hot=none tune=debug-heap build only
static inline void rt_dh_on_alloc(void* payload, size_t size, int kind) {
    uint64_t a = (uint64_t)(uintptr_t)payload, j;
    rt_dh_rec* r;
    uint32_t s = rt_site_cur;
    if (rt_dh_tab == NULL) rt_dh_resize(RT_DH_SLOTS0);
    else if ((rt_dh_live + 1) * 2 > rt_dh_cap) rt_dh_resize(rt_dh_cap * 2);
    j = rt_dh_hash(a) & (rt_dh_cap - 1);
    while (rt_dh_tab[j].addr != 0 && rt_dh_tab[j].addr != a) j = (j + 1) & (rt_dh_cap - 1);
    r = &rt_dh_tab[j];
    if (r->addr == a) rt_dh_live--;   /* a stale record of a block that was freed without the hook: replaced, not counted twice */
    r->addr = a;
    r->size = (uint64_t)size;
    r->arena = 0;
    r->seq = ++rt_dh_seq;
    r->fseq = 0;
    r->site = s >= RT_PS_N ? 0 : s;
    r->task = rt_prof_rf < 0 ? 0 : (rt_prof_rf > 0xffffffffLL ? 0xffffffffU : (uint32_t)rt_prof_rf);
    r->kind = (uint32_t)kind;
    rt_dh_live++;
}

/* The buffer at `payload` was made in the arena whose object payload is `arena`. */
// core: id=runtime.rt_dheap.rt_dh_on_arena cost=O1 alloc=no syscalls=0 hot=none tune=debug-heap build only
static inline void rt_dh_on_arena(void* payload, void* arena) {
    const rt_dh_rec* c = rt_dh_find((uint64_t)(uintptr_t)payload);
    if (c != NULL) ((rt_dh_rec*)c)->arena = (uint64_t)(uintptr_t)arena;
}

/* The ring: index 0 is the newest freed record. */
// core: id=runtime.rt_dheap.rt_dh_ring_at cost=O1 alloc=no syscalls=0 hot=none tune=none
static const rt_dh_rec* rt_dh_ring_at(uint64_t i) {
    if (i >= rt_dh_ring_n) return NULL;
    return &rt_dh_ring[(rt_dh_ring_head + RT_DH_RING - 1 - i) % RT_DH_RING];
}
// core: id=runtime.rt_dheap.rt_dh_ring_newest cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline const rt_dh_rec* rt_dh_ring_newest(void) {
    return rt_dh_ring_at(0);
}

/* Removes the record of a payload that is being freed (backward shift keeps the probe sequences whole) and keeps it in the
   ring. An address that is not live is reported on stderr and ends the run (exit 1) through the fatal path. */
// core: id=runtime.rt_dheap.rt_dh_on_free cost=O1 alloc=no syscalls=0 hot=none tune=debug-heap build only; a free of an address that is not live ends the run
static inline void rt_dh_on_free(void* payload) {
    uint64_t a = (uint64_t)(uintptr_t)payload, j, k, mask = rt_dh_cap - 1;
    rt_dh_rec* dst;
    const rt_dh_rec* c = rt_dh_find(a);
    if (c == NULL) {
        uint64_t i;
        if (rt_dh_dying) rt_os_exit_now(1);   /* the exit path (rt_free_frames) met the same bad free: no second report, no recursion */
        rt_dh_dying = 1;
        for (i = 0; i < rt_dh_ring_n; i++) {
            const rt_dh_rec* r = rt_dh_ring_at(i);
            if (r->addr == a) {
                fprintf(stderr, "debug-heap: free of an address that is not live: 0x%llx, last seen as seq %llu site %016llx\n", (unsigned long long)a,
                        (unsigned long long)r->seq, (unsigned long long)rt_prof_site_key((int)r->site));
                break;
            }
        }
        if (i == rt_dh_ring_n) fprintf(stderr, "debug-heap: free of an address that is not live: 0x%llx, unknown address\n", (unsigned long long)a);
        rt_fail_fatal = 1;
        rt_fail_s("debug-heap: free of an address that is not live");
        rt_exit(1);
        return;
    }
    dst = &rt_dh_ring[rt_dh_ring_head];
    *dst = *c;
    dst->fseq = ++rt_dh_fseq;
    rt_dh_ring_head = (rt_dh_ring_head + 1) % RT_DH_RING;
    if (rt_dh_ring_n < RT_DH_RING) rt_dh_ring_n++;
    j = (uint64_t)(c - rt_dh_tab);
    for (k = (j + 1) & mask; rt_dh_tab[k].addr != 0; k = (k + 1) & mask) {
        uint64_t home = rt_dh_hash(rt_dh_tab[k].addr) & mask;
        if (((k - home) & mask) >= ((k - j) & mask)) { rt_dh_tab[j] = rt_dh_tab[k]; j = k; }
    }
    memset(&rt_dh_tab[j], 0, sizeof(rt_dh_rec));
    rt_dh_live--;
}

/* ----- the dump writer: write(2) from a static buffer; no allocation, so a signal handler may call it ----- */
static char rt_dh_wbuf[4096];
static size_t rt_dh_wn = 0;
static int rt_dh_wfd = -1;
// core: id=runtime.rt_dheap.rt_dh_flush cost=syscall alloc=no syscalls=1 hot=none tune=none
static void rt_dh_flush(void) {
    size_t off = 0;
    while (off < rt_dh_wn) {
        int64_t w = rt_os_write(rt_dh_wfd, rt_dh_wbuf + off, rt_dh_wn - off);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            break;
        }
        off += (size_t)w;
    }
    rt_dh_wn = 0;
}
// core: id=runtime.rt_dheap.rt_dh_raw cost=On alloc=no syscalls=0 hot=none tune=none
static void rt_dh_raw(const char* s, size_t n) {
    while (n > 0) {
        size_t room = sizeof rt_dh_wbuf - rt_dh_wn, c = n < room ? n : room;
        memcpy(rt_dh_wbuf + rt_dh_wn, s, c);
        rt_dh_wn += c;
        s += c;
        n -= c;
        if (rt_dh_wn == sizeof rt_dh_wbuf) rt_dh_flush();
    }
}
static void rt_dh_s(const char* s) {
    rt_dh_raw(s, strlen(s));
}
static void rt_dh_u(uint64_t v) {
    char t[24];
    size_t k = rt_fmt_u(t, v);
    rt_dh_raw(t, k);
}
/* A JSON string: quote and backslash escaped, a control character replaced. */
static void rt_dh_str(const char* s) {
    rt_dh_raw("\"", 1);
    for (; *s != 0; s++) {
        unsigned char c = (unsigned char)*s;
        if (c == '"' || c == '\\') { char e[2]; e[0] = '\\'; e[1] = (char)c; rt_dh_raw(e, 2); }
        else if (c < 32) rt_dh_raw("?", 1);
        else rt_dh_raw(s, 1);
    }
    rt_dh_raw("\"", 1);
}
/* "0x" and the hexadecimal digits of v, no leading zeros, in quotes. */
static void rt_dh_px(uint64_t v) {
    char t[20];
    int n = 0, i;
    char d[16];
    do { d[n++] = "0123456789abcdef"[v & 15]; v >>= 4; } while (v != 0);
    t[0] = '"'; t[1] = '0'; t[2] = 'x';
    for (i = 0; i < n; i++) t[3 + i] = d[n - 1 - i];
    t[3 + n] = '"';
    rt_dh_raw(t, (size_t)(4 + n));
}
static void rt_dh_site(uint32_t slot) {
    char t[18];
    uint64_t v = rt_prof_site_key((int)slot);
    int i;
    t[0] = '"';
    for (i = 0; i < 16; i++) t[1 + i] = "0123456789abcdef"[(v >> (60 - 4 * i)) & 15];
    t[17] = '"';
    rt_dh_raw(t, 18);
}
static void rt_dh_row(const rt_dh_rec* r, int freed) {
    rt_dh_s("{\"addr\":"); rt_dh_px(r->addr);
    rt_dh_s(",\"size\":"); rt_dh_u(r->size);
    rt_dh_s(r->kind == RT_DH_FRAME ? ",\"kind\":\"frame\",\"site\":" : ",\"kind\":\"block\",\"site\":");
    rt_dh_site(r->site);
    rt_dh_s(",\"task\":"); rt_dh_u(r->task);
    rt_dh_s(",\"arena\":"); rt_dh_px(r->arena);
    rt_dh_s(",\"seq\":"); rt_dh_u(r->seq);
    if (freed) { rt_dh_s(",\"state\":\"freed\",\"fseq\":"); rt_dh_u(r->fseq); rt_dh_raw("}\n", 2); }
    else rt_dh_s(",\"state\":\"live\"}\n");
}

/* Writes the dump (path: CAIMAN_HEAP_DUMP) through a .tmp file and a rename: the first line is the schema and the provenance,
   then one object per live record in table order, then the ring, oldest first. `why` says what asked for it ("exit",
   "sigterm", "sigusr1"). From a signal handler the table is read without a lock: a signal that lands in the middle of an
   update of the table can print a torn row or miss a record (a debug tool, not a gate). */
// core: id=runtime.rt_dheap.rt_dh_write_r cost=syscall alloc=no syscalls=4 hot=none tune=runs at exit, on SIGUSR1 and on SIGTERM; never in a steady-state request
static void rt_dh_write_r(const char* why) {
    char tmp[1100];
    uint64_t i, nlive = 0;
    if (rt_dh_busy) return;
    rt_dh_busy = 1;
    if (strlen(rt_dh_path) + 5 > sizeof tmp) { rt_dh_busy = 0; return; }
    strcpy(tmp, rt_dh_path);
    strcat(tmp, ".tmp");
    rt_dh_wfd = rt_os_open(tmp, RT_OS_OPEN_WRITE_TRUNC);
    if (rt_dh_wfd < 0) { rt_dh_busy = 0; return; }
    rt_dh_wn = 0;
    rt_dh_s("{\"schema\":\"caiman-heap-dump/1\",\"provenance\":{\"program\":");
    rt_dh_str(RT_PROF_PROGRAM);
    rt_dh_s(",\"build\":\"debug-heap\",\"profile\":\"debug-heap\"");
    {
        const char* w = getenv("CAIMAN_ALLOC_WORKLOAD");
        const char* r = getenv("CAIMAN_ALLOC_REQUESTS");
        if (w != NULL) { rt_dh_s(",\"workload\":"); rt_dh_str(w); }
        if (r != NULL) { rt_dh_s(",\"requests\":"); rt_dh_u((uint64_t)strtoull(r, NULL, 10)); }
    }
    rt_dh_s("},\"reason\":\""); rt_dh_s(why);
    rt_dh_s("\",\"live\":"); rt_dh_u(rt_dh_live);
    rt_dh_s(",\"freed\":"); rt_dh_u(rt_dh_ring_n);
    rt_dh_s(",\"allocs\":"); rt_dh_u(rt_dh_seq);
    rt_dh_s(",\"frees\":"); rt_dh_u(rt_dh_fseq);
    rt_dh_s(",\"ring\":"); rt_dh_u(RT_DH_RING);
    rt_dh_s("}\n");
    for (i = 0; i < rt_dh_cap && nlive < rt_dh_live; i++) {
        if (rt_dh_tab[i].addr != 0) { rt_dh_row(&rt_dh_tab[i], 0); nlive++; }
    }
    for (i = 0; i < rt_dh_ring_n; i++) rt_dh_row(rt_dh_ring_at(rt_dh_ring_n - 1 - i), 1);
    rt_dh_flush();
    rt_os_close(rt_dh_wfd);
    rt_dh_wfd = -1;
    if (rt_os_rename(tmp, rt_dh_path) != 0) { /* leave the .tmp file */ }
    rt_dh_busy = 0;
}
// core: id=runtime.rt_dheap.rt_dh_write cost=syscall alloc=no syscalls=4 hot=none tune=runs at exit
static void rt_dh_write(void) {
    rt_dh_write_r("exit");
}

// core: id=runtime.rt_dheap.rt_dh_on_usr1 cost=syscall alloc=no syscalls=8 hot=none tune=debug-heap build only
static void rt_dh_on_usr1(int sig) {
    (void)sig;
    rt_prof_write();
    rt_dh_write_r("sigusr1");
}

/* Process setup of a debug-heap build (rt_init_process, after rt_prof_init): the dump path, SIGUSR1 (the allocation report and
   the dump), then the one warning line on stderr. */
// core: id=runtime.rt_dheap.rt_dh_init cost=syscall alloc=no syscalls=1 hot=none tune=none
static void rt_dh_init(void) {
    const char* e = getenv("CAIMAN_HEAP_DUMP");
    if (e != NULL && e[0] != 0) rt_dh_path = e;
    rt_os_on_usr1(rt_dh_on_usr1);
    fprintf(stderr, "warning: debug-heap build (per-block records; not for benchmarks)\n");
}
#endif
