#include "vendor/cm_ocr_ctc_simd.h"
#include <string.h>

#if defined(__clang__)
#pragma STDC FP_CONTRACT OFF
#endif

/* Each SIMD lane owns one output pixel. Preserve tap order including padding. */
#if defined(__aarch64__) && defined(__ARM_NEON)
#include <arm_neon.h>
typedef float64x2_t lanes;
#define WIDTH 2
#define splat vdupq_n_f64
#define plus vaddq_f64
#define times vmulq_f64
#elif defined(__AVX2__)
#include <immintrin.h>
typedef __m256d lanes;
#define WIDTH 4
#define splat _mm256_set1_pd
#define plus _mm256_add_pd
#define times _mm256_mul_pd
#endif

/* Big-endian binary64, with no alignment or aliasing requirements. */
static double load(const uint8_t *p) {
    uint64_t bits = 0;
    for (int i = 0; i < 8; i++) bits = (bits << 8) | p[i];
    double x;
    memcpy(&x, &bits, 8);
    return x;
}

static void store(uint8_t *p, double x) {
    uint64_t bits;
    memcpy(&bits, &x, 8);
    for (int i = 7; i >= 0; --i) {
        p[i] = (uint8_t)bits;
        bits >>= 8;
    }
}

#ifdef WIDTH
static lanes read_vector(const uint8_t *p) {
    double a[WIDTH];
    for (int i = 0; i < WIDTH; ++i) a[i] = load(p + 8*i);
    lanes v;
    memcpy(&v, a, sizeof v);
    return v;
}
#endif

int64_t cm_ocr_conv(uint8_t *buf, size_t len, int64_t w, int64_t h, int64_t filters) {
    if (w < 2 || w > 8192 || h < 2 || h > 256 || filters < 1 || filters > 64) return -1;
    const int64_t stride = w + 2;
    const int64_t base = 10*filters + stride*(h+2);
    if ((uint64_t)(base + w*h*filters) > len/8) return -1;
    const uint8_t *image = buf + 80*filters;
    uint8_t *out = buf + 8*base;
    for (int64_t f = 0; f < filters; ++f) {
        double taps[9];
        for (int k = 0; k < 9; ++k) taps[k] = load(buf + 8*(9*f+k));
        double bias = load(buf + 8*(9*filters+f));
        for (int64_t y = 0; y < h; ++y) {
            const uint8_t *row = image + 8*y*stride;
            int64_t x = 0;
#ifdef WIDTH
            for (; x + WIDTH <= w; x += WIDTH) {
                lanes sum = splat(bias);
                for (int k = 0; k < 9; ++k) {
                    lanes pixels = read_vector(row + 8*(x+(k/3)*stride+k%3));
                    sum = plus(sum, times(splat(taps[k]), pixels));
                }
                double a[WIDTH];
                memcpy(a, &sum, sizeof sum);
                for (int j = 0; j < WIDTH; ++j) store(out + 8*(x+j), a[j]);
            }
#endif
            for (; x < w; ++x) {
                double sum = bias;
                for (int k = 0; k < 9; ++k)
                    sum += taps[k] * load(row + 8*(x+(k/3)*stride+k%3));
                store(out + 8*x, sum);
            }
            out += 8*w;
        }
    }
    return 0;
}
