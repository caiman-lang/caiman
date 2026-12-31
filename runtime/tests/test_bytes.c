/* Area bytes: Bytes buffers (zeroed, with_cap/unzeroed, growth, slices, big-endian access, copies) and their checks. */
#include "harness.h"

static void fill(rt_bytes b, uint8_t seed) { for (int64_t i = 0; i < b.n; i++) b.p[i] = (uint8_t)(seed + i); }

static void new_is_zeroed_and_full_even_from_a_dirty_pool(void) {
    rt_bytes a = rt_bytes_new(200);
    CHECK_EQ(a.n, 200);
    CHECK_EQ(rt_bytes_cap(a), 200);
    memset(a.p, 0xEE, 200);
    rt_bytes_free(a);
    rt_bytes b = rt_bytes_new(200);                     /* from the pool when it is on */
    for (int64_t i = 0; i < 200; i++) CHECK_EQ(rt_bytes_get(b, i), 0);
    rt_bytes_free(b);
    rt_bytes z = rt_bytes_new(0);
    CHECK_EQ(z.n, 0);
    CHECK_EQ(rt_bytes_cap(z), 0);
    rt_bytes_free(z);
}

static void with_cap_is_empty_and_its_data_is_not_readable_until_written(void) {
    rt_bytes b = rt_bytes_with_cap(64);
    CHECK_EQ(b.n, 0);
    CHECK_EQ(rt_bytes_cap(b), 64);
    CHECK_EQ(rt_bytes_len(b), 0);
    rt_bytes_set(&b, 0, 7);                             /* off == len extends the length by one */
    CHECK_EQ(b.n, 1);
    CHECK_EQ(rt_bytes_get(b, 0), 7);
    rt_bytes_free(b);
}

static void reading_the_unwritten_part_of_a_with_cap_buffer(void) {
    rt_bytes b = rt_bytes_with_cap(64);
    (void)rt_bytes_get(b, 0);                           /* len 0: out of range, whatever the capacity */
}
static void writing_past_the_length_is_an_error(void) {
    rt_bytes b = rt_bytes_with_cap(64);
    rt_bytes_set(&b, 1, 7);                             /* off > len */
}
static void writing_past_the_capacity_is_an_error(void) {
    rt_bytes b = rt_bytes_new(4);
    rt_bytes_set(&b, 4, 7);                             /* off + 1 > cap */
}
static void checks_report_the_range_message(void) {
    CHECK(t_expect_fail(reading_the_unwritten_part_of_a_with_cap_buffer, "bytes index out of range"));
    CHECK(t_expect_fail(writing_past_the_length_is_an_error, "bytes index out of range"));
    CHECK(t_expect_fail(writing_past_the_capacity_is_an_error, "bytes index out of range"));
}

static void growth_doubles_or_takes_the_need_and_keeps_the_contents(void) {
    rt_bytes b = rt_bytes_with_cap(4);
    rt_bytes_push_be(&b, 4, 0x01020304);
    CHECK_EQ(rt_bytes_cap(b), 4);                       /* fits: no growth */
    rt_bytes_push_be(&b, 1, 5);
    CHECK_EQ(rt_bytes_cap(b), 8);                       /* max(2 * 4, 5) */
    CHECK_EQ(b.n, 5);
    rt_bytes_push_be(&b, 8, 0x1122334455667788LL);
    CHECK_EQ(rt_bytes_cap(b), 16);                      /* max(16, 13) */
    rt_bytes big = rt_bytes_new(100);
    fill(big, 1);
    rt_bytes_push_copy(&b, big, 0, 100);                /* need 113 > 2 * 16 */
    CHECK_EQ(rt_bytes_cap(b), 113);
    CHECK_EQ(b.n, 113);
    CHECK_EQ(rt_bytes_get_i32(b, 0), 0x01020304);
    CHECK_EQ(rt_bytes_get(b, 4), 5);
    CHECK_EQ(rt_bytes_get_i64(b, 5), 0x1122334455667788LL);
    CHECK_EQ(rt_bytes_get(b, 13), 1);
    CHECK_EQ(rt_bytes_get(b, 112), 100);
    rt_bytes_free(b);
    rt_bytes_free(big);
}

