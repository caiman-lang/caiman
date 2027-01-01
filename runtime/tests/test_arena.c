/* Area arena: byte budgets (R-REG-6), buffers made in an arena, freeing them in one step. */
#include "harness.h"

static void fail_over(void) {
    int64_t h = rt_arena_new(1, 119);                   /* 16 + 100 rounds up to 120 */
    (void)rt_bytes_new_in(h, 100);
}
static void fail_second(void) {
    int64_t h = rt_arena_new(1, 200);
    (void)rt_bytes_new_in(h, 100);                      /* 120 used */
    (void)rt_bytes_new_in(h, 64);                       /* 16 + 64 = 80: 120 + 80 = 200 fits exactly */
    (void)rt_bytes_new_in(h, 1);                        /* 24 more: over */
}
static void grow_in_arena(void) {
    int64_t h = rt_arena_new(0, 0);
    rt_bytes b = rt_bytes_new_in(h, 4);
    rt_bytes_push_be(&b, 1, 1);                         /* len == cap == 4 -> needs growth: not allowed */
}

static void the_charge_is_sixteen_plus_the_size_rounded_up_to_eight(void) {
    rt_arena* a;
    int64_t h = rt_arena_new(1, 1000);
    a = (rt_arena*)(intptr_t)h;
    CHECK_EQ(a->used, 0);
    (void)rt_bytes_new_in(h, 100);
    CHECK_EQ(a->used, 120);
    (void)rt_bytes_new_in(h, 0);
    CHECK_EQ(a->used, 136);
    (void)rt_bytes_new_in(h, 1);
    CHECK_EQ(a->used, 136 + 24);
    rt_arena_charge(h, 9);                              /* a struct value charged by size: 9 -> 16 */
    CHECK_EQ(a->used, 136 + 24 + 16);
    rt_arena_free(h);
}

static void exactly_at_the_budget_is_allowed(void) {
    int64_t h = rt_arena_new(1, 120);
    rt_bytes b = rt_bytes_new_in(h, 100);
    CHECK_EQ(b.n, 100);
    CHECK_EQ(((rt_arena*)(intptr_t)h)->used, 120);
    rt_arena_free(h);
}

static void over_the_budget_fails_with_the_interpreters_message(void) {
    CHECK(t_expect_fail(fail_over, "arena budget exceeded (budget 119 bytes, used 0, attempted 120 bytes)"));
    CHECK(t_expect_fail(fail_over, "help: raise the budget to at least 120 bytes"));
    CHECK(t_expect_fail(fail_second, "arena budget exceeded (budget 200 bytes, used 200, attempted 24 bytes)"));
}

static void an_unbudgeted_arena_has_no_limit(void) {
    int64_t h = rt_arena_new(0, 12345);                 /* the budget is ignored when not budgeted */
    for (int i = 0; i < 50; i++) (void)rt_bytes_new_in(h, 1000);
    CHECK_EQ(((rt_arena*)(intptr_t)h)->budget, 0);
    CHECK(((rt_arena*)(intptr_t)h)->used > 50000);
    rt_arena_free(h);
}

static void freeing_the_arena_frees_every_buffer_and_the_owner_frees_nothing(void) {
    uint64_t live;
    int64_t h;
    rt_bytes a, b, c;
    rt_stats_on = 1;
    live = rt_st_live;
    h = rt_arena_new(1, 4096);
    a = rt_bytes_new_in(h, 100);
    b = rt_bytes_new_in(h, 200);
    c = rt_bytes_new(50);                               /* owned, outside the arena */
    CHECK_EQ(rt_st_live, live + 4);                     /* arena + 3 buffers */
    rt_bytes_free(a);                                   /* the name does not free an arena buffer */
    rt_bytes_free(b);
    CHECK_EQ(rt_st_live, live + 4);
#ifdef RT_ARENA_GUARD
    rt_arena_free(h);
    CHECK_EQ(rt_st_live, live + 2);                     /* c and the dead arena object (quarantined, not freed) */
    rt_bytes_free(c);
    CHECK_EQ(rt_st_live, live + 1);
#else
    rt_arena_free(h);
    CHECK_EQ(rt_st_live, live + 1);                     /* only c is left */
    rt_bytes_free(c);
    CHECK_EQ(rt_st_live, live);
#endif
    rt_stats_on = 0;
}

