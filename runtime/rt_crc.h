// area: crc: CRC-32C, hardware (SSE4.2) and table
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* CRC-32C (reflected 0x82F63B78). Two paths (DECISIONS 75.3): the hardware crc32 instruction (SSE4.2 on x86-64; the
   instruction and the CPU test are rt_os, runtime/os/cpu_x86.h), selected at startup when the CPU has it, and the table
   (slicing-by-8, lane 479: eight bytes a step with eight 256-entry tables, then one lookup per byte for the last 0 to 7 bytes;
   shorter inputs use the one-lookup loop alone). Both give the same value.
   CAIMAN_CRC=table forces the table path, so both can be checked on one machine (prototype/tests/crc_runtime.rs). */
/* The slicing tables (lane 479, DECISIONS 118.18): rt_crc_tab8[k][b] is the CRC state of the byte b followed by k zero bytes.
   Row 0 is the plain one-lookup table, so rt_crc_tab names it: the table path needs 8 KiB in all, 7 KiB more than before. The
   array is zero-initialised (bss, not in the file). Rows 1 to 7 are filled by rt_crc_setup, once, and only when the table
   path is selected: the hardware path and a program that never checksums do not build them. */
static uint32_t rt_crc_tab8[8][256];
#define rt_crc_tab (rt_crc_tab8[0])
static int rt_crc_ready = 0;
static int rt_crc_tab8_ready = 0;
static int rt_crc_mode = 0; /* 0 not selected yet, 1 table, 2 SSE4.2 */
/* noinline: with the row build inlined into rt_crc_select, gcc stopped inlining select into rt_crc32c_update and the generated
   code around the regex compiler moved by 1.45 percent (lane 479); out of line the code around the callers is as before. */
// core: id=runtime.rt_crc.rt_crc_setup cost=On alloc=no syscalls=0 hot=none tune=none
static inline __attribute__((noinline)) void rt_crc_setup(void) {
    uint32_t i, k, c;
    if (!rt_crc_ready) {
        for (i = 0; i < 256; i++) {
            c = i;
            for (k = 0; k < 8; k++) c = (c & 1u) ? (0x82F63B78u ^ (c >> 1)) : (c >> 1);
            rt_crc_tab[i] = c;
        }
        rt_crc_ready = 1;
    }
    if (rt_crc_mode == 1 && !rt_crc_tab8_ready) {
        for (k = 1; k < 8; k++) {
            for (i = 0; i < 256; i++) {
                c = rt_crc_tab8[k - 1][i];
                rt_crc_tab8[k][i] = (c >> 8) ^ rt_crc_tab[c & 0xFFu];
            }
        }
        rt_crc_tab8_ready = 1;
    }
}
#ifdef RT_OS_CRC32C_HW
/* Raw CRC state in and out (no inversion). One crc32q has a latency of 3 cycles and a throughput of 1, so a single
   chain runs at a third of the unit's speed. The long and short paths run three independent chains over three
   consecutive blocks (the data of one chain is the block before the next), then combine: the state after a block is
   moved over the zero bytes of the blocks that follow it with a table (the CRC is linear in its state), and the
   chains are xored together. Long blocks are 3 x 4096 bytes, short blocks 3 x 256; the rest is one chain, eight
   bytes per instruction. The loads are memcpy, so no alignment is assumed and no byte is read past p + n. */
