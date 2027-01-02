/* Area task: the keyed hash of a riverflow's context (rt_ctx_siphash). It is SipHash-2-4 over exactly sixteen bytes (the two
   64-bit words a and b, little endian) with the sixteen-byte key (key0, key1), so the expected words below are the reference
   implementation's outputs: the second row is the published vector for the key 00..0f and the input 00..0f (0x3f2acc7f57c29bdb),
   and the others were computed with a reference SipHash-2-4 that reproduces the published vectors for the lengths 0, 1, 2 and 15
   (0x726fdb47dd0e0e31, 0x74f839c593dc67fd, 0x0d6c8009d9a94f5a, 0xa129ca6149be45e5). */
#include "harness.h"

typedef struct { int64_t key0, key1, a, b, want; } t_sip_row;

static const t_sip_row rows[] = {
    { 0, 0, 0, 0, (int64_t)UINT64_C(0x32caecc280172976) },
    { (int64_t)UINT64_C(0x0706050403020100), (int64_t)UINT64_C(0x0f0e0d0c0b0a0908),
      (int64_t)UINT64_C(0x0706050403020100), (int64_t)UINT64_C(0x0f0e0d0c0b0a0908), (int64_t)UINT64_C(0x3f2acc7f57c29bdb) },
    { (int64_t)UINT64_C(0x0123456789abcdef), (int64_t)UINT64_C(0xfedcba9876543210), 1, 2, (int64_t)UINT64_C(0xff1e750f0d15c452) },
    { 0, 0, -1, -1, (int64_t)UINT64_C(0x76ce753d660f2d94) },
    { 0, 0, 1, 0, (int64_t)UINT64_C(0xc043a198a8f05a5a) },
    { 0, 0, 0, 1, (int64_t)UINT64_C(0xcaf8f14cfc92c3f8) },
    { (int64_t)UINT64_C(0xdeadbeefcafef00d), (int64_t)UINT64_C(0x0badc0de0badc0de),
      (int64_t)UINT64_C(0x0123456789abcdef), (int64_t)UINT64_C(0x1122334455667788), (int64_t)UINT64_C(0xa49f5e6ba5a974f6) },
    { (int64_t)UINT64_C(0x0706050403020100), (int64_t)UINT64_C(0x0f0e0d0c0b0a0908),
      (int64_t)UINT64_C(0x0706050403020100), (int64_t)UINT64_C(0x0f0e0d0c0b0a0909), (int64_t)UINT64_C(0x6e3e5b4e7f173bdd) }
};

static void the_hash_matches_the_siphash24_reference_words(void) {
    size_t i;
    for (i = 0; i < sizeof rows / sizeof rows[0]; i++)
        CHECK_EQ(rt_ctx_siphash(rows[i].key0, rows[i].key1, rows[i].a, rows[i].b), rows[i].want);
}

static void the_same_inputs_always_hash_the_same_way(void) {
    int i;
    int64_t first = rt_ctx_siphash(7, 9, 11, 13);
    for (i = 0; i < 1000; i++) CHECK_EQ(rt_ctx_siphash(7, 9, 11, 13), first);
}

static void every_input_word_changes_the_hash(void) {
    int64_t base = rt_ctx_siphash(1, 2, 3, 4);
    CHECK(rt_ctx_siphash(2, 2, 3, 4) != base); /* key0 */
    CHECK(rt_ctx_siphash(1, 3, 3, 4) != base); /* key1 */
    CHECK(rt_ctx_siphash(1, 2, 4, 4) != base); /* a */
    CHECK(rt_ctx_siphash(1, 2, 3, 5) != base); /* b */
    CHECK(rt_ctx_siphash(1, 2, 4, 3) != base); /* the two words are not interchangeable */
    CHECK(rt_ctx_siphash(2, 1, 3, 4) != base); /* nor are the two key words */
    /* One flipped bit in the low bit of either word is enough. */
    CHECK(rt_ctx_siphash(1, 2, 3 ^ 1, 4) != base);
    CHECK(rt_ctx_siphash(1, 2, 3, 4 ^ 1) != base);
}

static void the_sign_bit_of_a_word_is_part_of_the_input(void) {
    /* A negative word is the same sixteen bytes as its two's complement, and it hashes differently from the positive one. */
    CHECK(rt_ctx_siphash(0, 0, -1, 0) != rt_ctx_siphash(0, 0, 1, 0));
    CHECK(rt_ctx_siphash(0, 0, 0, -1) != rt_ctx_siphash(0, 0, 0, 1));
    CHECK_EQ(rt_ctx_siphash(0, 0, -1, -1), rt_ctx_siphash(0, 0, (int64_t)UINT64_C(0xffffffffffffffff), (int64_t)UINT64_C(0xffffffffffffffff)));
}

int main(void) {
    t_init();
    RUN(the_hash_matches_the_siphash24_reference_words);
    RUN(the_same_inputs_always_hash_the_same_way);
    RUN(every_input_word_changes_the_hash);
    RUN(the_sign_bit_of_a_word_is_part_of_the_input);
    T_DONE();
}
