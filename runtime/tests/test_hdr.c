/* Area hdr: the count header of a heap block and the counted Str (rt_hdr.h; DECISIONS 117.350). A heap Str is one block, header then
   text, count 1; a literal has no header; a release frees the block with the last holder; a pinned Str is never freed. */
#include "harness.h"

static int live_blocks(void) {
    int n = 0;
    for (rt_blk* b = rt_blocks; b != NULL; b = b->next) n++;
    return n;
}

static void a_new_str_is_one_block_with_a_header_and_count_one(void) {
    int base = live_blocks();
    char* dst;
    rt_str s = rt_str_new(5, &dst);
    memcpy(dst, "hello", 5);
    CHECK_EQ(live_blocks(), base + 1);                       /* header and text share the block */
    CHECK(s.h != NULL && s.p == (const char*)(s.h + 1) && s.p == dst);
    CHECK_EQ(s.n, 5);
    CHECK_EQ(s.h->count, 1);
    CHECK_EQ(s.h->flags, 0);
    CHECK(s.h->desc == &rt_str_desc);
    CHECK(memcmp(s.p, "hello", 5) == 0);
    rt_str_release(s);
    CHECK_EQ(live_blocks(), base);
}

static void an_empty_str_still_has_a_block_and_a_header(void) {
    int base = live_blocks();
    char* dst;
    rt_str s = rt_str_new(0, &dst);
    CHECK(s.h != NULL);
    CHECK_EQ(s.n, 0);
    CHECK_EQ(live_blocks(), base + 1);
    rt_str_release(s);
    CHECK_EQ(live_blocks(), base);
}

static void retain_and_release_count_and_the_last_release_frees(void) {
    int base = live_blocks();
    char* dst;
    rt_str s = rt_str_new(3, &dst);
    memcpy(dst, "abc", 3);
    rt_str_retain(s);
    rt_str_retain(s);
    CHECK_EQ(s.h->count, 3);
    rt_str_release(s);
    rt_str_release(s);
    CHECK_EQ(s.h->count, 1);
    CHECK_EQ(live_blocks(), base + 1);
    CHECK(memcmp(s.p, "abc", 3) == 0);                      /* still readable */
    rt_str_release(s);
    CHECK_EQ(live_blocks(), base);
}

static void static_text_has_no_header_and_is_never_counted_or_freed(void) {
    int base = live_blocks();
    rt_str lit = (rt_str){ "static", 6, NULL };              /* static text: h is NULL (the emitted C writes it as a two-member compound literal) */
    CHECK(lit.h == NULL);
    rt_str_retain(lit);
    rt_str_release(lit);
    rt_str_pin(lit);
    rt_str_release_slot(&lit);
    CHECK(lit.h == NULL && lit.n == 6);
    CHECK_EQ(live_blocks(), base);
}

static void release_slot_empties_the_header_so_a_second_release_does_nothing(void) {
    int base = live_blocks();
    char* dst;
    rt_str s = rt_str_new(2, &dst);
    memcpy(dst, "xy", 2);
    rt_str_retain(s);
    rt_str_release_slot(&s);                                 /* count 2 to 1; the slot forgets the header */
    CHECK(s.h == NULL);
    CHECK_EQ(live_blocks(), base + 1);
    rt_str t = (rt_str){ dst, 2, (rt_hdr*)dst - 1 };         /* the one remaining holder */
    CHECK_EQ(t.h->count, 1);
    rt_str_release_slot(&t);
    CHECK(t.h == NULL);
    rt_str_release_slot(&t);                                 /* idempotent: a cancelled frame's drop after a normal exit */
    CHECK_EQ(live_blocks(), base);
}

static void a_pinned_str_is_never_counted_or_freed(void) {
    int base = live_blocks();
    char* dst;
    rt_str s = rt_str_new(4, &dst);
    memcpy(dst, "pin!", 4);
    rt_str_pin(s);
    CHECK(s.h->flags & RT_F_IMMORTAL);
    rt_str_retain(s);
    CHECK_EQ(s.h->count, 1);                                 /* the immortal bit stops the count */
    rt_str_release(s);
    rt_str_release(s);
    rt_str_release_slot(&s);
    CHECK_EQ(live_blocks(), base + 1);                       /* still there until the free-all at exit */
    CHECK(memcmp(dst, "pin!", 4) == 0);
}

static void the_producers_return_one_counted_block(void) {
    int base = live_blocks();
    rt_str a = rt_int_str(-123);
    CHECK(a.h != NULL && a.n == 4 && memcmp(a.p, "-123", 4) == 0 && a.h->count == 1);
    rt_str b = rt_str_cat((rt_str){ "ab", 2, NULL }, a);
    CHECK(b.h != NULL && b.n == 6 && memcmp(b.p, "ab-123", 6) == 0 && b.h->count == 1);
    rt_bytes bytes = rt_bytes_from_str(b);
    rt_str c = {NULL, 0, NULL};
    CHECK_EQ(rt_str_from_bytes(bytes, &c), 0);
    CHECK(c.h != NULL && c.h->count == 1 && c.n == 6 && memcmp(c.p, "ab-123", 6) == 0);
    rt_str d = {NULL, 0, NULL};
    CHECK_EQ(rt_path_from_bytes(bytes, &d), 0);
    CHECK(d.h != NULL && d.h->count == 1);
    rt_bytes_free(bytes);
    rt_str_release(a);
    rt_str_release(b);
    rt_str_release(c);
    rt_str_release(d);
    CHECK_EQ(live_blocks(), base);
}

static void a_decoded_field_is_a_view_that_keeps_the_header_of_its_raw_text(void) {
    int base = live_blocks();
    rt_str raw = rt_str_cat((rt_str){ "name=", 5, NULL }, (rt_str){ "bob;n=1", 7, NULL });
    rt_str v = {NULL, 0, NULL};
    CHECK(rt_dec_find(raw, "name", 4, &v));
    CHECK(v.n == 3 && memcmp(v.p, "bob", 3) == 0);
    CHECK(v.h == raw.h);                                     /* stage 1 pins the raw text; stage 2 retains it here */
    CHECK(v.p > raw.p && v.p < raw.p + raw.n);
    rt_str_release(raw);
    CHECK_EQ(live_blocks(), base);
}

static void a_str_longer_than_two_to_the_sixty_two_stops_the_program(void) {
    rt_str a = {NULL, (size_t)1 << 62, NULL}, b = {"x", 1, NULL};
    (void)rt_str_cat(a, b);
}

static void too_long_a_str_is_out_of_memory(void) {
    CHECK(t_expect_fail(a_str_longer_than_two_to_the_sixty_two_stops_the_program, "out of memory"));
}

int main(void) {
    t_init();
    RUN(a_new_str_is_one_block_with_a_header_and_count_one);
    RUN(an_empty_str_still_has_a_block_and_a_header);
    RUN(retain_and_release_count_and_the_last_release_frees);
    RUN(static_text_has_no_header_and_is_never_counted_or_freed);
    RUN(release_slot_empties_the_header_so_a_second_release_does_nothing);
    RUN(a_pinned_str_is_never_counted_or_freed);
    RUN(the_producers_return_one_counted_block);
    RUN(a_decoded_field_is_a_view_that_keeps_the_header_of_its_raw_text);
    RUN(too_long_a_str_is_out_of_memory);
    T_DONE();
}