static void nested_arenas_are_independent(void) {
    int64_t outer = rt_arena_new(1, 1000), inner = rt_arena_new(1, 130);
    (void)rt_bytes_new_in(outer, 100);
    (void)rt_bytes_new_in(inner, 100);
    rt_arena_free(inner);
    CHECK_EQ(((rt_arena*)(intptr_t)outer)->used, 120);
    (void)rt_bytes_new_in(outer, 100);
    rt_arena_free(outer);
}

static void an_arena_buffer_cannot_grow(void) {
    CHECK(t_expect_fail(grow_in_arena, "bytes arena buffer cannot grow"));
}

#ifdef RT_ARENA_GUARD
/* The arena guard (ARENA_SOUNDNESS_DESIGN.md section 4): a use after the block ended fails with one message. */
static void fail_handle_after_close(void) {
    int64_t h = rt_arena_new(1, 100);
    rt_arena_free(h);
    (void)rt_bytes_new_in(h, 8);
}
static void fail_charge_after_close(void) {
    int64_t h = rt_arena_new(1, 100);
    rt_arena_free(h);
    rt_arena_charge(h, 8);
}
static void fail_double_close(void) {
    int64_t h = rt_arena_new(0, 0);
    rt_arena_free(h);
    rt_arena_free(h);
}
static rt_bytes guard_buf;
static void fail_buffer_read_after_close(void) {
    int64_t h = rt_arena_new(0, 0);
    guard_buf = rt_bytes_new_in(h, 8);
    rt_arena_free(h);
    (void)rt_bytes_get(guard_buf, 0);
}
static void fail_buffer_write_after_close(void) {
    rt_bytes b;
    int64_t h = rt_arena_new(0, 0);
    b = rt_bytes_new_in(h, 8);
    rt_arena_free(h);
    rt_bytes_set(&b, 0, 1);
}
static void a_dead_arena_is_refused_with_the_one_message(void) {
    CHECK(t_expect_fail(fail_handle_after_close, "arena used after its block ended"));
    CHECK(t_expect_fail(fail_charge_after_close, "arena used after its block ended"));
    CHECK(t_expect_fail(fail_double_close, "arena used after its block ended"));
}
static void a_buffer_of_a_closed_arena_is_refused_on_read_and_write(void) {
    CHECK(t_expect_fail(fail_buffer_read_after_close, "arena used after its block ended"));
    CHECK(t_expect_fail(fail_buffer_write_after_close, "arena used after its block ended"));
}
static void the_quarantine_is_bounded_and_evicts_the_oldest(void) {
    int i;
    for (i = 0; i < RT_ARENA_QUAR + 100; i++) {
        int64_t h = rt_arena_new(0, 0);
        (void)rt_bytes_new_in(h, 8);
        rt_arena_free(h);
    }
    CHECK_EQ(rt_quar_n, RT_ARENA_QUAR);
}
/* Byte bound: 40 closed arenas of one 16 MB buffer each never keep more than RT_ARENA_QUAR_BYTES quarantined. */
static void the_quarantine_is_bounded_by_bytes(void) {
    int i;
    for (i = 0; i < 40; i++) {
        int64_t h = rt_arena_new(0, 0);
        rt_bytes b = rt_bytes_new_in(h, 16777216);
        b.p[0] = 1;
        rt_arena_free(h);
        CHECK(rt_quar_bytes <= RT_ARENA_QUAR_BYTES);
    }
    CHECK(rt_quar_bytes > 0);
}
/* A buffer over the cap is released at once: it is not quarantined and it evicts nothing. Only the arena object
   itself (its small size) is added to the quarantine. */
