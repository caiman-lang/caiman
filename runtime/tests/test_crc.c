/* Area crc: CRC-32C (Castagnoli, reflected 0x82F63B78), the SSE4.2 path and the table path, against a bitwise reference. */
#include "harness.h"

/* The definition, one bit at a time. */
static uint32_t ref_crc32c(const uint8_t* p, int64_t n) {
    uint32_t c = 0xFFFFFFFFu;
    for (int64_t i = 0; i < n; i++) {
        c ^= p[i];
        for (int k = 0; k < 8; k++) c = (c & 1u) ? (c >> 1) ^ 0x82F63B78u : c >> 1;
    }
    return ~c;
}

static int hw_available(void) {
#ifdef RT_OS_CRC32C_HW
    return rt_os_cpu_has_crc32c();
#else
    return 0;
#endif
}

/* Selects the path: table = 1 forces CAIMAN_CRC=table. */
static void select_path(int table) {
    if (table) setenv("CAIMAN_CRC", "table", 1); else unsetenv("CAIMAN_CRC");
    rt_crc_mode = 0;
    rt_crc_select();
}

static uint32_t crc_of(const uint8_t* p, int64_t n) {
    rt_bytes b = rt_bytes_new(n);
    uint32_t c;
    if (n > 0) memcpy(b.p, p, (size_t)n);
    c = rt_crc32c(b, 0, n);
    rt_bytes_free(b);
    return c;
}

static void known_vectors(void) {
    uint8_t z[32], f[32], up[32], down[32];
    for (int i = 0; i < 32; i++) { z[i] = 0; f[i] = 0xFF; up[i] = (uint8_t)i; down[i] = (uint8_t)(31 - i); }
    for (int table = 0; table <= 1; table++) {
        select_path(table);
        CHECK_EQ(rt_crc_mode, table ? 1 : (hw_available() ? 2 : 1));
        CHECK_EQ(crc_of((const uint8_t*)"123456789", 9), 0xE3069283u);   /* the CRC-32C check value */
        CHECK_EQ(crc_of(z, 0), 0);
        CHECK_EQ(crc_of(z, 32), 0x8A9136AAu);                            /* RFC 3720 B.4 */
        CHECK_EQ(crc_of(f, 32), 0x62A8AB43u);
        CHECK_EQ(crc_of(up, 32), 0x46DD794Eu);
        CHECK_EQ(crc_of(down, 32), 0x113FDB5Cu);
    }
}

static void both_paths_equal_the_reference_around_every_threshold(void) {
    /* RT_CRC_SHORT 256 and RT_CRC_LONG 4096 pick the three-chain paths; check the lengths either side of them and of
       their multiples, with the data at an odd offset so the start is not aligned. */
    static const int64_t lens[] = {0, 1, 2, 3, 7, 8, 9, 15, 16, 17, 63, 64, 65, 255, 256, 257, 767, 768, 769, 1000, 4095, 4096,
                                   4097, 8191, 8192, 8193, 12287, 12288, 12289, 12290, 20000, 65536 + 5};
    uint32_t seed = 12345;
    rt_bytes b = rt_bytes_new(65536 + 64);
    for (int64_t i = 0; i < b.n; i++) { seed = seed * 1664525u + 1013904223u; b.p[i] = (uint8_t)(seed >> 24); }
    for (int table = 0; table <= 1; table++) {
        select_path(table);
        for (size_t k = 0; k < sizeof lens / sizeof lens[0]; k++) {
            for (int64_t off = 0; off <= 3; off += 3) {
                CHECK_EQ(rt_crc32c(b, off, lens[k]), ref_crc32c(b.p + off, lens[k]));
            }
        }
    }
    rt_bytes_free(b);
}

static void a_slice_is_checksummed_over_its_own_range(void) {
    rt_bytes b = rt_bytes_new(100);
    for (int i = 0; i < 100; i++) b.p[i] = (uint8_t)(i * 7);
    rt_bytes s = rt_slice_chk(b, 10, 50);
    select_path(0);
    CHECK_EQ(rt_crc32c(s, 0, 50), ref_crc32c(b.p + 10, 50));
    CHECK_EQ(rt_crc32c(s, 5, 20), ref_crc32c(b.p + 15, 20));
    rt_bytes_free(b);
}