#define RT_CRC_LONG 4096
#define RT_CRC_SHORT 256
static uint32_t rt_crc_zl[4][256];
static uint32_t rt_crc_zs[4][256];
static int rt_crc_hw_ready = 0;
// core: id=runtime.rt_crc.rt_gf2_times cost=On alloc=no syscalls=0 hot=none tune=none
static inline uint32_t rt_gf2_times(const uint32_t* mat, uint32_t vec) {
    uint32_t sum = 0;
    while (vec != 0) {
        if (vec & 1u) sum ^= *mat;
        vec >>= 1;
        mat++;
    }
    return sum;
}
// core: id=runtime.rt_crc.rt_gf2_mul cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_gf2_mul(uint32_t* out, const uint32_t* a, const uint32_t* b) {
    int n;
    for (n = 0; n < 32; n++) out[n] = rt_gf2_times(a, b[n]);
}
/* tab[j][v] = the state v << (8 j) after len zero bytes. */
// core: id=runtime.rt_crc.rt_crc_zeros_tab cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_crc_zeros_tab(uint32_t tab[4][256], size_t len) {
    uint32_t base[32], res[32], tmp[32];
    uint32_t v;
    int n, j;
    base[0] = 0x82F63B78u;
    for (n = 1; n < 32; n++) base[n] = 1u << (n - 1);   /* one zero bit */
    for (n = 0; n < 3; n++) { rt_gf2_mul(tmp, base, base); memcpy(base, tmp, sizeof base); }   /* one zero byte */
    for (n = 0; n < 32; n++) res[n] = 1u << n;
    while (len != 0) {
        if (len & 1u) { rt_gf2_mul(tmp, base, res); memcpy(res, tmp, sizeof res); }
        rt_gf2_mul(tmp, base, base);
        memcpy(base, tmp, sizeof base);
        len >>= 1;
    }
    for (j = 0; j < 4; j++)
        for (v = 0; v < 256; v++) tab[j][v] = rt_gf2_times(res, v << (8 * j));
}
// core: id=runtime.rt_crc.rt_crc_shift cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline uint32_t rt_crc_shift(const uint32_t tab[4][256], uint32_t c) {
    return tab[0][c & 0xFFu] ^ tab[1][(c >> 8) & 0xFFu] ^ tab[2][(c >> 16) & 0xFFu] ^ tab[3][c >> 24];
}
// core: id=runtime.rt_crc.rt_crc_hw_setup cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_crc_hw_setup(void) {
    rt_crc_zeros_tab(rt_crc_zl, RT_CRC_LONG);
    rt_crc_zeros_tab(rt_crc_zs, RT_CRC_SHORT);
    rt_crc_hw_ready = 1;
}
RT_OS_CRC32C_TARGET
// core: id=runtime.rt_crc.rt_crc_hw cost=On alloc=no syscalls=0 hot=cg-produce tune=Produce: about 3,279 instructions per 100-record batch (finding 1 of lane 012); a PCLMUL combine is the known next lever
static inline uint32_t rt_crc_hw(const uint8_t* p, int64_t n, uint32_t crc) {
    uint64_t c = crc;
    while (n >= 3 * RT_CRC_LONG) {
        uint64_t c1 = 0, c2 = 0;
        const uint8_t* e = p + RT_CRC_LONG;
        do {
            uint64_t a, b, d;
            memcpy(&a, p, 8);
            memcpy(&b, p + RT_CRC_LONG, 8);
            memcpy(&d, p + 2 * RT_CRC_LONG, 8);
            c = rt_os_crc32c_u64(c, a);
            c1 = rt_os_crc32c_u64(c1, b);
            c2 = rt_os_crc32c_u64(c2, d);
            p += 8;
        } while (p < e);
        c = rt_crc_shift(rt_crc_zl, (uint32_t)c) ^ c1;
        c = rt_crc_shift(rt_crc_zl, (uint32_t)c) ^ c2;
        p += 2 * RT_CRC_LONG;
        n -= 3 * RT_CRC_LONG;
    }
    while (n >= 3 * RT_CRC_SHORT) {
        uint64_t c1 = 0, c2 = 0;
        const uint8_t* e = p + RT_CRC_SHORT;
        do {
            uint64_t a, b, d;
            memcpy(&a, p, 8);
            memcpy(&b, p + RT_CRC_SHORT, 8);
            memcpy(&d, p + 2 * RT_CRC_SHORT, 8);
            c = rt_os_crc32c_u64(c, a);
            c1 = rt_os_crc32c_u64(c1, b);
            c2 = rt_os_crc32c_u64(c2, d);
            p += 8;
        } while (p < e);
        c = rt_crc_shift(rt_crc_zs, (uint32_t)c) ^ c1;
        c = rt_crc_shift(rt_crc_zs, (uint32_t)c) ^ c2;
        p += 2 * RT_CRC_SHORT;
        n -= 3 * RT_CRC_SHORT;
    }
    while (n >= 8) {
        uint64_t v;
        memcpy(&v, p, 8);
        c = rt_os_crc32c_u64(c, v);
        p += 8;
        n -= 8;
    }
    while (n > 0) {
        c = rt_os_crc32c_u8((uint32_t)c, *p);
        p++;
        n--;
    }
    return (uint32_t)c;
}
#endif
// core: id=runtime.rt_crc.rt_crc_select cost=On alloc=no syscalls=0 hot=none tune=none
static inline void rt_crc_select(void) {
    const char* m = getenv("CAIMAN_CRC");
    int force_table = m != NULL && strcmp(m, "table") == 0;
    rt_crc_mode = 1;
#ifdef RT_OS_CRC32C_HW
    if (!force_table && rt_os_cpu_has_crc32c()) {
        rt_crc_mode = 2;
        if (!rt_crc_hw_ready) rt_crc_hw_setup();
    }
#endif
    (void)force_table;
    if (!rt_crc_ready || (rt_crc_mode == 1 && !rt_crc_tab8_ready)) rt_crc_setup();
}
/* Continues a CRC-32C (lane 076): `crc` is a value rt_crc32c or this function returned (0 for the empty prefix). The state
   inside is the raw one, so the seed is inverted on the way in and the result on the way out. */
