/* std/mlnn/cm_mlnn_simd.c (B-2435 / B-2440): C11 SIMD fixed-point Int16->Int64 kernels
   (ARM64 NEON, x86_64 AVX2, portable scalar).
   Exact 64-bit row accumulation (max 256 * (-32768)^2 = 2^38 << 2^63, zero signed overflow UB),
   zero heap allocations, zero mutable global state, zero UB on empty/short/unaligned buffers. */
#include "vendor/cm_mlnn_simd.h"

#if defined(__ARM_NEON) || defined(__aarch64__)
#include <arm_neon.h>
#elif defined(__AVX2__)
#include <immintrin.h>
#endif

static inline __attribute__((unused)) int16_t cm_mlnn_read_be_i16(const uint8_t *p) {
    uint16_t u = ((uint16_t)p[0] << 8) | (uint16_t)p[1];
    return (int16_t)u;
}

static inline __attribute__((unused)) void cm_mlnn_write_be_i64(uint8_t *p, int64_t v) {
    uint64_t u = (uint64_t)v;
    p[0] = (uint8_t)((u >> 56) & 0xFFu);
    p[1] = (uint8_t)((u >> 48) & 0xFFu);
    p[2] = (uint8_t)((u >> 40) & 0xFFu);
    p[3] = (uint8_t)((u >> 32) & 0xFFu);
    p[4] = (uint8_t)((u >> 24) & 0xFFu);
    p[5] = (uint8_t)((u >> 16) & 0xFFu);
    p[6] = (uint8_t)((u >> 8) & 0xFFu);
    p[7] = (uint8_t)(u & 0xFFu);
}

static inline __attribute__((unused)) int64_t cm_mlnn_dot_i16_scalar(
    const int16_t *a, const int16_t *b, size_t n
) {
    int64_t acc = 0;
    for (size_t i = 0; i < n; i++) {
        acc += (int64_t)a[i] * (int64_t)b[i];
    }
    return acc;
}

static inline __attribute__((unused)) int64_t cm_mlnn_dot_i16_simd(
    const int16_t *a, const int16_t *b, size_t n
) {
#if defined(__ARM_NEON) || defined(__aarch64__)
    size_t i = 0;
    int64x2_t acc = vdupq_n_s64(0);
    for (; i + 8 <= n; i += 8) {
        int16x8_t va = vld1q_s16(a + i);
        int16x8_t vb = vld1q_s16(b + i);
        /* Each product fits in int32_t (max (-32768)*(-32768) = 2^30); widen to int64x2_t before adding. */
        int32x4_t lo = vmull_s16(vget_low_s16(va), vget_low_s16(vb));
        int32x4_t hi = vmull_s16(vget_high_s16(va), vget_high_s16(vb));
        acc = vaddw_s32(acc, vget_low_s32(lo));
        acc = vaddw_s32(acc, vget_high_s32(lo));
        acc = vaddw_s32(acc, vget_low_s32(hi));
        acc = vaddw_s32(acc, vget_high_s32(hi));
    }
    int64_t sum = vgetq_lane_s64(acc, 0) + vgetq_lane_s64(acc, 1);
    for (; i < n; i++) {
        sum += (int64_t)a[i] * (int64_t)b[i];
    }
    return sum;
#elif defined(__AVX2__)
    size_t i = 0;
    __m256i acc = _mm256_setzero_si256();
    for (; i + 8 <= n; i += 8) {
        __m128i va16 = _mm_loadu_si128((const __m128i *)(a + i));
        __m128i vb16 = _mm_loadu_si128((const __m128i *)(b + i));
        __m256i va32 = _mm256_cvtepi16_epi32(va16);
        __m256i vb32 = _mm256_cvtepi16_epi32(vb16);
        /* Exact signed 32x32->64 multiplies for even and odd lanes; avoids pmaddwd 32-bit overflow on (-32768)^2. */
        __m256i prod_even = _mm256_mul_epi32(va32, vb32);
        __m256i prod_odd = _mm256_mul_epi32(_mm256_srli_epi64(va32, 32), _mm256_srli_epi64(vb32, 32));
        acc = _mm256_add_epi64(acc, prod_even);
        acc = _mm256_add_epi64(acc, prod_odd);
    }
    int64_t lanes[4];
    _mm256_storeu_si256((__m256i *)lanes, acc);
    int64_t sum = lanes[0] + lanes[1] + lanes[2] + lanes[3];
    for (; i < n; i++) {
        sum += (int64_t)a[i] * (int64_t)b[i];
    }
    return sum;
#else
    return cm_mlnn_dot_i16_scalar(a, b, n);
#endif
}

