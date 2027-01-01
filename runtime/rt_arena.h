// area: arena: byte budgets and the Bytes made in them
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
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
// core: id=runtime.rt_arena.rt_quar_release cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_arena.rt_quar_evict cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_quar_evict(void) {
    rt_quar_ent e = rt_quar[rt_quar_head];
    rt_quar_head = (rt_quar_head + 1) % RT_ARENA_QUAR;
    rt_quar_n--;
    rt_quar_bytes -= e.size;
    rt_quar_release(e);
}
// core: id=runtime.rt_arena.rt_quar_push cost=On alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_arena.rt_arena_retire cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_arena_retire(rt_blk* b) {
    memset((void*)(b + 1), 0xDD, b->size);
#if RT_ASAN
    __asan_poison_memory_region((void*)(b + 1), b->size);
#endif
    b->arena = RT_ARENA_DEAD;
    rt_quar_push(b, 0);
}
/* At exit: the buffers are released now (the arena objects are still linked, rt_release_all frees them). */
// core: id=runtime.rt_arena.rt_quar_drain cost=On alloc=no syscalls=0 hot=none tune=none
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

// core: id=runtime.rt_arena.rt_arena_new cost=alloc alloc=yes syscalls=0 hot=none tune=none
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
#ifdef RT_ALLOC_PROFILE
    rt_prof_arena_new((rt_blk*)a - 1, budgeted, a->budget);
#endif
    return (int64_t)(intptr_t)a;
}
// core: id=runtime.rt_arena.rt_arena_charge cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_arena.rt_arena_alloc_raw cost=On alloc=bounded syscalls=0 hot=none tune=4 KiB inline bump slab; overflow malloc slab only when > 4 KiB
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
// core: id=runtime.rt_arena.rt_arena_vec_grow cost=On alloc=bounded syscalls=0 hot=none tune=doubles cap via rt_arena_alloc_raw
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
// core: id=runtime.rt_arena.rt_bytes_new_in cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline rt_bytes rt_bytes_new_in(int64_t h, int64_t n) {
    rt_arena* a = (rt_arena*)(intptr_t)h;
    rt_bytes b;
    rt_blk* blk;
#ifdef RT_ARENA_GUARD
    if (a->dead) rt_fail_s("arena used after its block ended");
#endif
    if (n < 0 || n > RT_BYTES_MAX) rt_fail_s("bytes size out of range");
    rt_arena_charge(h, 16 + (uint64_t)n);
#ifdef RT_PROFILER
    if (__builtin_expect(rt_hp_mode, 0)) rt_hp_arena_pending = (void*)a; /* the heap sampler tags the buffer with its arena (lane 024) */
#endif
    b = rt_bytes_new_blk(n);
    blk = (rt_blk*)b.p - 1;
#ifdef RT_ALLOC_PROFILE
    rt_prof_arena_bytes(blk, (rt_blk*)a - 1, (uint64_t)n);
#endif
    blk->arena = a;
    blk->anext = a->blocks;
    a->blocks = blk;
    return b;
}
/* Registers `fn(p)` directly in the block's `rt_blk` header with zero extra allocations (B-2184). The drops run first
   in `rt_arena_free` before any block is released, so a drop reads its box and sibling arena data still valid. */
// core: id=runtime.rt_arena.rt_arena_on_free cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_arena.rt_arena_free cost=On alloc=no syscalls=0 hot=none tune=none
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
#ifdef RT_DEBUG_HEAP
        rt_dh_on_free((void*)(b + 1));
#endif
        rt_unlink_blk(b);
#ifdef RT_ALLOC_PROFILE
        rt_prof_free(b);
#endif
        rt_stat_free(b->size);
#ifdef RT_PROFILER
        rt_hp_blk_free(b);
#endif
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
#ifdef RT_ALLOC_PROFILE
    rt_prof_arena_end((rt_blk*)a - 1, a->used);
#endif
#ifdef RT_ARENA_GUARD
    a->dead = 1;
    rt_quar_push((rt_blk*)a - 1, 1);
#else
    rt_free_block(a);
#endif
}
