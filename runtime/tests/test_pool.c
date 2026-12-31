/* Area alloc/pool: the block list, the size-class free list (off under AddressSanitizer), rt_alloc and its counters. */
#include "harness.h"

#if RT_ASAN
#define POOL_ON 0
#else
#define POOL_ON 1
#endif

/* The payload of a block (computed from the header's address so the compiler does not size it as one rt_blk). */
static unsigned char* pay(rt_blk* b) { return (unsigned char*)b + sizeof(rt_blk); }

static __attribute__((noinline)) void fill_payload(rt_blk* b, int v, size_t n) { memset(pay(b), v, n); }

/* The class of a block for n payload bytes: the smallest power of two (at least 2^6) holding the header and the payload. */
static int expect_cls(size_t n) { int k = RT_POOL_MIN_LOG; while (((size_t)1 << k) < sizeof(rt_blk) + n) k++; return k; }

static int list_len(void) {
    int n = 0;
    for (rt_blk* b = rt_blocks; b != NULL; b = b->next) n++;
    return n;
}

static void classes_follow_the_whole_block_size(void) {
    rt_blk* a = rt_blk_get(10, 1);
    rt_blk* b = rt_blk_get(100, 1);
    rt_blk* big = rt_blk_get(((size_t)1 << RT_POOL_MAX_LOG) - sizeof(rt_blk), 1); /* exactly 64 KiB in all */
    rt_blk* over = rt_blk_get(((size_t)1 << RT_POOL_MAX_LOG) - sizeof(rt_blk) + 1, 1);
    CHECK(a != NULL && b != NULL && big != NULL && over != NULL);
    if (POOL_ON) {
        CHECK_EQ(a->cls, expect_cls(10));
        CHECK_EQ(b->cls, expect_cls(100));
        CHECK_EQ(expect_cls(64 - sizeof(rt_blk)), RT_POOL_MIN_LOG);   /* header plus payload exactly 64 bytes */
        CHECK(a->cls != b->cls);
        CHECK_EQ(big->cls, RT_POOL_MAX_LOG);
    } else {
        CHECK_EQ(a->cls, 0);
        CHECK_EQ(b->cls, 0);
        CHECK_EQ(big->cls, 0);
    }
    CHECK_EQ(over->cls, 0);                            /* above 64 KiB: never pooled */
    CHECK_EQ(a->size, 10);
    CHECK_EQ(b->size, 100);
    rt_blk_release(a); rt_blk_release(b); rt_blk_release(big); rt_blk_release(over);
}

static void a_reused_block_is_cleared_over_the_requested_length(void) {
    rt_blk* b = rt_blk_get(100, 1);
    unsigned char* p = pay(b);
    int k;
    for (k = 0; k < 100; k++) CHECK_EQ(p[k], 0);
    fill_payload(b, 0xAB, 100);
    rt_blk_release(b);
    rt_blk* c = rt_blk_get(100, 1);
    if (POOL_ON) CHECK(c == b);                        /* the pool handed the same block back */
    p = pay(c);
    for (k = 0; k < 100; k++) CHECK_EQ(p[k], 0);       /* and it reads as zero */
    rt_blk_release(c);
}

static void an_unzeroed_block_keeps_what_the_pool_held(void) {
    rt_blk* b = rt_blk_get(100, 1);
    unsigned char* p = pay(b);
    fill_payload(b, 0xCD, 100);
    rt_blk_release(b);
    rt_blk* c = rt_blk_get(100, 0);
    if (POOL_ON) {
        CHECK(c == b);
        CHECK_EQ(pay(c)[50], 0xCD); /* bytes_with_cap relies on never reading past len */
    }
    rt_blk_release(c);
}

