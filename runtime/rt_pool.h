// area: alloc/pool: block list and the size-class free list
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* Every allocation lives until the program exits, when rt_exit frees them all, unless it is a Bytes buffer
   that its owner frees earlier (rt_bytes_free, at the end of the owner's block). The list is doubly linked so
   that such a block can be unlinked. */
/* cap is the capacity of a Bytes buffer (R-BYT-10), shared in a union with drop for arena-owned boxes (B-2184); size is the requested payload size, as before. */
#ifdef RT_ALLOC_PROFILE
/* A profile build adds the allocating site, the dispatch and the riverflow to the header (lane 020). */
typedef struct rt_blk { struct rt_blk* next; struct rt_blk* prev; size_t size; struct rt_blk* anext; void* arena; union { int64_t cap; void (*drop)(void*); }; unsigned char cls; unsigned char has_drop; uint32_t site; uint32_t disp; uint32_t task;
#ifdef RT_PROFILER
uint32_t hs; /* the heap sample of this block: its entry in the heap table + 1, 0 when not sampled (lane 024) */
#endif
} rt_blk;
#else
#ifdef RT_PROFILER
typedef struct rt_blk { struct rt_blk* next; struct rt_blk* prev; size_t size; struct rt_blk* anext; void* arena; union { int64_t cap; void (*drop)(void*); }; unsigned char cls; unsigned char has_drop; uint32_t hs; } rt_blk;
#else
typedef struct rt_blk { struct rt_blk* next; struct rt_blk* prev; size_t size; struct rt_blk* anext; void* arena; union { int64_t cap; void (*drop)(void*); }; unsigned char cls; unsigned char has_drop; } rt_blk;
#endif
#endif
#ifdef RT_PROFILER
/* The heap sampler (rt_sample.h, lane 024): hooks of the block and frame paths. Each costs one flag test when the heap
   mode is off. rt_hp_arena_pending is the arena whose buffer is being made (set by rt_bytes_new_in). */
static void* rt_hp_arena_pending = NULL;
#define RT_SM_COLD __attribute__((noinline, cold)) /* the hooks are out of line and off the hot path (lane 198) */
static uint32_t rt_hp_on_block(void* blk, size_t n) RT_SM_COLD;
static void rt_hp_on_free_ent(uint32_t hs, size_t n) RT_SM_COLD;
static uint32_t rt_hp_on_frame(size_t n) RT_SM_COLD;
/* Out-of-line bodies of the stats-branch hooks (rt_alloc.h), so the inline fast paths stay as small as the default ones. */
static void rt_hp_frame_mark(size_t* p, size_t n) RT_SM_COLD;
static void rt_hp_frame_unmark(size_t* p) RT_SM_COLD; /* ends the sample and frees the frame */
static void rt_hp_blk_mark(rt_blk* b, size_t n) RT_SM_COLD;
static void rt_hp_blk_unmark(rt_blk* b) RT_SM_COLD;
static int rt_hp_mode = 0; /* 1 when CAIMAN_PROF names heap (set by rt_sample_init) */
#endif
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

// core: id=runtime.rt_pool.rt_link_blk cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_link_blk(rt_blk* b) {
    b->prev = NULL;
    b->next = rt_blocks;
    if (rt_blocks != NULL) rt_blocks->prev = b;
    rt_blocks = b;
}

// core: id=runtime.rt_pool.rt_unlink_blk cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_pool.rt_blk_get cost=alloc alloc=yes syscalls=0 hot=none tune=size-class pool, off under AddressSanitizer; a pooled block is cleared over the requested length only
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
#ifdef RT_PROFILER
        b->hs = 0; /* a pooled or calloc'd block already has hs 0 */
#endif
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
// core: id=runtime.rt_pool.rt_blk_release cost=O1 alloc=no syscalls=0 hot=none tune=none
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