static void clear_keeps_capacity(void) {
    rt_bytes b = rt_bytes_with_cap(32);
    rt_bytes_push_be(&b, 8, 1);
    rt_bytes_clear(&b);
    CHECK_EQ(b.n, 0);
    CHECK_EQ(rt_bytes_cap(b), 32);
    rt_bytes_push_be(&b, 2, 0x0102);
    CHECK_EQ(rt_bytes_cap(b), 32);
    rt_bytes_free(b);
}

static void growth_past_two_to_the_28_fails_before_allocating(void) {
    rt_bytes b = rt_bytes_with_cap(8);
    rt_bytes_push_room(&b, RT_BYTES_MAX + 1);
}
static void a_negative_size_fails(void) { (void)rt_bytes_new(-1); }
static void a_negative_capacity_fails(void) { (void)rt_bytes_with_cap(-1); }
static void a_capacity_past_two_to_the_28_fails(void) { (void)rt_bytes_with_cap(RT_BYTES_MAX + 1); }
static void size_limit_errors(void) {
    CHECK(t_expect_fail(growth_past_two_to_the_28_fails_before_allocating, "bytes size out of range"));
    CHECK(t_expect_fail(a_negative_size_fails, "bytes size out of range"));
    CHECK(t_expect_fail(a_negative_capacity_fails, "bytes size out of range"));
    CHECK(t_expect_fail(a_capacity_past_two_to_the_28_fails, "bytes size out of range"));
}

static void a_slice_is_a_checked_view_that_shares_the_data(void) {
    rt_bytes b = rt_bytes_new(16);
    fill(b, 10);
    rt_bytes s = rt_slice_chk(b, 4, 8);
    CHECK_EQ(s.n, 8);
    CHECK(s.p == b.p + 4);
    CHECK_EQ(rt_bytes_get(s, 0), 14);
    CHECK_EQ(rt_bytes_get(s, 7), 21);
    rt_bytes t = rt_slice_chk(s, 2, 3);                 /* a slice of a slice, checked against the slice */
    CHECK_EQ(rt_bytes_get(t, 0), 16);
    rt_bytes e = rt_slice_chk(b, 16, 0);                /* empty at the end is allowed */
    CHECK_EQ(e.n, 0);
    rt_bytes_free(b);
}
static void a_slice_past_the_end_fails(void) { rt_bytes b = rt_bytes_new(16); (void)rt_slice_chk(b, 10, 7); }
static void a_slice_of_a_slice_cannot_see_past_its_own_length(void) {
    rt_bytes b = rt_bytes_new(16);
    rt_bytes s = rt_slice_chk(b, 0, 4);
    (void)rt_bytes_get(s, 4);
}
static void a_negative_slice_offset_fails(void) { rt_bytes b = rt_bytes_new(16); (void)rt_slice_chk(b, -1, 2); }
static void slice_errors(void) {
    CHECK(t_expect_fail(a_slice_past_the_end_fails, "bytes index out of range"));
    CHECK(t_expect_fail(a_slice_of_a_slice_cannot_see_past_its_own_length, "bytes index out of range"));
    CHECK(t_expect_fail(a_negative_slice_offset_fails, "bytes index out of range"));
}

static void big_endian_widths_one_to_eight_round_trip(void) {
    rt_bytes b = rt_bytes_new(32);
    for (int w = 1; w <= 8; w++) {
        uint64_t mask = w == 8 ? ~0ULL : ((1ULL << (8 * w)) - 1);
        uint64_t v = 0x8899AABBCCDDEEFFULL & mask;
        rt_bytes_put_be(&b, 3, w, (int64_t)v);
        CHECK(rt_bytes_be_get(b, 3, w) == v);
        CHECK_EQ(b.p[3], (uint8_t)(v >> (8 * (w - 1))));            /* most significant byte first */
        CHECK_EQ(b.p[3 + w - 1], (uint8_t)v);
        CHECK_EQ(rt_bytes_get_be(b, 3, w), (int64_t)(w == 8 ? (int64_t)v : (int64_t)v));
    }
    rt_bytes_put_i16(&b, 0, -2);
    CHECK_EQ(rt_bytes_get_i16(b, 0), -2);
    CHECK_EQ(b.p[0], 0xFF);
    rt_bytes_put_i32(&b, 4, -123456);
    CHECK_EQ(rt_bytes_get_i32(b, 4), -123456);
    rt_bytes_put_i64(&b, 8, INT64_MIN);
    CHECK_EQ(rt_bytes_get_i64(b, 8), INT64_MIN);
    rt_bytes_free(b);
}
static void width_zero_fails(void) { rt_bytes b = rt_bytes_new(16); (void)rt_bytes_get_be(b, 0, 0); }
static void width_nine_fails_before_the_offset_is_checked(void) { rt_bytes b = rt_bytes_new(16); rt_bytes_put_be(&b, 1000, 9, 0); }
static void width_errors(void) {
    CHECK(t_expect_fail(width_zero_fails, "bytes width out of range"));
    CHECK(t_expect_fail(width_nine_fails_before_the_offset_is_checked, "bytes width out of range"));
}

