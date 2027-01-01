// area: alloc: rt_alloc, frames, free-all, exit
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
#ifdef RT_PROFILER
/* Heap sampler hooks of the block paths (lane 024): run only when rt_stats_on is set (CAIMAN_PROF sets it), right after
   rt_stat_alloc / rt_stat_free (which count in every build, lane 209). rt_blk.hs is 0 for every block that is not sampled (rt_blk_get
   clears it on a malloc) and is cleared again when read, so a pooled block never carries a stale mark. */
// core: id=runtime.rt_alloc.rt_hp_blk_alloc cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only: one rt_stats_on test after rt_stat_alloc on the block path; a sampled block (CAIMAN_PROF=heap) records its stack (rt_hp_record)
static inline void rt_hp_blk_alloc(rt_blk* b, size_t n) {
    if (__builtin_expect(rt_stats_on, 0)) rt_hp_blk_mark(b, n);
}
// core: id=runtime.rt_alloc.rt_hp_blk_free cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=profile build only: one rt_stats_on test after rt_stat_free on the block path; a sampled block (hs != 0) is unmarked
static inline void rt_hp_blk_free(rt_blk* b) {
    if (__builtin_expect(rt_stats_on, 0) && b->hs != 0) rt_hp_blk_unmark(b);
}
#endif
/* Unlinks and frees a block by its payload pointer (the payload follows the rt_blk header). */
// core: id=runtime.rt_alloc.rt_free_block cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_free_block(void* p) {
    rt_blk* blk = (rt_blk*)p - 1;
#ifdef RT_DEBUG_HEAP
    rt_dh_on_free(p); /* before the block is unlinked or its header read: a free of an address that is not live ends the run here */
#endif
    rt_unlink_blk(blk);
#ifdef RT_ALLOC_PROFILE
    rt_prof_free(blk);
#endif
    rt_stat_free(blk->size);
#ifdef RT_PROFILER
    rt_hp_blk_free(blk);
#endif
    rt_blk_release(blk);
}

// core: id=runtime.rt_alloc.rt_alloc cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline void* rt_alloc(size_t n) {
    rt_blk* b = rt_blk_get(n, 1);
    if (b == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    rt_stat_alloc(n, 0, 1, RT_SITE_BLOCK);
#ifdef RT_PROFILER
    rt_hp_blk_alloc(b, n);
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_alloc(b, n, 1);
#endif
    rt_link_blk(b);
    return (void*)(b + 1);
}

// core: id=runtime.rt_alloc.rt_calloc_zeroed cost=alloc alloc=yes syscalls=0 hot=none tune=demand-zeroed calloc via rt_blk_get(n, 1) with count*elem_size overflow guard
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
#ifdef RT_PROFILER
    rt_hp_blk_alloc(b, n);
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_alloc(b, n, 1);
#endif
    rt_link_blk(b);
    return (void*)(b + 1);
}

#ifndef RT_ALLOC_PROFILE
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

// core: id=runtime.rt_alloc.rt_frame_class cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_frame_class(size_t total) {
    return total <= ((size_t)1 << RT_POOL_MIN_LOG) ? RT_POOL_MIN_LOG : 64 - __builtin_clzll((unsigned long long)(total - 1));
}

/* The slow paths stay out of line: the fast path (a list pop, a list push) is small enough to be inlined into the
   scheduler's step loop without changing its register use (K3 gained 1 percent when they were inlined). */
// core: id=runtime.rt_alloc.rt_frame_malloc cost=alloc alloc=yes syscalls=0 hot=none tune=out of line: the pool miss
static inline RT_NOINLINE void* rt_frame_malloc(size_t total, int k) {
    size_t* p = (size_t*)malloc(k != 0 ? ((size_t)1 << k) : total);
    if (p == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    return p;
}

// core: id=runtime.rt_alloc.rt_frame_alloc cost=alloc alloc=yes syscalls=0 hot=cg-produce,cg-fetch tune=size-class free list of frames, zeroes only the range [zo, zo + zn) (R5)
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
#ifdef RT_PROFILER
    /* Heap mark (rt_hp_on_frame: its entry + 1, 0 when not sampled) in the high 32 bits of the size word, set only when rt_stats_on is set (the sampler or CAIMAN_STATS); p[0] = n above wipes a pooled frame's old mark. */
    if (__builtin_expect(rt_stats_on, 0)) rt_hp_frame_mark(p, n);
#endif
    return (void*)(p + 1);
}

// core: id=runtime.rt_alloc.rt_frame_release_slow cost=O1 alloc=no syscalls=0 hot=none tune=out of line: the pool is full or the frame is large
static inline RT_NOINLINE void rt_frame_release_slow(size_t* p) {
    free(p);
}