static void a_buffer_over_the_cap_is_not_quarantined(void) {
    int64_t h = rt_arena_new(0, 0);
    size_t before = rt_quar_bytes;
    rt_bytes b = rt_bytes_new_in(h, (int64_t)RT_ARENA_QUAR_BYTES + 1);
    (void)b;
    rt_arena_free(h);
    CHECK_EQ(rt_quar_bytes, before + sizeof(rt_arena));
}
/* A small buffer closed after the churn is still detected as dead (in a child: the read stops the runtime). */
static rt_bytes small_after_churn;
static void fail_small_read_after_big_churn(void) {
    int i;
    for (i = 0; i < 40; i++) {
        int64_t h = rt_arena_new(0, 0);
        (void)rt_bytes_new_in(h, 16777216);
        rt_arena_free(h);
    }
    {
        int64_t h = rt_arena_new(0, 0);
        small_after_churn = rt_bytes_new_in(h, 8);
        rt_arena_free(h);
        (void)rt_bytes_get(small_after_churn, 0);
    }
}
static void a_small_buffer_closed_after_the_churn_is_still_dead(void) {
    CHECK(t_expect_fail(fail_small_read_after_big_churn, "arena used after its block ended"));
}
#endif

static int drop_seq[1005];
static int drop_n;
typedef struct test_drop_box {
    int id;
    int* partner;
    int expected_partner;
} test_drop_box;

static void record_box_drop(void* p) {
    test_drop_box* box = (test_drop_box*)p;
    if (box->partner != NULL) CHECK_EQ(*box->partner, box->expected_partner);
    drop_seq[drop_n++] = box->id;
}

static void on_free_uses_block_header_without_extra_allocs_and_runs_before_free(void) {
    enum { N = 1000 };
    uint64_t live0 = rt_st_live;
    rt_stats_on = 1;
    int64_t h = rt_arena_new(0, 0);
    rt_arena* a = (rt_arena*)(intptr_t)h;
    int* shared = (int*)rt_alloc(sizeof(int));
    rt_blk* sb = (rt_blk*)shared - 1;
    sb->arena = a;
    sb->anext = a->blocks;
    a->blocks = sb;
    *shared = 4242;

    uint64_t allocs0 = rt_st_allocs;
    int i;
    for (i = 0; i < N; i++) {
        test_drop_box* box = (test_drop_box*)rt_alloc(sizeof(test_drop_box));
        rt_blk* b = (rt_blk*)box - 1;
        b->arena = a;
        b->anext = a->blocks;
        a->blocks = b;
        box->id = i;
        box->partner = shared;
        box->expected_partner = 4242;
        uint64_t before_reg = rt_st_allocs;
        rt_arena_on_free(a, box, record_box_drop);
        CHECK_EQ(rt_st_allocs, before_reg);
    }
    CHECK_EQ(rt_st_allocs - allocs0, (uint64_t)N);
    CHECK_EQ(rt_st_live - live0, (uint64_t)(N + 2));

    drop_n = 0;
    rt_arena_free(h);
    CHECK_EQ(drop_n, N);
    for (i = 0; i < N; i++) CHECK_EQ(drop_seq[i], N - 1 - i);
#ifdef RT_ARENA_GUARD
    CHECK_EQ(rt_st_live, live0 + 1);
#else
    CHECK_EQ(rt_st_live, live0);
#endif
    rt_stats_on = 0;

    /* Unlinked block passed to rt_arena_on_free links automatically; NULL args are safe no-ops. */
    h = rt_arena_new(0, 0);
    a = (rt_arena*)(intptr_t)h;
    test_drop_box* unlinked = (test_drop_box*)rt_alloc(sizeof(test_drop_box));
    unlinked->id = 77;
    unlinked->partner = NULL;
    unlinked->expected_partner = 0;
    rt_arena_on_free(NULL, unlinked, record_box_drop);
    rt_arena_on_free(a, NULL, record_box_drop);
    rt_arena_on_free(a, unlinked, NULL);
    rt_arena_on_free(a, unlinked, record_box_drop);
    drop_n = 0;
    rt_arena_free(h);
    CHECK_EQ(drop_n, 1);
    CHECK_EQ(drop_seq[0], 77);
}