/* Computes y[r] = sum_{c=0..cols-1} W[r*cols + c] * x[c] (big-endian int16 bytes in, big-endian int64 bytes out). */
int64_t cm_mlnn_matvec_i16_simd(
    const uint8_t *w_be, size_t w_len,
    const uint8_t *x_be, size_t x_len,
    int64_t rows, int64_t cols,
    uint8_t *out_be, size_t out_len
) {
    if (rows < 0 || cols < 0 || rows > 256 || cols > 256) return -1;
    if (w_be == NULL || x_be == NULL || out_be == NULL) return -1;
    size_t need_w = (size_t)rows * (size_t)cols * 2u;
    size_t need_x = (size_t)cols * 2u;
    size_t need_o = (size_t)rows * 8u;
    if (w_len < need_w || x_len < need_x || out_len < need_o) return -2;
    int16_t xv[256];
    int16_t wv[256];
    for (size_t c = 0; c < (size_t)cols; c++) {
        xv[c] = cm_mlnn_read_be_i16(x_be + c * 2u);
    }
    for (size_t r = 0; r < (size_t)rows; r++) {
        const uint8_t *rowp = w_be + r * (size_t)cols * 2u;
        for (size_t c = 0; c < (size_t)cols; c++) {
            wv[c] = cm_mlnn_read_be_i16(rowp + c * 2u);
        }
        int64_t acc = cm_mlnn_dot_i16_simd(wv, xv, (size_t)cols);
        cm_mlnn_write_be_i64(out_be + r * 8u, acc);
    }
    return rows;
}

/* Offset-based Int16->Int64 matvec over a single reusable scratch buffer (zero allocs). */
int64_t cm_mlnn_matvec_i16_simd_off(
    uint8_t *buf, size_t buf_len,
    int64_t w_off, int64_t x_off, int64_t out_off,
    int64_t rows, int64_t cols
) {
    if (rows < 0 || cols < 0 || rows > 256 || cols > 256) return -1;
    if (w_off < 0 || x_off < 0 || out_off < 0 || buf == NULL) return -1;
    size_t need_w = (size_t)rows * (size_t)cols * 2u;
    size_t need_x = (size_t)cols * 2u;
    size_t need_o = (size_t)rows * 8u;
    size_t wo = (size_t)w_off;
    size_t xo = (size_t)x_off;
    size_t oo = (size_t)out_off;
    if (wo > buf_len || need_w > buf_len - wo) return -2;
    if (xo > buf_len || need_x > buf_len - xo) return -2;
    if (oo > buf_len || need_o > buf_len - oo) return -2;
    if (need_o > 0u && ((need_w > 0u && oo < wo + need_w && wo < oo + need_o) ||
                        (need_x > 0u && oo < xo + need_x && xo < oo + need_o))) {
        return -3;
    }
    int16_t xv[256];
    int16_t wv[256];
    const uint8_t *x_be = buf + xo;
    const uint8_t *w_be = buf + wo;
    uint8_t *out_be = buf + oo;
    for (size_t c = 0; c < (size_t)cols; c++) {
        xv[c] = cm_mlnn_read_be_i16(x_be + c * 2u);
    }
    for (size_t r = 0; r < (size_t)rows; r++) {
        const uint8_t *rowp = w_be + r * (size_t)cols * 2u;
        for (size_t c = 0; c < (size_t)cols; c++) {
            wv[c] = cm_mlnn_read_be_i16(rowp + c * 2u);
        }
        int64_t acc = cm_mlnn_dot_i16_simd(wv, xv, (size_t)cols);
        cm_mlnn_write_be_i64(out_be + r * 8u, acc);
    }
    return rows;
}