static void put_text_int_writes_decimal_digits_and_returns_the_next_offset(void) {
    rt_bytes b = rt_bytes_with_cap(40);
    int64_t o = rt_bytes_put_text_int(&b, 0, 12345);
    CHECK_EQ(o, 5);
    o = rt_bytes_put_text_int(&b, o, -7);
    CHECK_EQ(o, 7);
    o = rt_bytes_put_text_int(&b, o, INT64_MIN);
    CHECK_EQ(o, 7 + 20);
    CHECK(memcmp(b.p, "12345-7-9223372036854775808", 27) == 0);
    CHECK_EQ(b.n, 27);
    rt_bytes_free(b);
}

static void copy_eq_and_overlap(void) {
    rt_bytes a = rt_bytes_new(16), b = rt_bytes_new(16);
    fill(a, 0);
    rt_bytes_copy(&b, 2, a, 4, 8);
    CHECK(rt_bytes_eq(b, 2, a, 4, 8));
    CHECK(!rt_bytes_eq(b, 0, a, 0, 8));
    CHECK(rt_bytes_eq(a, 0, a, 0, 0));                  /* n == 0 compares equal */
    rt_bytes_copy(&a, 1, a, 0, 8);                      /* overlapping: memmove semantics */
    for (int i = 0; i < 8; i++) CHECK_EQ(a.p[1 + i], i);
    rt_bytes w = rt_bytes_with_cap(8);
    rt_bytes_copy(&w, 0, a, 0, 5);                      /* a copy into the unfilled part extends the length */
    CHECK_EQ(w.n, 5);
    rt_bytes_free(a); rt_bytes_free(b); rt_bytes_free(w);
}

static void from_str_copies_the_text(void) {
    rt_str s = {"hello", 5, NULL};
    rt_bytes b = rt_bytes_from_str(s);
    CHECK_EQ(b.n, 5);
    CHECK(memcmp(b.p, "hello", 5) == 0);
    rt_bytes_free(b);
}

/* path_from_bytes (lane 074): 0 with a copy of valid text, 3 (Short) for empty bytes, 2 (Format) for non-UTF-8 or a 0 byte. */
static void path_from_bytes_copies_valid_text_and_refuses_the_rest(void) {
    rt_str out = {NULL, 0, NULL};
    rt_bytes ok = rt_bytes_from_str((rt_str){"caf\xC3\xA9", 5, NULL});
    CHECK_EQ(rt_path_from_bytes(ok, &out), 0);
    CHECK_EQ(out.n, 5);
    CHECK(out.p != (const char*)ok.p && memcmp(out.p, ok.p, 5) == 0);   /* a copy, not a view */
    rt_str_release(out);
    rt_bytes ab = rt_bytes_from_str((rt_str){"a/b.txt", 7, NULL});
    CHECK_EQ(rt_path_from_bytes(ab, &out), 0);
    CHECK(out.n == 7 && memcmp(out.p, "a/b.txt", 7) == 0);
    rt_str_release(out);
    rt_bytes e = rt_bytes_new(0);
    CHECK_EQ(rt_path_from_bytes(e, &out), 3);                           /* Short */
    rt_bytes ff = rt_bytes_new(1);
    ff.p[0] = 0xFF;
    CHECK_EQ(rt_path_from_bytes(ff, &out), 2);                          /* Format: not UTF-8 */
    rt_bytes nul = rt_bytes_from_str((rt_str){"a\0b", 3, NULL});
    CHECK_EQ(rt_path_from_bytes(nul, &out), 2);                         /* Format: a 0 byte */
    rt_bytes_free(ok); rt_bytes_free(ab); rt_bytes_free(ff); rt_bytes_free(nul);
}

