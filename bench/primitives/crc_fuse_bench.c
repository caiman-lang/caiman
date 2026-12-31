/* Lane 141 L1 (B-042): CRC fused with the copy, against copy then CRC, on one 110,000-byte buffer.
   Arms (argv[1]): split = memcpy of the whole buffer, then rt_crc_hw over the copy (main's order);
                   blocked = per 12,288-byte group: memcpy, then rt_crc_hw over the group while it is hot in L1;
                   fused = one loop that loads each 8 bytes once, stores it and feeds the three crc32q chains.
   argv[2] = repeats, argv[3] = "cold" rotates the source over 16 MB of buffers (source not in L2), else one source.
   "check" as argv[1]: all arms against the table path on 1,000 random lengths of 0 to 200,000 bytes.
   Build: gcc -O2 -fpeel-loops -I runtime/tests -o scratch/crc_fuse bench/primitives/crc_fuse_bench.c */
#include "../../runtime/tests/harness.h"

#define GROUP (3 * RT_CRC_LONG)

RT_OS_CRC32C_TARGET
static uint32_t crc_fused(uint8_t* d, const uint8_t* p, int64_t n, uint32_t crc) {
    uint64_t c = crc;
    while (n >= 3 * RT_CRC_LONG) {
        uint64_t c1 = 0, c2 = 0;
        const uint8_t* e = p + RT_CRC_LONG;
        do {
            uint64_t a, b, x;
            memcpy(&a, p, 8); memcpy(&b, p + RT_CRC_LONG, 8); memcpy(&x, p + 2 * RT_CRC_LONG, 8);
            memcpy(d, &a, 8); memcpy(d + RT_CRC_LONG, &b, 8); memcpy(d + 2 * RT_CRC_LONG, &x, 8);
            c = rt_os_crc32c_u64(c, a); c1 = rt_os_crc32c_u64(c1, b); c2 = rt_os_crc32c_u64(c2, x);
            p += 8; d += 8;
        } while (p < e);
        c = rt_crc_shift(rt_crc_zl, (uint32_t)c) ^ c1;
        c = rt_crc_shift(rt_crc_zl, (uint32_t)c) ^ c2;
        p += 2 * RT_CRC_LONG; d += 2 * RT_CRC_LONG;
        n -= 3 * RT_CRC_LONG;
    }
    memcpy(d, p, (size_t)n);
    return rt_crc_hw(p, n, (uint32_t)c);
}

static uint32_t crc_blocked(uint8_t* d, const uint8_t* p, int64_t n, uint32_t crc) {
    while (n >= GROUP) {
        memcpy(d, p, GROUP);
        crc = rt_crc_hw(p, GROUP, crc);
        p += GROUP; d += GROUP; n -= GROUP;
    }
    memcpy(d, p, (size_t)n);
    return rt_crc_hw(p, n, crc);
}

static uint32_t crc_split(uint8_t* d, const uint8_t* p, int64_t n, uint32_t crc) {
    memcpy(d, p, (size_t)n);
    return rt_crc_hw(d, n, crc);
}

static uint32_t crc_table(const uint8_t* p, int64_t n) {
    uint32_t c = 0xFFFFFFFFu;
    for (int64_t i = 0; i < n; i++) c = rt_crc_tab[(c ^ p[i]) & 0xFFu] ^ (c >> 8);
    return ~c;
}

int main(int argc, char** argv) {
    t_init();
    rt_crc_setup();
    rt_crc_hw_setup();
    const char* arm = argc > 1 ? argv[1] : "split";
    if (strcmp(arm, "check") == 0) {
        uint32_t seed = 99;
        uint8_t* s = malloc(200000 + 16); uint8_t* d = malloc(200000 + 16);
        for (int i = 0; i < 200016; i++) { seed = seed * 1664525u + 1013904223u; s[i] = (uint8_t)(seed >> 24); }
        for (int k = 0; k < 1000; k++) {
            seed = seed * 1664525u + 1013904223u;
            int64_t n = (int64_t)(seed >> 8) % 200001;
            uint32_t want = crc_table(s, n);
            memset(d, 0, (size_t)n);
            CHECK_EQ(~crc_split(d, s, n, 0xFFFFFFFFu), want);
            CHECK_EQ(memcmp(d, s, (size_t)n), 0);
            memset(d, 0, (size_t)n);
            CHECK_EQ(~crc_blocked(d, s, n, 0xFFFFFFFFu), want);
            CHECK_EQ(memcmp(d, s, (size_t)n), 0);
            memset(d, 0, (size_t)n);
            CHECK_EQ(~crc_fused(d, s, n, 0xFFFFFFFFu), want);
            CHECK_EQ(memcmp(d, s, (size_t)n), 0);
        }
        printf("PASS crc_fuse check: split, blocked and fused equal the table path and copy exactly on 1000 lengths of 0 to 200000\n");
        return 0;
    }
    const int64_t N = 110000;
    long reps = argc > 2 ? atol(argv[2]) : 20000;
    int cold = argc > 3 && strcmp(argv[3], "cold") == 0;
    int nbuf = cold ? 128 : 1;   /* 128 x 110 KB = 14 MB */
    uint8_t* src = malloc((size_t)nbuf * N); uint8_t* dst = malloc(N);
    uint32_t seed = 7;
    for (int64_t i = 0; i < (int64_t)nbuf * N; i++) { seed = seed * 1664525u + 1013904223u; src[i] = (uint8_t)(seed >> 24); }
    uint32_t acc = 0;
    for (long r = 0; r < reps; r++) {
        const uint8_t* p = src + (int64_t)(r % nbuf) * N;
        uint32_t c = strcmp(arm, "fused") == 0 ? crc_fused(dst, p, N, 0xFFFFFFFFu)
                   : strcmp(arm, "blocked") == 0 ? crc_blocked(dst, p, N, 0xFFFFFFFFu)
                   : crc_split(dst, p, N, 0xFFFFFFFFu);
        acc ^= c;
        __asm__ volatile("" : : "r"(dst) : "memory");
    }
    printf("%s acc %08x\n", arm, acc);
    return 0;
}