static void the_mode_is_chosen_once_on_first_use(void) {
    rt_crc_mode = 0;
    unsetenv("CAIMAN_CRC");
    uint8_t d[4] = {1, 2, 3, 4};
    (void)crc_of(d, 4);
    CHECK(rt_crc_mode == 1 || rt_crc_mode == 2);
    CHECK_EQ(rt_crc_mode, hw_available() ? 2 : 1);
}

static void a_range_outside_the_buffer_fails(void) {
    rt_bytes b = rt_bytes_new(10);
    (void)rt_crc32c(b, 5, 6);
}
static void range_check(void) { CHECK(t_expect_fail(a_range_outside_the_buffer_fails, "bytes index out of range")); }

static void a_running_value_equals_the_reference_of_the_whole_around_every_threshold(void) {
    /* rt_crc32c_update(crc, ...) continues an earlier value (lane 076): split one buffer at lengths around the thresholds 256
       and 4096 and fold the two parts; the result is the reference CRC of the whole. Seed 0 is the empty prefix. */
    static const int64_t cuts[] = {0, 1, 255, 256, 257, 4095, 4096, 4097, 8191, 8192};
    uint32_t seed = 76;
    rt_bytes b = rt_bytes_new(16384 + 64);
    for (int64_t i = 0; i < b.n; i++) { seed = seed * 1664525u + 1013904223u; b.p[i] = (uint8_t)(seed >> 24); }
    for (int table = 0; table <= 1; table++) {
        select_path(table);
        for (size_t k = 0; k < sizeof cuts / sizeof cuts[0]; k++) {
            for (size_t m = 0; m < sizeof cuts / sizeof cuts[0]; m++) {
                int64_t a = cuts[k], c = cuts[m];
                uint32_t first = rt_crc32c_update(0, b, 1, a);
                CHECK_EQ(first, rt_crc32c(b, 1, a));
                CHECK_EQ(rt_crc32c_update(first, b, 1 + a, c), ref_crc32c(b.p + 1, a + c));
                CHECK_EQ(rt_crc32c_update(rt_crc32c(b, 1, a), b, 1 + a, c), ref_crc32c(b.p + 1, a + c));
            }
        }
    }
    rt_bytes_free(b);
}

static void a_running_range_outside_the_buffer_fails(void) {
    rt_bytes b = rt_bytes_new(10);
    (void)rt_crc32c_update(0, b, 5, 6);
}
static void running_range_check(void) { CHECK(t_expect_fail(a_running_range_outside_the_buffer_fails, "bytes index out of range")); }

/* Lane 479 (slicing-by-8 for the table path): the values are pinned against the definition, one bit at a time, with a seed
   (the running form: `crc` is the value of an earlier prefix). Every test below runs on both paths (CAIMAN_CRC=table and the
   default), so a change of the table loop cannot move a value and the hardware path stays as it was. */
static uint32_t ref_update(uint32_t crc, const uint8_t* p, int64_t n) {
    uint32_t c = ~crc;
    for (int64_t i = 0; i < n; i++) {
        c ^= p[i];
        for (int k = 0; k < 8; k++) c = (c & 1u) ? (c >> 1) ^ 0x82F63B78u : c >> 1;
    }
    return ~c;
}

static uint32_t lcg_state;
static uint32_t lcg(void) { lcg_state = lcg_state * 1664525u + 1013904223u; return lcg_state >> 8; }