static void str_from_bytes_copies_valid_text_and_refuses_the_rest(void) {
    rt_str out = {NULL, 0, NULL};
    rt_bytes ok = rt_bytes_from_str((rt_str){"caf\xC3\xA9", 5, NULL});
    CHECK_EQ(rt_str_from_bytes(ok, &out), 0);
    CHECK_EQ(out.n, 5);
    CHECK(out.p != (const char*)ok.p && memcmp(out.p, ok.p, 5) == 0);   /* a copy, not a view */
    rt_bytes e = rt_bytes_from_str((rt_str){"", 0, NULL});
    CHECK_EQ(rt_str_from_bytes(e, &out), 0);                            /* the empty Bytes is the empty text */
    CHECK_EQ(out.n, 0);
    CHECK(rt_utf8_ok((const unsigned char*)"a", 1));
    CHECK(!rt_utf8_ok((const unsigned char*)"\xFF", 1));                /* not a lead byte */
    CHECK(!rt_utf8_ok((const unsigned char*)"\xC3", 1));                /* cut short */
    CHECK(!rt_utf8_ok((const unsigned char*)"\xC0\x80", 2));            /* overlong */
    CHECK(!rt_utf8_ok((const unsigned char*)"\xED\xA0\x80", 3));        /* a surrogate */
    CHECK(!rt_utf8_ok((const unsigned char*)"\xF4\x90\x80\x80", 4));    /* above U+10FFFF */
    CHECK(rt_utf8_ok((const unsigned char*)"\xF0\x9F\x98\x80", 4));     /* U+1F600 */
    rt_bytes bad = rt_bytes_from_str((rt_str){"\xFF", 1, NULL});
    CHECK_EQ(rt_str_from_bytes(bad, &out), 1);
    rt_bytes_free(ok); rt_bytes_free(e); rt_bytes_free(bad);
}

static void bytes_eq_str_compares_in_place(void) {
    rt_bytes b = rt_bytes_from_str((rt_str){"open", 4, NULL});
    rt_bytes e = rt_bytes_from_str((rt_str){"", 0, NULL});
    CHECK(rt_bytes_eq_str(b, (rt_str){"open", 4, NULL}));
    CHECK(!rt_bytes_eq_str(b, (rt_str){"shut", 4, NULL}));
    CHECK(!rt_bytes_eq_str(b, (rt_str){"opened", 6, NULL}));
    CHECK(!rt_bytes_eq_str(b, (rt_str){"", 0, NULL}));
    CHECK(rt_bytes_eq_str(e, (rt_str){"", 0, NULL}));
    CHECK(!rt_bytes_eq_str(e, (rt_str){"x", 1, NULL}));
    rt_bytes_free(b); rt_bytes_free(e);
}

static void freeing_returns_the_live_count(void) {
    uint64_t live;
    rt_stats_on = 1;
    live = rt_st_live;
    rt_bytes a = rt_bytes_new(100), b = rt_bytes_with_cap(100);
    CHECK_EQ(rt_st_live, live + 2);
    rt_bytes_push_copy(&b, a, 0, 100);
    rt_bytes_push_be(&b, 1, 1);                         /* grows: the old block is freed, the new one counted */
    CHECK_EQ(rt_st_live, live + 2);
    rt_bytes_free(a); rt_bytes_free(b);
    CHECK_EQ(rt_st_live, live);
    rt_bytes moved = {NULL, 0};
    rt_bytes_free(moved);                               /* a moved-from name frees nothing */
    rt_stats_on = 0;
}

