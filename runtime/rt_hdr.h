// area: hdr: the count header of a heap block (VALUE_LAYOUT L1, L2) and the counted Str
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
// Needs rt_types.h (rt_hdr, rt_str) and rt_alloc.h (rt_alloc, rt_free_block).
/* Lane 350 (DECISIONS 117.350 D1): the header of a counted block moved here from rt_rc.h, unchanged in layout, because a heap Str
   carries one in every program (the counted nodes of a recursive group, rt_rc.h, share it). A heap Str is ONE block: the header
   (count 1, flags 0, the static Str descriptor), then the text. `rt_str.h` points at the header; it is NULL for static text. A
   release with a NULL or an immortal header does nothing, so static text is never freed. A pinned Str (immortal bit) is never
   freed, exactly as before counting. The runtime is single-threaded, so the counts are plain increments while the shared bit is clear. */
/* Out of line: a count that would wrap panics (L2: "never wraps"). */
static inline void rt_rc_overflow(void) __attribute__((noreturn));
// core: id=runtime.rt_hdr.rt_rc_overflow cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_rc_overflow(void) {
    fflush(stdout);
    fprintf(stderr, "error: reference count overflow\n");
    exit(1);
}

// core: id=runtime.rt_hdr.rt_retain_slow cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_retain_slow(rt_hdr* h) {
    if (h->flags & RT_F_IMMORTAL) return;
    if (__atomic_fetch_add(&h->count, 1, __ATOMIC_RELAXED) == UINT32_MAX) rt_rc_overflow();
}

// core: id=runtime.rt_hdr.rt_retain cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_hdr.rt_dec_slow cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_dec_slow(rt_hdr* h) {
    if (h->flags & RT_F_IMMORTAL) return 0;
    return __atomic_fetch_sub(&h->count, 1, __ATOMIC_ACQ_REL) == 1;
}


static const rt_desc rt_str_desc = { "Str", 0, NULL, NULL };

/* No Str is longer than 2^62 bytes: out of memory first (and the compiler may rely on it, so a copy of two Str is never sized as a wrap). */
#define RT_STR_MAX ((size_t)1 << 62)
static inline void rt_str_toolong(void) __attribute__((noreturn, cold, noinline));
// core: id=runtime.rt_hdr.rt_str_toolong cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_str_toolong(void) {
    fprintf(stderr, "error: out of memory\n");
    exit(1);
}

/* A new heap Str of n bytes, count 1; *dst is the text to fill. */
// core: id=runtime.rt_hdr.rt_str_new cost=alloc alloc=yes syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_hdr.rt_str_retain cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_hdr.rt_str_release cost=O1 alloc=no syscalls=0 hot=none tune=none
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
// core: id=runtime.rt_hdr.rt_str_release_slot cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_str_release_slot(rt_str* s) {
    rt_str v = *s;
    s->h = NULL;
    rt_str_release(v);
}

/* The Str enters a holder nothing counts (a record field, a Vec, a channel, a capture, a tail-call argument): it is never freed. */
// core: id=runtime.rt_hdr.rt_str_pin cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_str_pin(rt_str s) {
    if (s.h != NULL) s.h->flags |= RT_F_IMMORTAL;
}
