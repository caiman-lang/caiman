// area: bytes: Bytes buffers (growable, unzeroed, slices, big-endian access)
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* Bytes buffers (R-BYT-1 to R-BYT-4, R-BYT-10): a pointer p and a filled length n (len). The capacity is the
   block's header word (rt_blk.cap). Every access is checked first; the data is an rt_blk block (freed at its
   owner's end, or at exit). The limit is the same as interp.rs BYTES_MAX (2^28, DECISIONS.md 27.3). A read needs
   off + w <= len. A write needs off <= len and off + w <= cap, and then len = max(len, off + w). A mutating
   builtin takes the caller's slot (rt_bytes*), so the length it changes is the caller's. */
#define RT_BYTES_MAX ((int64_t)268435456)
// core: id=runtime.rt_bytes.rt_bytes_cap cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_bytes_chk cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_chk(rt_bytes b, int64_t off, int64_t n) {
    if (off < 0 || n < 0 || off > b.n || n > b.n - off) rt_fail_s("bytes index out of range");
#ifdef RT_ARENA_GUARD
    /* A slice is an interior pointer, so its header read is of unrelated bytes; a slice matches RT_ARENA_DEAD only by
       chance, since the sentinel is the address of a static object. A buffer used after its arena ended is caught. */
    RT_BYTES_ARENA_CHK(b);
#endif
}
/* slice(b, off, n) (R-SLC-1): a view of [off, off+n) of b, checked once; reads check against its own n. */
// core: id=runtime.rt_bytes.rt_slice_chk cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline rt_bytes rt_slice_chk(rt_bytes b, int64_t off, int64_t n) {
    rt_bytes_chk(b, off, n);
    rt_bytes s;
    s.p = b.p == NULL ? NULL : b.p + off;
    s.n = n;
    return s;
}
/* A write of w bytes at off: off <= len and off + w <= cap. Checked before any byte moves; no length changes. */
// core: id=runtime.rt_bytes.rt_bytes_wchk cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_wchk(rt_bytes b, int64_t off, int64_t w) {
    if (off < 0 || w < 0 || off > b.n || w > rt_bytes_cap(b) - off) rt_fail_s("bytes index out of range");
#ifdef RT_ARENA_GUARD
    /* The same check as rt_bytes_chk (a slice is an interior pointer: see there). */
    RT_BYTES_ARENA_CHK(b);
#endif
}
/* After a checked write of w bytes at off: the filled length covers the bytes written. */
// core: id=runtime.rt_bytes.rt_bytes_wext cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_wext(rt_bytes* b, int64_t off, int64_t w) {
    if (off + w > b->n) b->n = off + w;
}
/* A Bytes buffer of n bytes, all of them filled (len = cap = n) and zeroed (R-BYT-10); always a block (an arena adopts it). */
// core: id=runtime.rt_bytes.rt_bytes_new_blk cost=alloc alloc=yes syscalls=0 hot=cg-produce,cg-fetch tune=zeroing dominates Produce user instructions (memset 5,716 of 16,134 per request); unzeroed pooled frames are the lever (R5)
static inline rt_bytes rt_bytes_new_blk(int64_t n) {
    rt_bytes b;
    if (n < 0 || n > RT_BYTES_MAX || (size_t)n > SIZE_MAX - sizeof(rt_blk)) {
#ifdef RT_PROFILER
        rt_hp_arena_pending = NULL;
#endif
        rt_fail_s("bytes size out of range");
    }
    /* A failed allocation is a run-time error (DECISIONS.md 27.3), not the out-of-memory exit of rt_alloc. */
    rt_blk* blk = rt_blk_get((size_t)n, 1);
    if (blk == NULL) {
#ifdef RT_PROFILER
        rt_hp_arena_pending = NULL;
#endif
        rt_fail_s("bytes allocation failed");
    }
    rt_stat_alloc((size_t)n, 1, 1, RT_SITE_BYTES);
#ifdef RT_PROFILER
    rt_hp_blk_alloc(blk, (size_t)n);
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_alloc(blk, (size_t)n, 1);
#endif
    rt_link_blk(blk);
    blk->cap = n;
    b.p = (uint8_t*)(blk + 1);
    b.n = n;
    return b;
}
/* Demand-zeroed Bytes buffer of n bytes (`calloc`-backed via `rt_blk_get((size_t)n, 1)` without redundant user-space `memset` on fresh OS pages). */
// core: id=runtime.rt_bytes.rt_bytes_new_zeroed cost=alloc alloc=yes syscalls=0 hot=none tune=demand-zeroed Bytes constructor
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
// core: id=runtime.rt_bytes.rt_bytes_new cost=alloc alloc=yes syscalls=0 hot=cg-produce,cg-fetch tune=none
static inline rt_bytes rt_bytes_new(int64_t n) {
    return rt_bytes_new_zeroed(n);
}
/* bytes_with_cap(n) (R-BYT-10): an empty buffer (len 0) of capacity n. The data is not zeroed: no byte past len is
   ever read, and each is written before len covers it. Capacity 0 is the empty buffer {NULL, 0} of bytes_new(0): no
   block (lane 213, B-535). */