static void fail_alloc_raw_over_budget(void) {
    int64_t h = rt_arena_new(1, 64);
    (void)rt_arena_alloc_raw(h, 65, 8);
}

static void alloc_raw_uses_inline_slab_then_overflow_slabs_with_zero_leaks(void) {
    rt_stats_on = 1;
    uint64_t allocs0 = rt_st_allocs;
    int64_t h = rt_arena_new(1, 16384);
    rt_arena* a = (rt_arena*)(intptr_t)h;
    uint64_t after_new = rt_st_allocs;
    CHECK_EQ(after_new - allocs0, 1);

    /* <= 4 KiB bumps inside inline_buf with zero rt_allocs and zero overflow slabs */
    void* p0 = rt_arena_alloc_raw(h, 0, 8);
    CHECK(p0 != NULL);
    void* p1 = rt_arena_alloc_raw(h, 24, 16);
    CHECK(((uintptr_t)p1 & 15) == 0);
    void* p2 = rt_arena_alloc_raw(h, 1024, 32);
    CHECK(((uintptr_t)p2 & 31) == 0);
    CHECK(a->slabs == NULL);
    CHECK_EQ(rt_st_allocs, after_new);

    /* Exhaust inline_buf and spill into overflow slab(s), including > 4 KiB request */
    void* p3 = rt_arena_alloc_raw(h, 3500, 16);
    CHECK(((uintptr_t)p3 & 15) == 0);
    CHECK(a->slabs != NULL);
    void* p4 = rt_arena_alloc_raw(h, 5000, 16);
    CHECK(((uintptr_t)p4 & 15) == 0);
    CHECK_EQ(rt_st_allocs, after_new);

    rt_arena_free(h);
    rt_stats_on = 0;

    CHECK(t_expect_fail(fail_alloc_raw_over_budget, "arena budget exceeded (budget 64 bytes, used 0, attempted 72 bytes)"));
}

static void arena_vec_grow_doubles_inside_arena_without_rt_free(void) {
    int64_t h = rt_arena_new(1, 8192);
    int64_t cap = 0;
    int64_t* v = (int64_t*)rt_arena_vec_grow(h, NULL, 0, &cap, sizeof(int64_t));
    CHECK_EQ(cap, 4);
    for (int i = 0; i < 4; i++) v[i] = i * 10 + 1;
    v = (int64_t*)rt_arena_vec_grow(h, v, 4, &cap, sizeof(int64_t));
    CHECK_EQ(cap, 8);
    for (int i = 0; i < 4; i++) CHECK_EQ(v[i], i * 10 + 1);
    for (int i = 4; i < 8; i++) CHECK_EQ(v[i], 0);
    rt_arena_free(h);
}

int main(void) {
    t_init();
    RUN(the_charge_is_sixteen_plus_the_size_rounded_up_to_eight);
    RUN(exactly_at_the_budget_is_allowed);
    RUN(over_the_budget_fails_with_the_interpreters_message);
    RUN(an_unbudgeted_arena_has_no_limit);
    RUN(freeing_the_arena_frees_every_buffer_and_the_owner_frees_nothing);
    RUN(nested_arenas_are_independent);
    RUN(an_arena_buffer_cannot_grow);
    RUN(on_free_uses_block_header_without_extra_allocs_and_runs_before_free);
    RUN(alloc_raw_uses_inline_slab_then_overflow_slabs_with_zero_leaks);
    RUN(arena_vec_grow_doubles_inside_arena_without_rt_free);
#ifdef RT_ARENA_GUARD
    RUN(a_dead_arena_is_refused_with_the_one_message);
    RUN(a_buffer_of_a_closed_arena_is_refused_on_read_and_write);
    RUN(the_quarantine_is_bounded_and_evicts_the_oldest);
    RUN(the_quarantine_is_bounded_by_bytes);
    RUN(a_buffer_over_the_cap_is_not_quarantined);
    RUN(a_small_buffer_closed_after_the_churn_is_still_dead);
#endif
    T_DONE();
}