static void an_empty_buffer_has_no_block_and_still_grows_on_a_push(void) {
    rt_bytes_free((rt_bytes){NULL, 0});
    rt_blk* head = rt_blocks;
    rt_bytes z = rt_bytes_new(0);
    CHECK(z.p == NULL);
    CHECK(rt_blocks == head);                           /* no block was made */
    CHECK_EQ(rt_bytes_len(z), 0);
    CHECK_EQ(rt_bytes_cap(z), 0);
    CHECK(rt_bytes_eq(z, 0, z, 0, 0));
    rt_bytes_push_be(&z, 2, 0x0102);                    /* a push on {NULL, 0} allocates */
    CHECK_EQ(z.n, 2);
    CHECK_EQ(rt_bytes_get(z, 0), 1);
    CHECK_EQ(rt_bytes_get(z, 1), 2);
    rt_bytes src = rt_bytes_from_str((rt_str){"abc", 3, NULL});
    rt_bytes y = rt_bytes_new(0);
    rt_bytes_push_copy(&y, src, 0, 3);
    CHECK_EQ(y.n, 3);
    CHECK_EQ(rt_bytes_get(y, 2), 'c');
    rt_bytes e = rt_bytes_from_str((rt_str){"", 0, NULL});
    CHECK(e.p == NULL);
    rt_bytes_copy(&y, 0, e, 0, 0);                      /* a zero-length copy from an empty buffer */
    CHECK_EQ(y.n, 3);
    rt_bytes_free(z); rt_bytes_free(y); rt_bytes_free(src); rt_bytes_free(e);
    CHECK(rt_blocks == head);
}
/* Lane 213 (B-535): bytes_with_cap(0) is the empty buffer {NULL, 0} of bytes_new(0): no block, nothing counted. */
static void with_cap_zero_has_no_block_and_still_grows_on_a_push(void) {
    rt_blk* head = rt_blocks;
    uint64_t allocs, live;
    rt_stats_on = 1;
    allocs = rt_st_allocs;
    live = rt_st_live;
    rt_bytes z = rt_bytes_with_cap(0);
    CHECK(z.p == NULL);
    CHECK_EQ(z.n, 0);
    CHECK_EQ(rt_bytes_cap(z), 0);
    CHECK_EQ(rt_st_allocs, allocs);                     /* nothing counted */
    CHECK(rt_blocks == head);                           /* no block was made */
    rt_bytes_push_be(&z, 1, 7);                         /* a push on {NULL, 0} grows it */
    CHECK(z.p != NULL);
    CHECK_EQ(z.n, 1);
    CHECK_EQ(rt_bytes_cap(z), 1);
    CHECK_EQ(rt_bytes_get(z, 0), 7);
    CHECK_EQ(rt_st_allocs, allocs + 1);
    rt_bytes_free(z);
    CHECK(rt_blocks == head);
    CHECK_EQ(rt_st_live, live);
    rt_stats_on = 0;
}

/* Lane 213 (B-038): growth copies [0, len) into the new block and counts it in bytes_copied (and bytes_copied_user);
   it asks for an unzeroed block, so bytes_zeroed does not move. From cap 1 to cap 1024 the copies are 1 + 2 + ... + 512. */
static void growth_counts_its_copy_and_zeroes_nothing(void) {
    uint64_t copied, user, zeroed;
    rt_stats_on = 1;
    rt_bytes b = rt_bytes_with_cap(1);
    copied = rt_st_bytes_copied;
    user = rt_st_copy_user;
    zeroed = rt_st_bytes_zeroed;
    for (int i = 0; i < 1024; i++) rt_bytes_push_be(&b, 1, (uint64_t)(i & 0xff));
    CHECK_EQ(rt_bytes_cap(b), 1024);
    CHECK_EQ(rt_st_bytes_copied - copied, 1023);
    CHECK_EQ(rt_st_copy_user - user, 1023);
    CHECK_EQ(rt_st_bytes_zeroed - zeroed, 0);
    for (int i = 0; i < 1024; i++) CHECK_EQ(rt_bytes_get(b, i), i & 0xff);
    rt_bytes_free(b);
    rt_stats_on = 0;
}

/* Lane 488 (B-1596, ruling 118.16 P2): a buffer whose capacity is 1 MiB or more grows in place (realloc), and the old block
   is counted freed before the new capacity is counted allocated, so peak_live_bytes passes the bytes live apart from the
   buffer by the new capacity only (the copy path held the old and the new block together). Every other counter moves as
   the copy path moves it: one alloc, one free, one growth, the length counted as copied (a logical copy, lane 213). */