// core: id=runtime.rt_bytes.rt_bytes_with_cap cost=alloc alloc=yes syscalls=0 hot=none tune=none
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
#ifdef RT_PROFILER
    rt_hp_blk_alloc(blk, (size_t)n);
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_alloc(blk, (size_t)n, 0);
#endif
    rt_link_blk(blk);
    blk->cap = n;
    b.p = (uint8_t*)(blk + 1);
    b.n = 0;
    return b;
}
/* bytes_clear (R-BYT-10): the filled length becomes 0; the capacity and the data stay. */
// core: id=runtime.rt_bytes.rt_bytes_clear cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_clear(rt_bytes* b) {
    b->n = 0;
}
/* bytes_truncate: the filled length becomes n (0 <= n <= len, else the Bytes range failure); capacity and data stay. */
// core: id=runtime.rt_bytes.rt_bytes_truncate cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_truncate(rt_bytes* b, int64_t n) {
    if (n < 0 || n > b->n) rt_fail_s("bytes index out of range");
    b->n = n;
}
/* The growth copy counts in bytes_copied (lane 213, B-038). The count sits in its own cold function: inline in rt_bytes_grow it made the
   function larger and gcc 16 -O2 compiled the push loop of the callers differently (train T23: vi_range +5.2 percent, ch_recv_vec +3.2
   percent instructions, though the buffers there never grow). noinline on a static inline function: -Wattributes is off, as in rt_alloc.h. */