/* B-1431: a reused pooled block smaller than the previous owner's allocation must clear the stale tail [n, cls_pay). */
static void a_smaller_reused_block_clears_the_stale_tail(void) {
    size_t cap7 = ((size_t)1 << expect_cls(9)) - sizeof(rt_blk);
    size_t cap8 = ((size_t)1 << expect_cls(73)) - sizeof(rt_blk);
    size_t k;
    CHECK_EQ(cap7, 72);
    CHECK_EQ(cap8, 200);

    /* Case 1: 72-byte block -> cap-9 block with zero=1; all bytes in [0, 72) must be 0. */
    rt_blk* b = rt_blk_get(cap7, 1);
    fill_payload(b, 0xAB, cap7);
    rt_blk_release(b);
    rt_blk* c = rt_blk_get(9, 1);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 0; k < cap7; k++) CHECK_EQ(pay(c)[k], 0);
    } else {
        for (k = 0; k < 9; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    /* Case 2: 72-byte block -> cap-9 block with zero=0 (e.g. bytes_with_cap / secret_new); [9, 72) must be 0. */
    b = rt_blk_get(cap7, 1);
    fill_payload(b, 0xAB, cap7);
    rt_blk_release(b);
    c = rt_blk_get(9, 0);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 9; k < cap7; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    /* Case 3: multi-step shrink (72 -> 20 -> 9, zero=0); [9, 72) must stay 0. */
    b = rt_blk_get(cap7, 1);
    fill_payload(b, 0xAB, cap7);
    rt_blk_release(b);
    c = rt_blk_get(20, 0);
    fill_payload(c, 0xCD, 20);
    rt_blk_release(c);
    rt_blk* d = rt_blk_get(9, 0);
    if (POOL_ON) {
        CHECK(d == b);
        for (k = 9; k < cap7; k++) CHECK_EQ(pay(d)[k], 0);
    }
    rt_blk_release(d);

    /* Case 4: class 8 (200-byte block -> 73-byte block, both zero=1 and zero=0). */
    b = rt_blk_get(cap8, 1);
    fill_payload(b, 0xEF, cap8);
    rt_blk_release(b);
    c = rt_blk_get(73, 0);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 73; k < cap8; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    b = rt_blk_get(cap8, 1);
    fill_payload(b, 0xEF, cap8);
    rt_blk_release(b);
    c = rt_blk_get(73, 1);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 0; k < cap8; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    /* Case 5: earlier owner used zero=0 (e.g. bytes_with_cap(72)); reused by zero=1 and zero=0 cap-9 blocks. */
    b = rt_blk_get(cap7, 0);
    fill_payload(b, 0xAB, cap7);
    rt_blk_release(b);
    c = rt_blk_get(9, 1);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 0; k < cap7; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    b = rt_blk_get(cap7, 0);
    fill_payload(b, 0xAB, cap7);
    rt_blk_release(b);
    c = rt_blk_get(9, 0);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 9; k < cap7; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    /* Case 6: shrink -> partial regrow -> shrink (72 -> 9 -> 40 -> 9, zero=0). */
    b = rt_blk_get(cap7, 1);
    fill_payload(b, 0xAB, cap7);
    rt_blk_release(b);
    c = rt_blk_get(9, 0);
    rt_blk_release(c);
    c = rt_blk_get(40, 0);
    fill_payload(c, 0x55, 40);
    rt_blk_release(c);
    d = rt_blk_get(9, 0);
    if (POOL_ON) {
        CHECK(d == b);
        for (k = 9; k < cap7; k++) CHECK_EQ(pay(d)[k], 0);
    }
    rt_blk_release(d);

    /* Case 7: n=0 reusing a class-6 (8-byte payload) block. */
    size_t cap6 = ((size_t)1 << RT_POOL_MIN_LOG) - sizeof(rt_blk);
    CHECK_EQ(cap6, 8);
    b = rt_blk_get(cap6, 1);
    fill_payload(b, 0x33, cap6);
    rt_blk_release(b);
    c = rt_blk_get(0, 0);
    if (POOL_ON) {
        CHECK(c == b);
        for (k = 0; k < cap6; k++) CHECK_EQ(pay(c)[k], 0);
    }
    rt_blk_release(c);

    /* Case 8: rt_bytes_new(72) -> rt_bytes_free -> rt_bytes_with_cap(9) keeps [9, 72) cleared. */
    rt_bytes b72 = rt_bytes_new(72);
    memset(b72.p, 0xAB, 72);
    rt_blk* raw72 = (rt_blk*)b72.p - 1;
    rt_bytes_free(b72);
    rt_bytes b9 = rt_bytes_with_cap(9);
    if (POOL_ON) {
        CHECK((rt_blk*)b9.p - 1 == raw72);
        for (k = 9; k < 72; k++) CHECK_EQ(b9.p[k], 0);
    }
    rt_bytes_free(b9);
}

static void a_class_keeps_at_most_RT_POOL_KEEP_blocks(void) {
    enum { N = RT_POOL_KEEP + 40 };
    static rt_blk* held[N];
    int i;
    for (i = 0; i < N; i++) held[i] = rt_blk_get(100, 1);
    for (i = 0; i < N; i++) rt_blk_release(held[i]);
    if (POOL_ON) CHECK_EQ(rt_pool_n[expect_cls(100)], RT_POOL_KEEP);  /* the rest went to free() */
    else CHECK_EQ(rt_pool_n[expect_cls(100)], 0);
    /* drain it: the next RT_POOL_KEEP gets come from the pool, in LIFO order */
    for (i = 0; i < RT_POOL_KEEP; i++) held[i] = rt_blk_get(100, 1);
    CHECK_EQ(rt_pool_n[expect_cls(100)], 0);
    for (i = 0; i < RT_POOL_KEEP; i++) rt_blk_release(held[i]);
}

static void rt_alloc_links_zeroes_and_counts(void) {
    int base = list_len();
    uint64_t allocs = rt_st_allocs, frees = rt_st_frees, live = rt_st_live;
    rt_stats_on = 1;
    unsigned char* p = (unsigned char*)rt_alloc(40);
    unsigned char* q = (unsigned char*)rt_alloc(3000);
    int k;
    for (k = 0; k < 40; k++) CHECK_EQ(p[k], 0);
    for (k = 0; k < 3000; k++) CHECK_EQ(q[k], 0);
    CHECK_EQ(list_len(), base + 2);
    CHECK_EQ(rt_st_allocs, allocs + 2);
    CHECK_EQ(rt_st_live, live + 2);
    rt_free_block(p);
    CHECK_EQ(list_len(), base + 1);
    rt_free_block(q);
    CHECK_EQ(list_len(), base);
    CHECK_EQ(rt_st_frees, frees + 2);
    CHECK_EQ(rt_st_live, live);
    rt_stats_on = 0;
}

static void unlinking_the_middle_of_the_list_keeps_it_intact(void) {
    void* a = rt_alloc(8);
    void* b = rt_alloc(8);
    void* c = rt_alloc(8);
    int base = list_len();
    rt_free_block(b);
    CHECK_EQ(list_len(), base - 1);
    CHECK(rt_blocks == (rt_blk*)c - 1);                /* newest first */
    CHECK(((rt_blk*)c - 1)->next == (rt_blk*)a - 1);
    CHECK(((rt_blk*)a - 1)->prev == (rt_blk*)c - 1);
    rt_free_block(c);
    rt_free_block(a);
}

static void frames_are_counted_and_freed_one_by_one(void) {
    uint64_t live = rt_st_live;
    rt_stats_on = 1;
    rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(sizeof(rt_fhdr) + 24, 0, sizeof(rt_fhdr));
    CHECK_EQ(f->fn, 0);                                /* the zeroed range */
    CHECK_EQ(rt_st_live, live + 1);
    rt_frame_free(f);
    CHECK_EQ(rt_st_live, live);
    rt_stats_on = 0;
}

/* Lanes 029, 140: only the bytes [zo, zo + zn) are zeroed (and counted as zeroed), and a frame freed into the class list
   comes back dirty outside that range but zero inside it. */
static void frames_zero_only_the_range_and_reuse_a_freed_frame_of_the_class(void) {
    unsigned char* a;
    unsigned char* b;
    int i;
    uint64_t z0;
    rt_stats_on = 1;
    z0 = rt_st_bytes_zeroed;
    a = (unsigned char*)rt_frame_alloc(200, 32, 40);
    CHECK_EQ(rt_st_bytes_zeroed - z0, 40);
    for (i = 0; i < 200; i++) a[i] = 0x77;
    rt_frame_free((rt_fhdr*)a);
    b = (unsigned char*)rt_frame_alloc(200, 32, 40);
#if !RT_ASAN
    CHECK(a == b);                                     /* the same class: the freed frame is reused */
#endif
    for (i = 32; i < 72; i++) CHECK_EQ(b[i], 0);       /* the range is zero again */
#if !RT_ASAN
    CHECK_EQ(b[31], 0x77);                             /* outside it the old bytes stay */
    CHECK_EQ(b[72], 0x77);
#endif
    rt_frame_free((rt_fhdr*)b);
    a = (unsigned char*)rt_frame_alloc(100000, 0, 16);    /* past the largest class: plain malloc and free */
    CHECK_EQ(a[0], 0);
    rt_frame_free((rt_fhdr*)a);
    rt_stats_on = 0;
}

/* Lane 285: a caller frees its callee with the static size (rt_frame_free_n): the frame goes back to its class and is
   counted as freed, like rt_frame_free; a frame past the largest class is a plain free. */
static void a_frame_freed_with_its_static_size_goes_back_to_its_class(void) {
    unsigned char* a;
    unsigned char* b;
    uint64_t live = rt_st_live, pooled;
    a = (unsigned char*)rt_frame_alloc(232, 0, 32);
    rt_frame_free_n((rt_fhdr*)a, 232);
    CHECK_EQ(rt_st_live, live);
    pooled = rt_st_frames_pooled;
    b = (unsigned char*)rt_frame_alloc(232, 0, 32);
#if !RT_ASAN
    CHECK(a == b);                                     /* the same class: the frame freed with its static size is reused */
    CHECK_EQ(rt_st_frames_pooled - pooled, 1);
#else
    (void)pooled;                                      /* the pool is off under the sanitizer */
#endif
    rt_frame_free_n((rt_fhdr*)b, 232);
    a = (unsigned char*)rt_frame_alloc(100000, 0, 16);
    rt_frame_free_n((rt_fhdr*)a, 100000);
    CHECK_EQ(rt_st_live, live);
}

static void release_all_frees_the_list_and_the_pool(void) {
    int k;
    rt_alloc(10); rt_alloc(5000);
    rt_blk_release(rt_blk_get(100, 1));                /* leaves one in the pool when it is on */
    rt_release_all();
    CHECK(rt_blocks == NULL);
    for (k = RT_POOL_MIN_LOG; k <= RT_POOL_MAX_LOG; k++) { CHECK(rt_pool[k] == NULL); CHECK_EQ(rt_pool_n[k], 0); CHECK(rt_fpool[k] == NULL); CHECK_EQ(rt_fpool_n[k], 0); }
}

static void asan_disables_pools_and_poisons_arena_buffers(void) {
#if defined(__has_feature)
#if __has_feature(address_sanitizer)
    CHECK_EQ(RT_ASAN, 1);
#endif
#endif
#if defined(__SANITIZE_ADDRESS__)
    CHECK_EQ(RT_ASAN, 1);
#endif
    if (RT_ASAN) {
        CHECK_EQ(POOL_ON, 0);
        CHECK_EQ(RT_FPOOL_ON, 0);
        rt_blk* b = rt_blk_get(100, 1);
        CHECK_EQ(b->cls, 0);
        rt_blk_release(b);
        CHECK_EQ(rt_pool_n[expect_cls(100)], 0);
    }
#if RT_ASAN && defined(RT_ARENA_GUARD)
    {
        int64_t ah = rt_arena_new(0, 0);
        rt_bytes ab = rt_bytes_new_in(ah, 16);
        uint8_t* ptr = ab.p;
        CHECK_EQ(__asan_address_is_poisoned(ptr), 0);
        rt_arena_free(ah);
        CHECK(__asan_address_is_poisoned(ptr) != 0);
    }
#endif
}

int main(void) {
    rt_trace_mode = 0;
    RUN(classes_follow_the_whole_block_size);
    RUN(a_reused_block_is_cleared_over_the_requested_length);
    RUN(an_unzeroed_block_keeps_what_the_pool_held);
    RUN(a_smaller_reused_block_clears_the_stale_tail);
    RUN(a_class_keeps_at_most_RT_POOL_KEEP_blocks);
    RUN(rt_alloc_links_zeroes_and_counts);
    RUN(unlinking_the_middle_of_the_list_keeps_it_intact);
    RUN(frames_are_counted_and_freed_one_by_one);
    RUN(frames_zero_only_the_range_and_reuse_a_freed_frame_of_the_class);
    RUN(a_frame_freed_with_its_static_size_goes_back_to_its_class);
    RUN(release_all_frees_the_list_and_the_pool);
    RUN(asan_disables_pools_and_poisons_arena_buffers);
    T_DONE();
}
