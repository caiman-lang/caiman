#include "../portable/features.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct rt_bytes {
    uint8_t* p;
    int64_t  n;
} rt_bytes;

static inline void
rt_bytes_chk(rt_bytes b, int64_t off, int64_t n) {
    if (off < 0 || n < 0 || off + n > b.n) {
        fprintf(stderr, "rt_bytes_chk out of bounds: off=%lld n=%lld len=%lld\n",
                (long long)off, (long long)n, (long long)b.n);
        exit(1);
    }
}

#if defined(RT_CONFORM_CPU_X86)
#  include "../cpu/x86.h"
#  define CRC_CPU_NAME "x86"
#elif defined(RT_CONFORM_CPU_ARM64)
#  include "../cpu/arm64.h"
#  define CRC_CPU_NAME "arm64"
#else
#  include "../cpu/generic.h"
#  define CRC_CPU_NAME "generic"
#endif

#if defined(__GNUC__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wattributes"
#endif
#include "../../rt_crc.h"
#if defined(__GNUC__)
#pragma GCC diagnostic pop
#endif

static int crc_checks = 0;

#define CRC_CHECK_EQ(a, b) do { \
    uint64_t ca_ = (uint64_t)(a); \
    uint64_t cb_ = (uint64_t)(b); \
    crc_checks++; \
    if (ca_ != cb_) { \
        fprintf(stderr, "FAIL [%s] %s:%d: %s == %s (0x%llx vs 0x%llx)\n", \
                CRC_CPU_NAME, __FILE__, __LINE__, #a, #b, \
                (unsigned long long)ca_, (unsigned long long)cb_); \
        exit(1); \
    } \
} while (0)

static uint32_t
ref_crc32c_update(uint32_t crc, const uint8_t* p, size_t n) {
    uint32_t c = ~crc;
    size_t i;
    int k;
    for (i = 0u; i < n; i++) {
        c ^= p[i];
        for (k = 0; k < 8; k++) c = (c & 1u) ? (c >> 1) ^ 0x82F63B78u : (c >> 1);
    }
    return ~c;
}

static int
hw_avail(void) {
#ifdef RT_OS_CRC32C_HW
    return rt_os_cpu_has_crc32c();
#else
    return 0;
#endif
}

static void
select_mode(int force_table) {
    if (force_table) setenv("CAIMAN_CRC", "table", 1);
    else unsetenv("CAIMAN_CRC");
    rt_crc_mode = 0;
    rt_crc_select();
}

static uint32_t
crc_raw(const uint8_t* p, size_t n) {
    rt_bytes b;
    b.p = (uint8_t*)(uintptr_t)p;
    b.n = (int64_t)n;
    return rt_crc32c(b, 0, (int64_t)n);
}

static uint32_t
sm32(uint32_t* st) {
    *st = *st * 1664525u + 1013904223u;
    return *st;
}

static void
test_vectors(void) {
    uint8_t z[32], f[32], up[32], down[32];
    int i, table;
    for (i = 0; i < 32; i++) {
        z[i] = 0u;
        f[i] = 0xFFu;
        up[i] = (uint8_t)i;
        down[i] = (uint8_t)(31 - i);
    }
    for (table = 0; table <= 1; table++) {
        select_mode(table);
        CRC_CHECK_EQ(rt_crc_mode, table ? 1 : (hw_avail() ? 2 : 1));
        CRC_CHECK_EQ(crc_raw((const uint8_t*)"123456789", 9u), 0xE3069283u);
        CRC_CHECK_EQ(crc_raw(z, 0u), 0u);
        CRC_CHECK_EQ(crc_raw(z, 32u), 0x8A9136AAu);  /* RFC 3720 B.4 */
        CRC_CHECK_EQ(crc_raw(f, 32u), 0x62A8AB43u);
        CRC_CHECK_EQ(crc_raw(up, 32u), 0x46DD794Eu);
        CRC_CHECK_EQ(crc_raw(down, 32u), 0x113FDB5Cu);
    }
}