#pragma GCC diagnostic ignored "-Wattributes"
// core: id=runtime.rt_bytes.rt_bytes_grow_count cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_bytes_grow_big cost=On alloc=bounded syscalls=0 hot=none tune=realloc of a plain block of 1 MiB or more; the old block is counted freed before the new capacity is counted allocated
static inline __attribute__((noinline, cold)) void rt_bytes_grow_big(rt_bytes* b, int64_t nc) {
    rt_blk* old = (rt_blk*)b->p - 1;
    size_t osz = old->size;
    rt_blk* nb;
#ifdef RT_DEBUG_HEAP
    rt_dh_on_free(b->p);
#endif
    rt_unlink_blk(old);
#ifdef RT_ALLOC_PROFILE
    rt_prof_free(old);
#endif
    rt_stat_free(osz);
#ifdef RT_PROFILER
    rt_hp_blk_free(old);
#endif
    nb = (rt_blk*)realloc((void*)old, sizeof(rt_blk) + (size_t)nc);
    if (nb == NULL) {
        /* The free half undone on the block realloc left as it was: the counts of rt_stat_free taken back, then linked again. */
        rt_st_frees--;
        rt_st_live++;
        rt_st_live_bytes += osz;
#ifdef RT_PROFILER
        rt_hp_blk_alloc(old, osz);
#endif
#ifdef RT_ALLOC_PROFILE
        rt_prof_alloc(old, osz, 0);
#endif
        rt_link_blk(old);
        rt_fail_s("bytes allocation failed");
        return;
    }
    nb->size = (size_t)nc;
    nb->cap = nc;
    rt_stat_alloc((size_t)nc, 0, 0, RT_SITE_GROW);
#ifdef RT_PROFILER
    rt_hp_blk_alloc(nb, (size_t)nc);
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_alloc(nb, (size_t)nc, 0);
#endif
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
// core: id=runtime.rt_bytes.rt_bytes_grow cost=On alloc=bounded syscalls=0 hot=none tune=doubles to a cap of 2^28; copies [0, len) only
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
#ifdef RT_PROFILER
    rt_hp_blk_alloc(nb, (size_t)nc);
#endif
#ifdef RT_ALLOC_PROFILE
    rt_prof_alloc(nb, (size_t)nc, 0);
#endif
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
// core: id=runtime.rt_bytes.rt_bytes_push_room cost=On alloc=bounded syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_bytes_free cost=O1 alloc=no syscalls=0 hot=cg-produce,cg-fetch tune=none
static inline void rt_bytes_free(rt_bytes b) {
    if (b.p == NULL) return;
    /* A buffer made in an arena is freed with the arena (rt_arena_free), not by its name. */
    if (((rt_blk*)b.p - 1)->arena != NULL) return;
    rt_free_block(b.p);
}
// core: id=runtime.rt_bytes.rt_bytes_from_str cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline rt_bytes rt_bytes_from_str(rt_str s) {
    rt_bytes b = rt_bytes_new((int64_t)s.n);
    if (s.n > 0) memcpy(b.p, s.p, s.n);
    rt_stat_copy_user((uint64_t)s.n);
    return b;
}
/* bytes_eq_str(b, s): the filled bytes of b equal the text of s. Compares in place, no allocation. */
// core: id=runtime.rt_bytes.rt_bytes_eq_str cost=On alloc=no syscalls=0 hot=none tune=none
static inline bool rt_bytes_eq_str(rt_bytes b, rt_str s) {
    return (size_t)b.n == s.n && (s.n == 0 || memcmp(b.p, s.p, s.n) == 0);
}
/* Whether the n bytes at p are well-formed UTF-8 (the text a Str holds; the interpreter's String). */
// core: id=runtime.rt_bytes.rt_utf8_ok cost=On alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_str_from_bytes cost=alloc alloc=yes syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_path_from_bytes cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline int rt_path_from_bytes(rt_bytes b, rt_str* out) {
    char* q;
    if (b.n == 0) return 3;
    if (!rt_utf8_ok(b.p, (size_t)b.n) || memchr(b.p, 0, (size_t)b.n) != NULL) return 2;
    *out = rt_str_new((size_t)b.n, &q);
    memcpy(q, b.p, (size_t)b.n);
    rt_stat_copy_user((uint64_t)b.n);
    return 0;
}
// core: id=runtime.rt_bytes.rt_bytes_len cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_bytes_len(rt_bytes b) {
    return b.n;
}
// core: id=runtime.rt_bytes.rt_bytes_get cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint8_t rt_bytes_get(rt_bytes b, int64_t i) {
    rt_bytes_chk(b, i, 1);
    return b.p[i];
}
// core: id=runtime.rt_bytes.rt_bytes_set cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_set(rt_bytes* b, int64_t i, uint8_t v) {
    rt_bytes_wchk(*b, i, 1);
    rt_bytes_wext(b, i, 1);
    b->p[i] = v;
}
// core: id=runtime.rt_bytes.rt_bytes_be_get cost=On alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_bytes_be_get(rt_bytes b, int64_t off, int w) {
    uint64_t u = 0;
    int k;
    rt_bytes_chk(b, off, w);
    for (k = 0; k < w; k++) u = (u << 8) | b.p[off + k];
    return u;
}
// core: id=runtime.rt_bytes.rt_bytes_be_put cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_be_put(rt_bytes* b, int64_t off, uint64_t u, int w) {
    int k;
    rt_bytes_wchk(*b, off, w);
    rt_bytes_wext(b, off, w);
    for (k = 0; k < w; k++) b->p[off + k] = (uint8_t)(u >> (8 * (w - 1 - k)));
}
// core: id=runtime.rt_bytes.rt_bytes_get_i16 cost=On alloc=no syscalls=0 hot=none tune=none
static inline int16_t rt_bytes_get_i16(rt_bytes b, int64_t off) {
    return (int16_t)(uint16_t)rt_bytes_be_get(b, off, 2);
}
// core: id=runtime.rt_bytes.rt_bytes_get_i32 cost=On alloc=no syscalls=0 hot=none tune=none
static inline int32_t rt_bytes_get_i32(rt_bytes b, int64_t off) {
    return (int32_t)(uint32_t)rt_bytes_be_get(b, off, 4);
}
// core: id=runtime.rt_bytes.rt_bytes_get_i64 cost=On alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_bytes_get_i64(rt_bytes b, int64_t off) {
    return (int64_t)rt_bytes_be_get(b, off, 8);
}
// core: id=runtime.rt_bytes.rt_bytes_put_i16 cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_put_i16(rt_bytes* b, int64_t off, int16_t v) {
    rt_bytes_be_put(b, off, (uint64_t)(uint16_t)v, 2);
}
// core: id=runtime.rt_bytes.rt_bytes_put_i32 cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_put_i32(rt_bytes* b, int64_t off, int32_t v) {
    rt_bytes_be_put(b, off, (uint64_t)(uint32_t)v, 4);
}
// core: id=runtime.rt_bytes.rt_bytes_put_i64 cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_put_i64(rt_bytes* b, int64_t off, int64_t v) {
    rt_bytes_be_put(b, off, (uint64_t)v, 8);
}
/* Big-endian access of any width 1..8 (R-BYT-7). The width is checked before the offset. */
// core: id=runtime.rt_bytes.rt_bytes_get_be cost=On alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_bytes_get_be(rt_bytes b, int64_t off, int64_t w) {
    if (w < 1 || w > 8) rt_fail_s("bytes width out of range");
    return (int64_t)rt_bytes_be_get(b, off, (int)w);
}
// core: id=runtime.rt_bytes.rt_bytes_put_be cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_put_be(rt_bytes* b, int64_t off, int64_t w, int64_t v) {
    if (w < 1 || w > 8) rt_fail_s("bytes width out of range");
    rt_bytes_be_put(b, off, (uint64_t)v, (int)w);
}
/* bytes_put_text_int (R-BYT-9): the decimal digits of n at off; returns the offset after them. Checked like R-BYT-4. */
// core: id=runtime.rt_bytes.rt_bytes_put_text_int cost=On alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_bytes_put_text_int(rt_bytes* b, int64_t off, int64_t n) {
    char buf[24];
    int len = snprintf(buf, sizeof buf, "%lld", (long long)n);
    rt_bytes_wchk(*b, off, (int64_t)len);
    rt_bytes_wext(b, off, (int64_t)len);
    memcpy(b->p + off, buf, (size_t)len);
    return off + (int64_t)len;
}
// core: id=runtime.rt_bytes.rt_bytes_copy cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_bytes_copy(rt_bytes* d, int64_t doff, rt_bytes s, int64_t soff, int64_t n) {
    rt_bytes_chk(s, soff, n);
    rt_bytes_wchk(*d, doff, n);
    rt_bytes_wext(d, doff, n);
    if (n > 0) memmove(d->p + doff, s.p + soff, (size_t)n);
    rt_stat_copy_user((uint64_t)n);
}
// core: id=runtime.rt_bytes.rt_bytes_eq cost=On alloc=no syscalls=0 hot=none tune=none
static inline bool rt_bytes_eq(rt_bytes a, int64_t ao, rt_bytes b, int64_t bo, int64_t n) {
    rt_bytes_chk(a, ao, n);
    rt_bytes_chk(b, bo, n);
    return n == 0 || memcmp(a.p + ao, b.p + bo, (size_t)n) == 0;
}
// core: id=runtime.rt_bytes.rt_ch64_rotl cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint64_t rt_ch64_rotl(uint64_t x, int r) {
    return (x << r) | (x >> (64 - r));
}
// core: id=runtime.rt_bytes.rt_hash64_raw cost=On alloc=no syscalls=0 hot=none tune=word-at-a-time CH64 v1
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
// core: id=runtime.rt_bytes.rt_bytes_hash64 cost=On alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_bytes_hash64(rt_bytes b, int64_t off, int64_t n) {
    rt_bytes_chk(b, off, n);
    return rt_hash64_raw(n == 0 ? (const uint8_t*)"" : b.p + off, n);
}
// core: id=runtime.rt_bytes.rt_str_hash64 cost=On alloc=no syscalls=0 hot=none tune=none
static inline int64_t rt_str_hash64(rt_str s) {
    return rt_hash64_raw(s.n == 0 ? (const uint8_t*)"" : (const uint8_t*)s.p, (int64_t)s.n);
}
/* bytes_push_be(b, w, v) and bytes_push_copy(b, src, soff, n) (R-BYT-10): appended at the filled length. */
// core: id=runtime.rt_bytes.rt_bytes_push_be cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=none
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
// core: id=runtime.rt_bytes.rt_bytes_push_copy cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=none
static inline void rt_bytes_push_copy(rt_bytes* b, rt_bytes s, int64_t soff, int64_t n) {
    int64_t off;
    rt_bytes_chk(s, soff, n);
    off = rt_bytes_push_room(b, n);
    if (n > 0) memcpy(b->p + off, s.p + soff, (size_t)n);
    rt_stat_copy_user((uint64_t)n);
}
// core: id=runtime.rt_bytes.rt_vec_grow cost=alloc alloc=yes syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_vec_oob cost=On alloc=bounded syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_bytes.rt_vec_swap_oob cost=On alloc=bounded syscalls=0 hot=none tune=none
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