static void every_length_offset_seed_and_content_equals_the_reference(void) {
    /* Lengths 0 to 300 (the 8-byte step runs 0 to 37 times, the one-byte tail 0 to 7), each at offsets 0 to 15 into a larger
       buffer (every alignment of the start), seeds 0, 1, 0xFFFFFFFF and a random one, over zeros, 0xFF and random bytes. */
    enum { MAXN = 300, MAXOFF = 15 };
    rt_bytes b[3];
    for (int k = 0; k < 3; k++) b[k] = rt_bytes_new(MAXN + MAXOFF + 8);
    lcg_state = 479;
    for (int64_t i = 0; i < b[0].n; i++) { b[0].p[i] = 0; b[1].p[i] = 0xFF; b[2].p[i] = (uint8_t)lcg(); }
    uint32_t seeds[4] = {0u, 1u, 0xFFFFFFFFu, 0u};
    seeds[3] = lcg() * 2654435761u + 12345u;
    for (int64_t n = 0; n <= MAXN; n++) {
        for (int64_t off = 0; off <= MAXOFF; off++) {
            for (int k = 0; k < 3; k++) {
                for (int s = 0; s < 4; s++) {
                    uint32_t want = ref_update(seeds[s], b[k].p + off, n);
                    for (int table = 0; table <= 1; table++) {
                        select_path(table);
                        CHECK_EQ(rt_crc32c_update(seeds[s], b[k], off, n), want);
                        if (s == 0) CHECK_EQ(rt_crc32c(b[k], off, n), want);
                    }
                }
            }
        }
    }
    for (int k = 0; k < 3; k++) rt_bytes_free(b[k]);
}

static void a_thousand_random_buffers_equal_the_reference(void) {
    /* 1,000 buffers of 0 to 200,000 bytes, random bytes, a random start offset 0 to 7 and a random seed. */
    lcg_state = 4790;
    for (int t = 0; t < 1000; t++) {
        int64_t n = (int64_t)(lcg() % 200001u);
        int64_t off = (int64_t)(lcg() % 8u);
        uint32_t seed = (t % 4 == 0) ? 0u : lcg() * 2654435761u + (uint32_t)t;
        rt_bytes b = rt_bytes_new(n + off + 1);
        for (int64_t i = 0; i < b.n; i++) b.p[i] = (uint8_t)lcg();
        uint32_t want = ref_update(seed, b.p + off, n);
        for (int table = 0; table <= 1; table++) {
            select_path(table);
            CHECK_EQ(rt_crc32c_update(seed, b, off, n), want);
        }
        rt_bytes_free(b);
    }
}

static void a_running_value_split_at_every_position_of_64_bytes_equals_the_whole(void) {
    /* rt_crc32c_update of a split input equals the whole, split at every position 0 to 64, at start offsets 0 to 7 (the split
       point crosses every 8-byte boundary of the step), and for three-part splits at every pair of positions. */
    rt_bytes b = rt_bytes_new(64 + 8);
    lcg_state = 64;
    for (int64_t i = 0; i < b.n; i++) b.p[i] = (uint8_t)lcg();
    for (int table = 0; table <= 1; table++) {
        select_path(table);
        for (int64_t off = 0; off <= 7; off++) {
            uint32_t whole = ref_update(0, b.p + off, 64);
            CHECK_EQ(rt_crc32c(b, off, 64), whole);
            for (int64_t cut = 0; cut <= 64; cut++) {
                uint32_t first = rt_crc32c_update(0, b, off, cut);
                CHECK_EQ(rt_crc32c_update(first, b, off + cut, 64 - cut), whole);
            }
            for (int64_t c1 = 0; c1 <= 64; c1++) {
                for (int64_t c2 = c1; c2 <= 64; c2++) {
                    uint32_t x = rt_crc32c_update(0, b, off, c1);
                    x = rt_crc32c_update(x, b, off + c1, c2 - c1);
                    CHECK_EQ(rt_crc32c_update(x, b, off + c2, 64 - c2), whole);
                }
            }
        }
    }
    rt_bytes_free(b);
}

int main(void) {
    t_init();
    RUN(known_vectors);
    RUN(both_paths_equal_the_reference_around_every_threshold);
    RUN(a_slice_is_checksummed_over_its_own_range);
    RUN(the_mode_is_chosen_once_on_first_use);
    RUN(range_check);
    RUN(a_running_value_equals_the_reference_of_the_whole_around_every_threshold);
    RUN(running_range_check);
    RUN(every_length_offset_seed_and_content_equals_the_reference);
    RUN(a_thousand_random_buffers_equal_the_reference);
    RUN(a_running_value_split_at_every_position_of_64_bytes_equals_the_whole);
    if (!hw_available()) printf("note: no SSE4.2 on this CPU or build; only the table path ran\n");
    T_DONE();
}