static uint8_t t_pat(int64_t i) { return (uint8_t)((i * 7 + 3) & 0xff); }
typedef struct { uint64_t allocs, frees, live, grow, copied, user, bnew, zeroed, other, peak; int64_t cap; } t_grow_rec;
/* Fills a buffer of capacity cap0 to its capacity with the pattern, then pushes w bytes (w = 1: a doubling) through
   rt_bytes_push_room and writes 0xAB in the first of them; returns the counter deltas and the peak over the growth. */
static t_grow_rec t_grow_from(int64_t cap0, int64_t w) {
    t_grow_rec r;
    rt_bytes b = rt_bytes_with_cap(cap0);
    for (int64_t i = 0; i < cap0; i++) b.p[i] = t_pat(i);
    b.n = cap0;
    uint64_t allocs = rt_st_allocs, frees = rt_st_frees, live = rt_st_live, grow = rt_st_site[RT_SITE_GROW];
    uint64_t copied = rt_st_bytes_copied, user = rt_st_copy_user, bnew = rt_st_bytes_new, zeroed = rt_st_bytes_zeroed;
    r.other = rt_st_live_bytes - (uint64_t)cap0;          /* the bytes live apart from this buffer */
    rt_st_peak_bytes = rt_st_live_bytes;                  /* the high-water mark over this growth only */
    int64_t off = rt_bytes_push_room(&b, w);
    b.p[off] = 0xAB;
    r.peak = rt_st_peak_bytes;
    r.cap = rt_bytes_cap(b);
    r.allocs = rt_st_allocs - allocs; r.frees = rt_st_frees - frees; r.live = rt_st_live - live;
    r.grow = rt_st_site[RT_SITE_GROW] - grow; r.copied = rt_st_bytes_copied - copied; r.user = rt_st_copy_user - user;
    r.bnew = rt_st_bytes_new - bnew; r.zeroed = rt_st_bytes_zeroed - zeroed;
    CHECK_EQ(off, cap0);
    CHECK_EQ(b.n, cap0 + w);
    CHECK_EQ(rt_bytes_get(b, 0), t_pat(0));               /* the contents: first, middle and last byte, and the pushed one */
    CHECK_EQ(rt_bytes_get(b, cap0 / 2), t_pat(cap0 / 2));
    CHECK_EQ(rt_bytes_get(b, cap0 - 1), t_pat(cap0 - 1));
    CHECK_EQ(rt_bytes_get(b, cap0), 0xAB);
    CHECK_EQ(rt_st_live_bytes, r.other + (uint64_t)r.cap); /* the old block is no longer counted */
    rt_bytes_free(b);
    CHECK_EQ(rt_st_live_bytes, r.other);
    return r;
}
/* The counters of one growth by the copy path (base values, lane 488 step 2): the length cap0 is the logical copy. */
static void t_grow_counts_as_a_copy(t_grow_rec r, int64_t cap0) {
    CHECK_EQ(r.allocs, 1);
    CHECK_EQ(r.frees, 1);
    CHECK_EQ(r.live, 0);
    CHECK_EQ(r.grow, 1);
    CHECK_EQ(r.copied, cap0);
    CHECK_EQ(r.user, cap0);
    CHECK_EQ(r.bnew, 0);
    CHECK_EQ(r.zeroed, 0);
}
static void growth_from_two_mib_holds_one_capacity_at_its_peak(void) {
    const int64_t cap0 = 2097152;
    t_grow_rec r = t_grow_from(cap0, 1);
    CHECK_EQ(r.cap, 2 * cap0);
    t_grow_counts_as_a_copy(r, cap0);
    printf("growth 2 MiB -> 4 MiB: peak over the growth %llu = other %llu + %llu (old plus new would be %llu)\n",
           (unsigned long long)r.peak, (unsigned long long)r.other, (unsigned long long)(r.peak - r.other), (unsigned long long)(cap0 + r.cap));
    CHECK(r.peak <= r.other + (uint64_t)r.cap + 4096);
}
static void growth_from_exactly_one_mib_is_in_place_too(void) {
    const int64_t cap0 = 1048576;
    t_grow_rec r = t_grow_from(cap0, 1);
    CHECK_EQ(r.cap, 2 * cap0);
    t_grow_counts_as_a_copy(r, cap0);
    printf("growth 1 MiB -> 2 MiB: peak over the growth = other + %llu\n", (unsigned long long)(r.peak - r.other));
    CHECK(r.peak <= r.other + (uint64_t)r.cap + 4096);
}
static void growth_past_twice_the_capacity_takes_the_need_in_place(void) {
    const int64_t cap0 = 1048576, w = 2 * cap0 + 5;      /* need = 3 MiB + 5 > 2 * cap */
    t_grow_rec r = t_grow_from(cap0, w);
    CHECK_EQ(r.cap, cap0 + w);
    t_grow_counts_as_a_copy(r, cap0);
    printf("growth 1 MiB -> 3 MiB + 5: peak over the growth = other + %llu\n", (unsigned long long)(r.peak - r.other));
    CHECK(r.peak <= r.other + (uint64_t)r.cap + 4096);
}
/* Below 1 MiB the copy path stays: the old and the new block are live together, exactly as before the lane. */
static void growth_from_one_mib_minus_one_byte_keeps_the_copy_path(void) {
    const int64_t cap0 = 1048575;
    t_grow_rec r = t_grow_from(cap0, 1);
    CHECK_EQ(r.cap, 2 * cap0);
    t_grow_counts_as_a_copy(r, cap0);
    printf("growth 1 MiB - 1 -> 2 MiB - 2: peak over the growth = other + %llu (old plus new %llu)\n",
           (unsigned long long)(r.peak - r.other), (unsigned long long)(cap0 + r.cap));
    CHECK_EQ(r.peak, r.other + (uint64_t)cap0 + (uint64_t)r.cap);
}
/* A pooled block (plain build; the pool is off under AddressSanitizer) grows by the copy path and goes back to its class. */
static void growth_of_a_pooled_buffer_returns_the_old_block_to_its_class(void) {
    rt_bytes b = rt_bytes_with_cap(300);                 /* 300 bytes and the header: the 512-byte class; 600: the 1,024-byte one */
    int k = ((rt_blk*)b.p - 1)->cls;
    for (int64_t i = 0; i < 300; i++) b.p[i] = t_pat(i);
    b.n = 300;
    unsigned kept = k != 0 ? rt_pool_n[k] : 0;
    uint64_t peak0;
    rt_st_peak_bytes = rt_st_live_bytes;
    peak0 = rt_st_live_bytes;
    rt_bytes_push_be(&b, 1, 0xAB);
    CHECK_EQ(rt_bytes_cap(b), 600);
    CHECK_EQ(rt_st_peak_bytes, peak0 + 600);               /* old and new together: the copy path */
    if (k != 0) CHECK(((rt_blk*)b.p - 1)->cls != k);
    if (k != 0 && kept < RT_POOL_KEEP) CHECK_EQ(rt_pool_n[k], kept + 1);
    CHECK_EQ(rt_bytes_get(b, 299), t_pat(299));
    CHECK_EQ(rt_bytes_get(b, 300), 0xAB);
    rt_bytes_free(b);
}