static void
test_len_0_to_64_x_align_0_to_15(void) {
    /* 1,040 (len, align) pairs x 4 seeds x 3 patterns = 12,480 checks with real pointer alignment. */
    uint8_t* raw = (uint8_t*)malloc(64u + 32u);
    uint8_t pat_rand[64];
    uint32_t rng = 0xC0FFEE11u;
    uint32_t seeds[4] = { 0u, 1u, 0xFFFFFFFFu, 0x13579BDFu };
    size_t len, align;
    int pat, s, table;

    if (raw == NULL) exit(1);
    for (len = 0u; len < 64u; len++) pat_rand[len] = (uint8_t)(sm32(&rng) >> 24);

    for (align = 0u; align < 16u; align++) {
        uintptr_t aligned_base = ((uintptr_t)raw + 15u) & ~(uintptr_t)15u;
        uint8_t* p = (uint8_t*)(aligned_base + align);
        CRC_CHECK_EQ((uintptr_t)p & 15u, align);
        for (len = 0u; len <= 64u; len++) {
            for (pat = 0; pat < 3; pat++) {
                if (pat == 0) memset(p, 0x00, len);
                else if (pat == 1) memset(p, 0xFF, len);
                else if (len > 0u) memcpy(p, pat_rand, len);
                for (s = 0; s < 4; s++) {
                    uint32_t want = ref_crc32c_update(seeds[s], p, len);
                    rt_bytes b;
                    b.p = p;
                    b.n = (int64_t)len;
                    for (table = 0; table <= 1; table++) {
                        select_mode(table);
                        CRC_CHECK_EQ(rt_crc32c_update(seeds[s], b, 0, (int64_t)len), want);
                        if (s == 0) CRC_CHECK_EQ(rt_crc32c(b, 0, (int64_t)len), want);
                    }
                }
            }
        }
    }
    free(raw);
}

static void
test_split_boundaries(void) {
    static const size_t cuts[] = {
        0u, 1u, 7u, 8u, 9u, 63u, 64u, 255u, 256u, 257u, 767u, 768u, 769u,
        4095u, 4096u, 4097u, 12287u, 12288u, 12289u
    };
    size_t max_len = 25000u;
    uint8_t* raw = (uint8_t*)malloc(max_len + 32u);
    uint32_t rng = 0x517A99u;
    size_t i, k, m;
    int table;

    if (raw == NULL) exit(1);
    for (i = 0u; i < max_len + 32u; i++) raw[i] = (uint8_t)(sm32(&rng) >> 24);

    for (table = 0; table <= 1; table++) {
        rt_bytes b;
        select_mode(table);
        b.p = raw;
        b.n = (int64_t)(max_len + 32u);

        /* Every split position 0..64 at alignments 0..7. */
        for (i = 0u; i < 8u; i++) {
            uint32_t whole64 = ref_crc32c_update(0u, raw + i, 64u);
            for (k = 0u; k <= 64u; k++) {
                uint32_t c = rt_crc32c_update(0u, b, (int64_t)i, (int64_t)k);
                CRC_CHECK_EQ(rt_crc32c_update(c, b, (int64_t)(i + k), (int64_t)(64u - k)), whole64);
            }
        }

        /* Multi-chain split boundaries (256, 768, 4096, 12288). */
        for (k = 0u; k < sizeof(cuts) / sizeof(cuts[0]); k++) {
            for (m = 0u; m < sizeof(cuts) / sizeof(cuts[0]); m++) {
                size_t a = cuts[k], c = cuts[m];
                uint32_t want = ref_crc32c_update(0u, raw + 3u, a + c);
                uint32_t first = rt_crc32c_update(0u, b, 3, (int64_t)a);
                CRC_CHECK_EQ(rt_crc32c_update(first, b, (int64_t)(3u + a), (int64_t)c), want);
            }
        }
    }
    free(raw);
}

static void
test_1000_random_buffers(void) {
    uint32_t rng = 0x98765432u;
    int t, table;
    for (t = 0; t < 1000; t++) {
        size_t len = (size_t)(sm32(&rng) % 200001u);
        size_t align = (size_t)(sm32(&rng) & 15u);
        uint32_t seed = (t % 4 == 0) ? 0u : sm32(&rng);
        uint8_t* raw = (uint8_t*)malloc(len + 32u);
        uintptr_t base;
        uint8_t* p;
        size_t i;
        uint32_t want;
        rt_bytes b;

        if (raw == NULL) exit(1);
        base = ((uintptr_t)raw + 15u) & ~(uintptr_t)15u;
        p = (uint8_t*)(base + align);
        for (i = 0u; i < len; i++) p[i] = (uint8_t)(sm32(&rng) >> 24);
        want = ref_crc32c_update(seed, p, len);
        b.p = p;
        b.n = (int64_t)len;
        for (table = 0; table <= 1; table++) {
            select_mode(table);
            CRC_CHECK_EQ(rt_crc32c_update(seed, b, 0, (int64_t)len), want);
        }
        free(raw);
    }
}

int
main(void) {
    test_vectors();
    test_len_0_to_64_x_align_0_to_15();
    test_split_boundaries();
    test_1000_random_buffers();
    printf("PASS crc_conform[%s]: %d checks (hw=%d)\n", CRC_CPU_NAME, crc_checks, hw_avail());
    return 0;
}