/* A frame is preceded by its size, so the stats can count its bytes when it is freed. */
// core: id=runtime.rt_alloc.rt_frame_free cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=none
static inline void rt_frame_free(rt_fhdr* f) {
    size_t* p = (size_t*)f - 1;
#ifdef RT_PROFILER
    size_t total = (uint32_t)p[0] + sizeof(size_t); /* the low word is the size, the high word the heap mark */
#else
    size_t total = p[0] + sizeof(size_t);
#endif
    int k = 0;
#ifdef RT_PROFILER
    rt_stat_free((uint32_t)p[0]);
    if (__builtin_expect(rt_stats_on, 0) && (p[0] >> 32) != 0) { rt_hp_frame_unmark(p); return; } /* a sampled frame is not pooled; the tail call keeps the fast path frameless */
#else
    rt_stat_free(p[0]);
#endif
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
// core: id=runtime.rt_alloc.rt_frame_free_n cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=the class is a constant: a push onto the size-class free list
static inline void rt_frame_free_n(rt_fhdr* f, size_t n) {
#ifdef RT_PROFILER
    (void)n;
    rt_frame_free(f);
#else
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
#endif
}
#endif

#ifdef RT_ARENA_GUARD
static inline void rt_quar_drain(void);
#endif
// core: id=runtime.rt_alloc.rt_release_all cost=On alloc=no syscalls=0 hot=none tune=none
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
#ifndef RT_ALLOC_PROFILE
        while (rt_fpool[k] != NULL) {
            size_t* n = *(size_t**)(rt_fpool[k] + 1);
            free(rt_fpool[k]);
            rt_fpool[k] = n;
        }
        rt_fpool_n[k] = 0;
#endif
    }
}

static inline void rt_exit(int code);
static inline void rt_free_frames(void);
static inline void rt_chan_tables_release(void);
static inline void rt_fd_pages_release(void);
static inline void rt_dl_heap_release(void);
static inline void rt_term_cleanup(void);
static inline void rt_uring_cleanup(void);
#ifdef RT_PROFILER
static void rt_sample_write(void);
#ifdef RT_ALLOC_TEST_FINAL_WRITE_DELAY_MS
/* Test-only (B-1703, prototype/tests/profile_live.rs): holds the final rt_exit profile write open right after opening the
   output file so SIGTERM can land mid-write. Compiled only with -DRT_ALLOC_TEST_FINAL_WRITE_DELAY_MS; zero release overhead. */
static int rt_alloc_in_final_exit = 0;
#define RT_ALLOC_TEST_FINAL_WRITE_DELAY() do { \
    if (rt_alloc_in_final_exit) { \
        uint64_t rt_until_ = rt_os_clock_ns() + (uint64_t)RT_ALLOC_TEST_FINAL_WRITE_DELAY_MS * 1000000ull; \
        rt_alloc_in_final_exit = 0; \
        while (rt_os_clock_ns() < rt_until_) { } \
    } \
} while (0)
#endif
#endif

/* The order of the exit path (lane 528, DECISIONS 117.528): the stdout flush; in a profile build the profiler's final write, first, because
   it is the one exit-time reader of the channel tables (rt_bk_cnum reads rt_chans and rt_dead_tab for the wait a deadlocked run still has
   open) and counts no stats key; then the release of the three channel tables when no channel record is left, so that every report that
   counts blocks (the allocation report, the heap dump, the stats line and record) sees them freed; then those reports, the frames and
   the blocks. A SIGTERM handler writes the same reports and frees nothing. */
// core: id=runtime.rt_alloc.rt_exit cost=syscall alloc=no syscalls=1 hot=none tune=stats line (write) when CAIMAN_STATS=1 and the stats record when CAIMAN_STATS_JSON is set, then exit(); runs once
static inline void rt_exit(int code) {
    fflush(stdout);
#ifdef RT_PROFILER
#ifdef RT_ALLOC_TEST_FINAL_WRITE_DELAY_MS
    rt_alloc_in_final_exit = 1;
#endif
    rt_sample_write();
#endif
    rt_chan_tables_release();
    rt_fd_pages_release();
    rt_dl_heap_release();
    rt_term_cleanup();
    rt_uring_cleanup();
#ifdef RT_ALLOC_PROFILE
    rt_prof_write();
#ifdef RT_DEBUG_HEAP
    rt_dh_write();
#endif
    rt_stats_report(rt_stats_print);
#else
#ifdef RT_PROFILER
    rt_stats_report(rt_stats_print);
#else
    rt_stats_report(rt_stats_on);
#endif
#endif
    rt_free_frames();
    rt_release_all();
    exit(code);
}