/* D1's guard: a block of a pooled class never takes the realloc path, whatever its capacity. No pooled block holds 1 MiB today
   (the classes end at 64 KiB), so the test marks a 2 MiB plain block with the top class by hand: it is malloc memory either way,
   so the copy path may keep it in that class's free list, from which the test takes it back. The growth must copy: the old
   and the new block are live together, and the old block goes to its class. */
static void a_block_of_a_pooled_class_is_never_grown_in_place(void) {
    const int64_t cap0 = 2097152;
    rt_bytes b = rt_bytes_with_cap(cap0);
    rt_blk* ob = (rt_blk*)b.p - 1;
    CHECK_EQ(ob->cls, 0);
    for (int64_t i = 0; i < cap0; i++) b.p[i] = t_pat(i);
    b.n = cap0;
    ob->cls = RT_POOL_MAX_LOG;
    unsigned kept = rt_pool_n[RT_POOL_MAX_LOG];
    uint64_t other = rt_st_live_bytes - (uint64_t)cap0;
    rt_st_peak_bytes = rt_st_live_bytes;
    rt_bytes_push_be(&b, 1, 0xAB);
    printf("growth of a 2 MiB block marked pooled: peak over the growth = other + %llu (old plus new %llu)\n",
           (unsigned long long)(rt_st_peak_bytes - other), (unsigned long long)(3 * cap0));
    CHECK_EQ(rt_bytes_cap(b), 2 * cap0);
    CHECK_EQ(rt_st_peak_bytes, other + (uint64_t)(3 * cap0));  /* the copy path */
    CHECK_EQ(((rt_blk*)b.p - 1)->cls, 0);                       /* the new block is a plain one */
    CHECK_EQ(rt_bytes_get(b, cap0 - 1), t_pat(cap0 - 1));
    CHECK_EQ(rt_bytes_get(b, cap0), 0xAB);
    if (kept < RT_POOL_KEEP) {
        CHECK_EQ(rt_pool_n[RT_POOL_MAX_LOG], kept + 1);         /* the old block went to its (marked) class */
        CHECK(rt_pool[RT_POOL_MAX_LOG] == ob);
        rt_pool[RT_POOL_MAX_LOG] = ob->anext;                   /* taken back out: a 2 MiB block is not left in the 64 KiB class */
        rt_pool_n[RT_POOL_MAX_LOG]--;
        free(ob);
    }
    rt_bytes_free(b);
}
static void an_empty_buffer_rejects_reads_and_writes(void) {
    rt_bytes z = rt_bytes_new(0);
    (void)rt_bytes_get(z, 0);
}

