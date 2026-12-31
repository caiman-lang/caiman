// area: rc: counted heap nodes (VALUE_LAYOUT L1, L2, L4): header, retain, release, iterative drop, sharing
// Part of the embedded C runtime, but NOT listed in runtime/rt.h: build.rs embeds it as runtime_rc.c and cgen.rs adds it to
// a program only when the program has a recursive type group (so the C of every other program stays byte-identical).
// Needs rt_hdr.h (rt_hdr, retain, rt_alloc). Lines starting with // are not embedded.
/* Every type of a recursive group (DECISIONS 107.3) is a pointer to one of these nodes. Word 0 of the header is a 32-bit
   count and 32-bit flags, word 1 points at the type's descriptor (name, size, drop glue, share glue). Flag bit 0 is the
   shared bit (a node first sent or captured by a spawn: counts are atomic from then on, L2), bit 1 the immortal bit
   (a static nullary variant: never counted, never freed). NULL is the `None` of an `Option[group type]` (L4), so retain
   and release accept it. A node is immutable once built, so counts alone reclaim it (no cycle can form, R-OWN-8). */
// core: id=runtime.rt_rc.rt_node_new cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void* rt_node_new(size_t n, const rt_desc* d) {
    rt_hdr* h = (rt_hdr*)rt_alloc(n);
    h->count = 1;
    h->flags = 0;
    h->desc = d;
    return h;
}

/* A dead node joins the worklist through its first word (count and flags are dead with it); its descriptor stays. */
// core: id=runtime.rt_rc.rt_dead_push cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_dead_push(rt_hdr* h, void** wl) {
    *(void**)h = *wl;
    *wl = h;
}

/* The drop glue of a node calls this for each child it holds: the child's count falls, and a child that reaches zero
   waits on the worklist instead of being freed by recursion, so a list of 10^6 nodes does not grow the C stack. */
// core: id=runtime.rt_rc.rt_dec_push cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline void rt_dec_push(void* p, void** wl) {
    rt_hdr* h = (rt_hdr*)p;
    if (h == NULL) return;
    if (__builtin_expect(h->flags == 0, 1)) {
        if (--h->count != 0) return;
    } else if (!rt_dec_slow(h)) {
        return;
    }
    rt_dead_push(h, wl);
}

// core: id=runtime.rt_rc.rt_rc_drain cost=On alloc=no syscalls=0 hot=none tune=none
static inline __attribute__((noinline)) void rt_rc_drain(void** wl) {
    while (*wl != NULL) {
        rt_hdr* n = (rt_hdr*)*wl;
        *wl = *(void**)n;
        n->desc->drop(n, wl);
    }
}

// core: id=runtime.rt_rc.rt_release cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_release(void* p) {
    void* wl = NULL;
    rt_dec_push(p, &wl);
    if (wl != NULL) rt_rc_drain(&wl);
}

/* Releases the pointer in a place and empties the place (idempotent: a cancelled frame's drop sees NULL). */
// core: id=runtime.rt_rc.rt_release_slot cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_release_slot(void** slot) {
    void* p = *slot;
    *slot = NULL;
    rt_release(p);
}

/* Sharing (R-SND-2, L2): marks every node reachable from p shared, so the counts are atomic once another shard holds
   the value. Idempotent and complete: a shared node's children are shared already, so the walk stops there. The walk
   uses an explicit stack (not the C stack). Called by the sender before the value is published. */
// core: id=runtime.rt_rc.rt_share_push cost=O1 alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_share_push(void* p, void*** stk, size_t* n, size_t* cap) {
    rt_hdr* h = (rt_hdr*)p;
    if (h == NULL || (h->flags & (RT_F_SHARED | RT_F_IMMORTAL))) return;
    if (*n == *cap) {
        *cap = *cap ? *cap * 2 : 64;
        *stk = (void**)realloc(*stk, *cap * sizeof(void*));
        if (*stk == NULL) { fprintf(stderr, "error: out of memory\n"); exit(1); }
    }
    (*stk)[(*n)++] = p;
}

// core: id=runtime.rt_rc.rt_share_run cost=On alloc=no syscalls=0 hot=none tune=none
static inline __attribute__((noinline)) void rt_share_run(void*** stk, size_t* n, size_t* cap) {
    while (*n > 0) {
        rt_hdr* h = (rt_hdr*)(*stk)[--*n];
        if (h->flags & (RT_F_SHARED | RT_F_IMMORTAL)) continue;
        h->flags |= RT_F_SHARED;
        h->desc->share(h, stk, n, cap);
    }
    free(*stk);
    *stk = NULL;
    *cap = 0;
}

// core: id=runtime.rt_rc.rt_share cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_share(void* p) {
    void** stk = NULL;
    size_t n = 0, cap = 0;
    rt_share_push(p, &stk, &n, &cap);
    if (n > 0) rt_share_run(&stk, &n, &cap);
}

#define RT_NOP(x) ((void)0)
#define RT_RELEASE_SLOT(p) rt_release_slot((void**)(p))