/* One step of the table path (lane 479): 8 bytes q[0..7] and the state c. The low four bytes are combined with c (read with
   shifts, not a cast, so the value does not depend on the host's byte order or alignment; gcc merges the four loads into one
   on a little-endian host), the high four are used as they are, and the state becomes
   tab8[7][lo byte 0] ^ tab8[6][lo byte 1] ^ tab8[5][lo byte 2] ^ tab8[4][lo byte 3] ^ tab8[3][q[4]] ^ tab8[2][q[5]] ^
   tab8[1][q[6]] ^ tab8[0][q[7]]. */
#define RT_CRC_STEP8(q, c) do { \
        uint32_t lo_ = ((uint32_t)(q)[0] | (uint32_t)(q)[1] << 8 | (uint32_t)(q)[2] << 16 | (uint32_t)(q)[3] << 24) ^ (c); \
        (c) = rt_crc_tab8[7][lo_ & 0xFFu] ^ rt_crc_tab8[6][(lo_ >> 8) & 0xFFu] ^ rt_crc_tab8[5][(lo_ >> 16) & 0xFFu] ^ \
              rt_crc_tab8[4][lo_ >> 24] ^ rt_crc_tab8[3][(q)[4]] ^ rt_crc_tab8[2][(q)[5]] ^ rt_crc_tab8[1][(q)[6]] ^ \
              rt_crc_tab8[0][(q)[7]]; \
    } while (0)
/* The loop below is unrolled four times by the compiler, not in the source: the source stays small, so the size gcc counts
   when it decides to inline rt_crc32c_update into its callers is the same as before the lane (a copy of four steps in the
   source moved the hardware-path fuzz_309 by -1.26 percent through other inlining decisions). */
#if defined(__clang__)
#define RT_CRC_UNROLL4 _Pragma("clang loop unroll_count(4)")
#elif defined(__GNUC__)
#define RT_CRC_UNROLL4 _Pragma("GCC unroll 4")
#else
#define RT_CRC_UNROLL4
#endif
// core: id=runtime.rt_crc.rt_crc32c_update cost=On alloc=no syscalls=0 hot=none tune=SSE4.2 three-chain path from 256 bytes, 4096-byte long blocks; the table path (CAIMAN_CRC=table, no SSE4.2, the portable layer) is slicing-by-8: eight bytes a step through eight 256-entry tables (8 KiB, built on first use; the loop is unrolled four times), one lookup per byte for the last 0 to 7 bytes and for inputs under 8 bytes
static inline uint32_t rt_crc32c_update(uint32_t crc, rt_bytes b, int64_t off, int64_t n) {
    uint32_t c = ~crc;
    int64_t i = 0;
    rt_bytes_chk(b, off, n);
    if (rt_crc_mode == 0) rt_crc_select();
#ifdef RT_OS_CRC32C_HW
    if (rt_crc_mode == 2) return ~rt_crc_hw(b.p + off, n, c);
#endif
    if (n >= 8) {
        const uint8_t* q = b.p + off;
        const uint8_t* e = q + (n - (n & 7));   /* the end of the whole 8-byte groups */
        RT_CRC_UNROLL4
        while (q < e) {
            RT_CRC_STEP8(q, c);
            q += 8;
        }
        i = n - (n & 7);
    }
    for (; i < n; i++) c = rt_crc_tab[(c ^ b.p[off + i]) & 0xFFu] ^ (c >> 8);
    return ~c;
}
#undef RT_CRC_STEP8
#undef RT_CRC_UNROLL4
// core: id=runtime.rt_crc.rt_crc32c cost=On alloc=no syscalls=0 hot=none tune=SSE4.2 the same two paths as rt_crc32c_update, called with seed 0
static inline uint32_t rt_crc32c(rt_bytes b, int64_t off, int64_t n) {
    return rt_crc32c_update(0, b, off, n);
}