static void vec_grow_starts_at_four_then_doubles_and_keeps_the_elements(void) {
    int64_t cap = 0, len = 0;
    int64_t *d = NULL;
    for (int64_t i = 0; i < 9; i++) {
        if (len == cap) d = (int64_t*)rt_vec_grow(d, len, &cap, sizeof *d);
        d[len++] = i * 3;
    }
    CHECK_EQ(cap, 16);
    for (int64_t i = 0; i < 9; i++) CHECK_EQ(d[i], i * 3);
    rt_free_block(d);
}

static void a_vec_miss_reports_the_container_and_the_range(void) {
    rt_vec_oob("v", 3, 7);
}

int main(void) {
    t_init();
    RUN(vec_grow_starts_at_four_then_doubles_and_keeps_the_elements);
    RUN(new_is_zeroed_and_full_even_from_a_dirty_pool);
    RUN(with_cap_is_empty_and_its_data_is_not_readable_until_written);
    RUN(checks_report_the_range_message);
    RUN(growth_doubles_or_takes_the_need_and_keeps_the_contents);
    RUN(clear_keeps_capacity);
    RUN(size_limit_errors);
    RUN(a_slice_is_a_checked_view_that_shares_the_data);
    RUN(slice_errors);
    RUN(big_endian_widths_one_to_eight_round_trip);
    RUN(width_errors);
    RUN(put_text_int_writes_decimal_digits_and_returns_the_next_offset);
    RUN(copy_eq_and_overlap);
    RUN(from_str_copies_the_text);
    RUN(str_from_bytes_copies_valid_text_and_refuses_the_rest);
    RUN(path_from_bytes_copies_valid_text_and_refuses_the_rest);
    RUN(bytes_eq_str_compares_in_place);
    RUN(freeing_returns_the_live_count);
    RUN(an_empty_buffer_has_no_block_and_still_grows_on_a_push);
    RUN(with_cap_zero_has_no_block_and_still_grows_on_a_push);
    RUN(growth_counts_its_copy_and_zeroes_nothing);
    RUN(growth_of_a_pooled_buffer_returns_the_old_block_to_its_class);
    RUN(growth_from_one_mib_minus_one_byte_keeps_the_copy_path);
    RUN(a_block_of_a_pooled_class_is_never_grown_in_place);
    RUN(growth_from_two_mib_holds_one_capacity_at_its_peak);
    RUN(growth_from_exactly_one_mib_is_in_place_too);
    RUN(growth_past_twice_the_capacity_takes_the_need_in_place);
    CHECK(t_expect_fail(an_empty_buffer_rejects_reads_and_writes, "bytes index out of range"));
    CHECK(t_expect_fail(a_vec_miss_reports_the_container_and_the_range, "index out of range"));
    T_DONE();
}
