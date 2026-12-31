/* std/mlnn_batch/cm_mlnn_batch_simd.c (B-2489):
   Bit-exact IEEE-754 C11/SIMD (ARM64 NEON, x86_64 AVX2, portable scalar) mini-batch
   Char-CNN + 1-Block MHSA forward/backward, InfoNCE + smooth hard-negative contrast,
   optional FNV-1a residual skip connection, and AdamW engine.
   Zero heap allocations, zero mutable globals, zero FMA contraction, exact fdlibm math
   matching std/num.cm so interpreter == C11 scalar == AVX2 == NEON to 0 ULPs. */
#if defined(__clang__)
#pragma STDC FP_CONTRACT OFF
#endif
#include "vendor/cm_mlnn_batch_simd.h"

#include <math.h>
#include <string.h>

#if defined(__aarch64__) && (defined(__ARM_NEON) || defined(__ARM_NEON__))
#include <arm_neon.h>
#define CM_MB_USE_NEON 1
#elif defined(__AVX2__)
#include <immintrin.h>
#define CM_MB_USE_AVX2 1
#endif

/* Fixed model and slab layout constants (must match std/mlnn_batch/minibatch.cm). */
#define CM_MB_MAX_BATCH      64
#define CM_MB_MAX_TOKENS     12
#define CM_MB_MAX_TOK_LEN    32
#define CM_MB_TOK_SLOT_BYTES 400u

#define CM_MB_THETA_BASE     23512u
#define CM_MB_THETA_SKIP     23576u

#define CM_MB_OFF_C3         512u
#define CM_MB_OFF_C4         1040u
#define CM_MB_OFF_C5         1712u
#define CM_MB_OFF_CB         2552u
#define CM_MB_OFF_LN1G       2616u
#define CM_MB_OFF_LN1B       2680u
#define CM_MB_OFF_WQ         2744u
#define CM_MB_OFF_WK         6840u
#define CM_MB_OFF_WV         10936u
#define CM_MB_OFF_WO         15032u
#define CM_MB_OFF_LN2G       19128u
#define CM_MB_OFF_LN2B       19192u
#define CM_MB_OFF_FW1        19256u
#define CM_MB_OFF_FB1        21304u
#define CM_MB_OFF_FW2        21336u
#define CM_MB_OFF_FB2        23384u
#define CM_MB_OFF_APOOL      23448u
#define CM_MB_OFF_ALPHA      23512u

#define CM_MB_SLAB_HDR       0u
#define CM_MB_SLAB_THETA     128u
#define CM_MB_SLAB_GRAD      188736u
#define CM_MB_SLAB_M         377344u
#define CM_MB_SLAB_V         565952u
#define CM_MB_SLAB_BEST      754560u
#define CM_MB_SLAB_TOKS      943168u
#define CM_MB_SLAB_FNV       1019968u
#define CM_MB_SLAB_SCRATCH   1118272u

/* ---------- Portable 4-wide IEEE-754 binary64 SIMD (strictly NO FMA!) ---------- */

#if defined(CM_MB_USE_NEON)
typedef struct {
    float64x2_t lo;
    float64x2_t hi;
} cm_mb_v4d;

static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_zero(void) {
    cm_mb_v4d r;
    r.lo = vdupq_n_f64(0.0);
    r.hi = vdupq_n_f64(0.0);
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_set1(double x) {
    cm_mb_v4d r;
    r.lo = vdupq_n_f64(x);
    r.hi = vdupq_n_f64(x);
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_loadu(const double *p) {
    cm_mb_v4d r;
    r.lo = vld1q_f64(p);
    r.hi = vld1q_f64(p + 2);
    return r;
}
static inline __attribute__((unused)) void cm_mb_v4_storeu(double *p, cm_mb_v4d v) {
    vst1q_f64(p, v.lo);
    vst1q_f64(p + 2, v.hi);
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_add(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r;
    r.lo = vaddq_f64(a.lo, b.lo);
    r.hi = vaddq_f64(a.hi, b.hi);
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_sub(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r;
    r.lo = vsubq_f64(a.lo, b.lo);
    r.hi = vsubq_f64(a.hi, b.hi);
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_mul(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r;
    r.lo = vmulq_f64(a.lo, b.lo);
    r.hi = vmulq_f64(a.hi, b.hi);
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_div(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r;
    r.lo = vdivq_f64(a.lo, b.lo);
    r.hi = vdivq_f64(a.hi, b.hi);
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_sqrt(cm_mb_v4d a) {
    cm_mb_v4d r;
    r.lo = vsqrtq_f64(a.lo);
    r.hi = vsqrtq_f64(a.hi);
    return r;
}
#elif defined(CM_MB_USE_AVX2)
typedef __m256d cm_mb_v4d;

static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_zero(void) { return _mm256_setzero_pd(); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_set1(double x) { return _mm256_set1_pd(x); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_loadu(const double *p) { return _mm256_loadu_pd(p); }
static inline __attribute__((unused)) void cm_mb_v4_storeu(double *p, cm_mb_v4d v) { _mm256_storeu_pd(p, v); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_add(cm_mb_v4d a, cm_mb_v4d b) { return _mm256_add_pd(a, b); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_sub(cm_mb_v4d a, cm_mb_v4d b) { return _mm256_sub_pd(a, b); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_mul(cm_mb_v4d a, cm_mb_v4d b) { return _mm256_mul_pd(a, b); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_div(cm_mb_v4d a, cm_mb_v4d b) { return _mm256_div_pd(a, b); }
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_sqrt(cm_mb_v4d a) { return _mm256_sqrt_pd(a); }
#else
typedef struct {
    double v[4];
} cm_mb_v4d;

static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_zero(void) {
    cm_mb_v4d r = {{0.0, 0.0, 0.0, 0.0}};
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_set1(double x) {
    cm_mb_v4d r = {{x, x, x, x}};
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_loadu(const double *p) {
    cm_mb_v4d r = {{p[0], p[1], p[2], p[3]}};
    return r;
}
static inline __attribute__((unused)) void cm_mb_v4_storeu(double *p, cm_mb_v4d a) {
    p[0] = a.v[0];
    p[1] = a.v[1];
    p[2] = a.v[2];
    p[3] = a.v[3];
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_add(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r = {{a.v[0] + b.v[0], a.v[1] + b.v[1], a.v[2] + b.v[2], a.v[3] + b.v[3]}};
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_sub(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r = {{a.v[0] - b.v[0], a.v[1] - b.v[1], a.v[2] - b.v[2], a.v[3] - b.v[3]}};
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_mul(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r = {{a.v[0] * b.v[0], a.v[1] * b.v[1], a.v[2] * b.v[2], a.v[3] * b.v[3]}};
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_div(cm_mb_v4d a, cm_mb_v4d b) {
    cm_mb_v4d r = {{a.v[0] / b.v[0], a.v[1] / b.v[1], a.v[2] / b.v[2], a.v[3] / b.v[3]}};
    return r;
}
static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_sqrt(cm_mb_v4d a) {
    cm_mb_v4d r = {{sqrt(a.v[0]), sqrt(a.v[1]), sqrt(a.v[2]), sqrt(a.v[3])}};
    return r;
}
#endif

static inline __attribute__((unused)) cm_mb_v4d cm_mb_v4_muladd(cm_mb_v4d acc, cm_mb_v4d a, cm_mb_v4d b) {
    return cm_mb_v4_add(acc, cm_mb_v4_mul(a, b));
}

/* ---------- Endian-independent IEEE-754 big-endian f64 codec ---------- */

static inline __attribute__((unused)) double cm_mb_read_be_f64(const uint8_t *p) {
    uint64_t u = ((uint64_t)p[0] << 56) | ((uint64_t)p[1] << 48) |
                 ((uint64_t)p[2] << 40) | ((uint64_t)p[3] << 32) |
                 ((uint64_t)p[4] << 24) | ((uint64_t)p[5] << 16) |
                 ((uint64_t)p[6] << 8)  | (uint64_t)p[7];
    double d;
    memcpy(&d, &u, sizeof(d));
    return d;
}

static inline __attribute__((unused)) void cm_mb_write_be_f64(uint8_t *p, double d) {
    uint64_t u;
    memcpy(&u, &d, sizeof(u));
    p[0] = (uint8_t)((u >> 56) & 0xFFu);
    p[1] = (uint8_t)((u >> 48) & 0xFFu);
    p[2] = (uint8_t)((u >> 40) & 0xFFu);
    p[3] = (uint8_t)((u >> 32) & 0xFFu);
    p[4] = (uint8_t)((u >> 24) & 0xFFu);
    p[5] = (uint8_t)((u >> 16) & 0xFFu);
    p[6] = (uint8_t)((u >> 8)  & 0xFFu);
    p[7] = (uint8_t)(u & 0xFFu);
}

static inline __attribute__((unused)) void cm_mb_unpack_f64(const uint8_t *src, double *dst, size_t n) {
    for (size_t i = 0; i < n; i++) {
        dst[i] = cm_mb_read_be_f64(src + i * 8u);
    }
}

static inline __attribute__((unused)) void cm_mb_pack_f64(const double *src, uint8_t *dst, size_t n) {
    for (size_t i = 0; i < n; i++) {
        cm_mb_write_be_f64(dst + i * 8u, src[i]);
    }
}

static inline __attribute__((unused)) int cm_mb_is_fin(double x) {
    return (x - x) == 0.0;
}

/* ---------- Exact fdlibm math matching std/num.cm & std/mlnn/layers.cm ---------- */

static inline __attribute__((unused)) uint64_t cm_mb_dbl_to_u64(double x) {
    uint64_t u;
    memcpy(&u, &x, sizeof(u));
    return u;
}

static inline __attribute__((unused)) double cm_mb_u64_to_dbl(uint64_t u) {
    double d;
    memcpy(&d, &u, sizeof(d));
    return d;
}

static inline __attribute__((unused)) double cm_mb_inf(void) {
    return cm_mb_u64_to_dbl(0x7FF0000000000000ULL);
}

static inline __attribute__((unused)) double cm_mb_nan(void) {
    return cm_mb_u64_to_dbl(0x7FF8000000000000ULL);
}

static inline __attribute__((unused)) double cm_mb_p2(int64_t n) {
    if (n > 1023) return cm_mb_inf();
    if (n >= -1022) return cm_mb_u64_to_dbl(((uint64_t)(n + 1023)) << 52);
    if (n >= -1074) return cm_mb_u64_to_dbl(1ULL << (n + 1074));
    return 0.0;
}

static inline __attribute__((unused)) double cm_mb_scale2(double y, int64_t k) {
    int64_t a = k / 2;
    return y * cm_mb_p2(a) * cm_mb_p2(k - a);
}

static inline __attribute__((unused)) double cm_mb_ln_core(double f, double k) {
    double s = f / (2.0 + f);
    double z = s * s;
    double w = z * z;
    double t1 = w * (0.3999999999989819 + w * (0.2222221103781659 + w * 0.15331487235865734));
    double t2 = z * (0.666666666666667 + w * (0.28571428626570206 + w * (0.18182896183483085 + w * 0.14619343453512615)));
    double r = t2 + t1;
    double hfsq = 0.5 * f * f;
    if (k == 0.0) {
        return f - (hfsq - s * (hfsq + r));
    }
    return k * 0.6931471803691238 - ((hfsq - (s * (hfsq + r) + k * 1.9082149292705877e-10)) - f);
}

static inline __attribute__((unused)) double cm_mb_exp(double x) {
    if (x != x) return x;
    if (x > 709.782712893384) return cm_mb_inf();
    if (x < -745.1332191019411) return 0.0;
    double kf = floor(x * 1.4426950408889634 + 0.5);
    double hi = x - kf * 0.6931471803691238;
    double lo = kf * 1.9082149292705877e-10;
    double r = hi - lo;
    double t = r * r;
    double c = r - t * (0.16666666666666666 + t * (-0.0027777777777777545 + t * (6.61375661353023e-5
        + t * (-1.653439072978006e-6 + t * (4.175222080963284e-8 + t * -1.0472493244623345e-9)))));
    double y = 1.0 - ((lo - (r * c) / (2.0 - c)) - hi);
    return cm_mb_scale2(y, (int64_t)kf);
}

static inline __attribute__((unused)) int64_t cm_mb_frexp_e(double x) {
    double y = x;
    int64_t adj = 0;
    if (y < 2.2250738585072014e-308) {
        y = y * 18014398509481984.0;
        adj = 54;
    }
    uint64_t b = cm_mb_dbl_to_u64(y);
    int64_t e = (int64_t)((b >> 52) & 2047ULL) - 1023;
    double m = cm_mb_u64_to_dbl((b & 4503599627370495ULL) | 4607182418800017408ULL);
    if (m > 1.4142135623730951) {
        return e + 1 - adj;
    }
    return e - adj;
}

static inline __attribute__((unused)) double cm_mb_ln(double x) {
    if (x != x || x < 0.0) return cm_mb_nan();
    if (x == 0.0) return 0.0 - cm_mb_inf();
    if (x == cm_mb_inf()) return x;
    int64_t e = cm_mb_frexp_e(x);
    double m = cm_mb_scale2(x, 0 - e);
    double k = (double)e;
    if (m == 1.0) {
        return k * 0.6931471803691238 + k * 1.9082149292705877e-10;
    }
    return cm_mb_ln_core(m - 1.0, k);
}

static inline __attribute__((unused)) double cm_mb_expm1(double x) {
    if (fabs(x) >= 0.34657359027997264) {
        return cm_mb_exp(x) - 1.0;
    }
    double q = 0.5 + x * (0.16666666666666666 + x * (0.041666666666666664 + x * (0.008333333333333333
        + x * (0.001388888888888889 + x * (0.0001984126984126984 + x * (2.48015873015873e-5
        + x * (2.7557319223985893e-6 + x * (2.755731922398589e-7 + x * (2.505210838544172e-8
        + x * (2.08767569878681e-9 + x * (1.6059043836821613e-10 + x * (1.1470745597729725e-11
        + x * (7.647163731819816e-13 + x * 4.779477332387385e-14)))))))))))));
    return x + x * x * q;
}

static inline __attribute__((unused)) double cm_mb_tanh(double x) {
    if (x != x) return x;
    double a = fabs(x);
    if (a < 1e-9) return x;
    if (a >= 19.1) {
        return (x < 0.0) ? -1.0 : 1.0;
    }
    double t = cm_mb_expm1(2.0 * a);
    double z = t / (t + 2.0);
    if (a >= 1.0) {
        z = 1.0 - 2.0 / (t + 2.0);
    }
    return (x < 0.0) ? -z : z;
}

static inline __attribute__((unused)) double cm_mb_sigmoid(double x) {
    if (x != x) return x;
    if (x >= 37.0) return 1.0;
    if (x <= -745.0) return 0.0;
    if (x >= 0.0) {
        return 1.0 / (1.0 + cm_mb_exp(0.0 - x));
    }
    double e = cm_mb_exp(x);
    return e / (1.0 + e);
}

static inline __attribute__((unused)) double cm_mb_gelu(double x) {
    if (x > 10.0) return x;
    if (x < -10.0) return 0.0;
    double x3 = x * x * x;
    double inner = 0.7978845608028654 * (x + 0.044715 * x3);
    return 0.5 * x * (1.0 + cm_mb_tanh(inner));
}

static inline __attribute__((unused)) double cm_mb_gelu_grad(double x) {
    if (x > 10.0) return 1.0;
    if (x < -10.0) return 0.0;
    double x2 = x * x;
    double inner = 0.7978845608028654 * (x + 0.044715 * x * x2);
    double t = cm_mb_tanh(inner);
    double dt = (1.0 - t * t) * 0.7978845608028654 * (1.0 + 0.134145 * x2);
    return 0.5 * (1.0 + t) + 0.5 * x * dt;
}

/* ---------- Scratch bump allocator inside caller slab (32-byte aligned, 0 malloc) ---------- */

typedef struct {
    uint8_t *cur;
    uint8_t *end;
    int oom;
} cm_mb_arena;

static inline __attribute__((unused)) void cm_mb_arena_init(cm_mb_arena *a, uint8_t *base, size_t len) {
    a->cur = base;
    a->end = base + len;
    a->oom = 0;
}

static inline __attribute__((unused)) void *cm_mb_arena_alloc(cm_mb_arena *a, size_t bytes) {
    uintptr_t p = (uintptr_t)a->cur;
    uintptr_t aligned = (p + 31u) & ~(uintptr_t)31u;
    size_t pad = (size_t)(aligned - p);
    size_t avail = (size_t)(a->end - a->cur);
    if (pad > avail || bytes > avail - pad) {
        a->oom = 1;
        return NULL;
    }
    uint8_t *res = a->cur + pad;
    a->cur = res + bytes;
    return (void *)res;
}

static inline __attribute__((unused)) double *cm_mb_arena_dbl(cm_mb_arena *a, size_t n) {
    return (double *)cm_mb_arena_alloc(a, n * sizeof(double));
}

/* ---------- Bit-exact register-blocked SIMD GEMM kernels (NO FMA, sequential k) ---------- */

/* C[M x N] = (bias ? bias[j] : 0) + A[M x K] @ B[K x N]; N must be multiple of 8. */
static inline __attribute__((unused)) void cm_mb_gemm_nn_b(
    const double *A, const double *B, const double *bias, double *C,
    size_t M, size_t N, size_t K
) {
    size_t i = 0;
    for (; i + 4u <= M; i += 4u) {
        const double *a0 = A + (i + 0u) * K;
        const double *a1 = A + (i + 1u) * K;
        const double *a2 = A + (i + 2u) * K;
        const double *a3 = A + (i + 3u) * K;
        for (size_t j = 0; j < N; j += 8u) {
            cm_mb_v4d c00 = bias ? cm_mb_v4_loadu(bias + j) : cm_mb_v4_zero();
            cm_mb_v4d c01 = bias ? cm_mb_v4_loadu(bias + j + 4u) : cm_mb_v4_zero();
            cm_mb_v4d c10 = c00, c11 = c01;
            cm_mb_v4d c20 = c00, c21 = c01;
            cm_mb_v4d c30 = c00, c31 = c01;
            for (size_t k = 0; k < K; k++) {
                const double *bp = B + k * N + j;
                cm_mb_v4d b0 = cm_mb_v4_loadu(bp);
                cm_mb_v4d b1 = cm_mb_v4_loadu(bp + 4u);
                cm_mb_v4d va0 = cm_mb_v4_set1(a0[k]);
                c00 = cm_mb_v4_muladd(c00, b0, va0);
                c01 = cm_mb_v4_muladd(c01, b1, va0);
                cm_mb_v4d va1 = cm_mb_v4_set1(a1[k]);
                c10 = cm_mb_v4_muladd(c10, b0, va1);
                c11 = cm_mb_v4_muladd(c11, b1, va1);
                cm_mb_v4d va2 = cm_mb_v4_set1(a2[k]);
                c20 = cm_mb_v4_muladd(c20, b0, va2);
                c21 = cm_mb_v4_muladd(c21, b1, va2);
                cm_mb_v4d va3 = cm_mb_v4_set1(a3[k]);
                c30 = cm_mb_v4_muladd(c30, b0, va3);
                c31 = cm_mb_v4_muladd(c31, b1, va3);
            }
            cm_mb_v4_storeu(C + (i + 0u) * N + j, c00);
            cm_mb_v4_storeu(C + (i + 0u) * N + j + 4u, c01);
            cm_mb_v4_storeu(C + (i + 1u) * N + j, c10);
            cm_mb_v4_storeu(C + (i + 1u) * N + j + 4u, c11);
            cm_mb_v4_storeu(C + (i + 2u) * N + j, c20);
            cm_mb_v4_storeu(C + (i + 2u) * N + j + 4u, c21);
            cm_mb_v4_storeu(C + (i + 3u) * N + j, c30);
            cm_mb_v4_storeu(C + (i + 3u) * N + j + 4u, c31);
        }
    }
    for (; i < M; i++) {
        const double *ai = A + i * K;
        for (size_t j = 0; j < N; j += 8u) {
            cm_mb_v4d c0 = bias ? cm_mb_v4_loadu(bias + j) : cm_mb_v4_zero();
            cm_mb_v4d c1 = bias ? cm_mb_v4_loadu(bias + j + 4u) : cm_mb_v4_zero();
            for (size_t k = 0; k < K; k++) {
                const double *bp = B + k * N + j;
                cm_mb_v4d va = cm_mb_v4_set1(ai[k]);
                c0 = cm_mb_v4_muladd(c0, cm_mb_v4_loadu(bp), va);
                c1 = cm_mb_v4_muladd(c1, cm_mb_v4_loadu(bp + 4u), va);
            }
            cm_mb_v4_storeu(C + i * N + j, c0);
            cm_mb_v4_storeu(C + i * N + j + 4u, c1);
        }
    }
}

/* dW[M x N] += A^T[M x T] @ B[T x N] where A is [T x M], B is [T x N]; M multiple of 4, N multiple of 8. */
static inline __attribute__((unused)) void cm_mb_gemm_tn_add(
    const double *A, const double *B, double *dW,
    size_t T, size_t M, size_t N
) {
    for (size_t r = 0; r < M; r += 4u) {
        for (size_t c = 0; c < N; c += 8u) {
            cm_mb_v4d g00 = cm_mb_v4_loadu(dW + (r + 0u) * N + c);
            cm_mb_v4d g01 = cm_mb_v4_loadu(dW + (r + 0u) * N + c + 4u);
            cm_mb_v4d g10 = cm_mb_v4_loadu(dW + (r + 1u) * N + c);
            cm_mb_v4d g11 = cm_mb_v4_loadu(dW + (r + 1u) * N + c + 4u);
            cm_mb_v4d g20 = cm_mb_v4_loadu(dW + (r + 2u) * N + c);
            cm_mb_v4d g21 = cm_mb_v4_loadu(dW + (r + 2u) * N + c + 4u);
            cm_mb_v4d g30 = cm_mb_v4_loadu(dW + (r + 3u) * N + c);
            cm_mb_v4d g31 = cm_mb_v4_loadu(dW + (r + 3u) * N + c + 4u);
            for (size_t t = 0; t < T; t++) {
                const double *bp = B + t * N + c;
                const double *ap = A + t * M + r;
                cm_mb_v4d b0 = cm_mb_v4_loadu(bp);
                cm_mb_v4d b1 = cm_mb_v4_loadu(bp + 4u);
                cm_mb_v4d a0 = cm_mb_v4_set1(ap[0]);
                g00 = cm_mb_v4_muladd(g00, a0, b0);
                g01 = cm_mb_v4_muladd(g01, a0, b1);
                cm_mb_v4d a1 = cm_mb_v4_set1(ap[1]);
                g10 = cm_mb_v4_muladd(g10, a1, b0);
                g11 = cm_mb_v4_muladd(g11, a1, b1);
                cm_mb_v4d a2 = cm_mb_v4_set1(ap[2]);
                g20 = cm_mb_v4_muladd(g20, a2, b0);
                g21 = cm_mb_v4_muladd(g21, a2, b1);
                cm_mb_v4d a3 = cm_mb_v4_set1(ap[3]);
                g30 = cm_mb_v4_muladd(g30, a3, b0);
                g31 = cm_mb_v4_muladd(g31, a3, b1);
            }
            cm_mb_v4_storeu(dW + (r + 0u) * N + c, g00);
            cm_mb_v4_storeu(dW + (r + 0u) * N + c + 4u, g01);
            cm_mb_v4_storeu(dW + (r + 1u) * N + c, g10);
            cm_mb_v4_storeu(dW + (r + 1u) * N + c + 4u, g11);
            cm_mb_v4_storeu(dW + (r + 2u) * N + c, g20);
            cm_mb_v4_storeu(dW + (r + 2u) * N + c + 4u, g21);
            cm_mb_v4_storeu(dW + (r + 3u) * N + c, g30);
            cm_mb_v4_storeu(dW + (r + 3u) * N + c + 4u, g31);
        }
    }
}

/* Fused QKV input grad preserving exact r=0..63 order: ((acc + dq*wq) + dk*wk) + dv*wv. */
static inline __attribute__((unused)) void cm_mb_qkv_bwd_x(
    const double *dQ, const double *dK, const double *dV,
    const double *Wq, const double *Wk, const double *Wv,
    double *d_ln1, size_t T
) {
    size_t t = 0;
    for (; t + 4u <= T; t += 4u) {
        const double *q0 = dQ + (t + 0u) * 64u, *q1 = dQ + (t + 1u) * 64u, *q2 = dQ + (t + 2u) * 64u, *q3 = dQ + (t + 3u) * 64u;
        const double *k0 = dK + (t + 0u) * 64u, *k1 = dK + (t + 1u) * 64u, *k2 = dK + (t + 2u) * 64u, *k3 = dK + (t + 3u) * 64u;
        const double *v0 = dV + (t + 0u) * 64u, *v1 = dV + (t + 1u) * 64u, *v2 = dV + (t + 2u) * 64u, *v3 = dV + (t + 3u) * 64u;
        for (size_t c = 0; c < 64u; c += 8u) {
            cm_mb_v4d o00 = cm_mb_v4_zero(), o01 = cm_mb_v4_zero();
            cm_mb_v4d o10 = cm_mb_v4_zero(), o11 = cm_mb_v4_zero();
            cm_mb_v4d o20 = cm_mb_v4_zero(), o21 = cm_mb_v4_zero();
            cm_mb_v4d o30 = cm_mb_v4_zero(), o31 = cm_mb_v4_zero();
            for (size_t r = 0; r < 64u; r++) {
                cm_mb_v4d w0 = cm_mb_v4_loadu(Wq + r * 64u + c);
                cm_mb_v4d w1 = cm_mb_v4_loadu(Wq + r * 64u + c + 4u);
                cm_mb_v4d s0 = cm_mb_v4_set1(q0[r]), s1 = cm_mb_v4_set1(q1[r]), s2 = cm_mb_v4_set1(q2[r]), s3 = cm_mb_v4_set1(q3[r]);
                o00 = cm_mb_v4_muladd(o00, s0, w0); o01 = cm_mb_v4_muladd(o01, s0, w1);
                o10 = cm_mb_v4_muladd(o10, s1, w0); o11 = cm_mb_v4_muladd(o11, s1, w1);
                o20 = cm_mb_v4_muladd(o20, s2, w0); o21 = cm_mb_v4_muladd(o21, s2, w1);
                o30 = cm_mb_v4_muladd(o30, s3, w0); o31 = cm_mb_v4_muladd(o31, s3, w1);

                w0 = cm_mb_v4_loadu(Wk + r * 64u + c);
                w1 = cm_mb_v4_loadu(Wk + r * 64u + c + 4u);
                s0 = cm_mb_v4_set1(k0[r]); s1 = cm_mb_v4_set1(k1[r]); s2 = cm_mb_v4_set1(k2[r]); s3 = cm_mb_v4_set1(k3[r]);
                o00 = cm_mb_v4_muladd(o00, s0, w0); o01 = cm_mb_v4_muladd(o01, s0, w1);
                o10 = cm_mb_v4_muladd(o10, s1, w0); o11 = cm_mb_v4_muladd(o11, s1, w1);
                o20 = cm_mb_v4_muladd(o20, s2, w0); o21 = cm_mb_v4_muladd(o21, s2, w1);
                o30 = cm_mb_v4_muladd(o30, s3, w0); o31 = cm_mb_v4_muladd(o31, s3, w1);

                w0 = cm_mb_v4_loadu(Wv + r * 64u + c);
                w1 = cm_mb_v4_loadu(Wv + r * 64u + c + 4u);
                s0 = cm_mb_v4_set1(v0[r]); s1 = cm_mb_v4_set1(v1[r]); s2 = cm_mb_v4_set1(v2[r]); s3 = cm_mb_v4_set1(v3[r]);
                o00 = cm_mb_v4_muladd(o00, s0, w0); o01 = cm_mb_v4_muladd(o01, s0, w1);
                o10 = cm_mb_v4_muladd(o10, s1, w0); o11 = cm_mb_v4_muladd(o11, s1, w1);
                o20 = cm_mb_v4_muladd(o20, s2, w0); o21 = cm_mb_v4_muladd(o21, s2, w1);
                o30 = cm_mb_v4_muladd(o30, s3, w0); o31 = cm_mb_v4_muladd(o31, s3, w1);
            }
            cm_mb_v4_storeu(d_ln1 + (t + 0u) * 64u + c, o00);
            cm_mb_v4_storeu(d_ln1 + (t + 0u) * 64u + c + 4u, o01);
            cm_mb_v4_storeu(d_ln1 + (t + 1u) * 64u + c, o10);
            cm_mb_v4_storeu(d_ln1 + (t + 1u) * 64u + c + 4u, o11);
            cm_mb_v4_storeu(d_ln1 + (t + 2u) * 64u + c, o20);
            cm_mb_v4_storeu(d_ln1 + (t + 2u) * 64u + c + 4u, o21);
            cm_mb_v4_storeu(d_ln1 + (t + 3u) * 64u + c, o30);
            cm_mb_v4_storeu(d_ln1 + (t + 3u) * 64u + c + 4u, o31);
        }
    }
    for (; t < T; t++) {
        const double *qt = dQ + t * 64u, *kt = dK + t * 64u, *vt = dV + t * 64u;
        for (size_t c = 0; c < 64u; c += 8u) {
            cm_mb_v4d o0 = cm_mb_v4_zero(), o1 = cm_mb_v4_zero();
            for (size_t r = 0; r < 64u; r++) {
                cm_mb_v4d sq = cm_mb_v4_set1(qt[r]);
                o0 = cm_mb_v4_muladd(o0, sq, cm_mb_v4_loadu(Wq + r * 64u + c));
                o1 = cm_mb_v4_muladd(o1, sq, cm_mb_v4_loadu(Wq + r * 64u + c + 4u));
                cm_mb_v4d sk = cm_mb_v4_set1(kt[r]);
                o0 = cm_mb_v4_muladd(o0, sk, cm_mb_v4_loadu(Wk + r * 64u + c));
                o1 = cm_mb_v4_muladd(o1, sk, cm_mb_v4_loadu(Wk + r * 64u + c + 4u));
                cm_mb_v4d sv = cm_mb_v4_set1(vt[r]);
                o0 = cm_mb_v4_muladd(o0, sv, cm_mb_v4_loadu(Wv + r * 64u + c));
                o1 = cm_mb_v4_muladd(o1, sv, cm_mb_v4_loadu(Wv + r * 64u + c + 4u));
            }
            cm_mb_v4_storeu(d_ln1 + t * 64u + c, o0);
            cm_mb_v4_storeu(d_ln1 + t * 64u + c + 4u, o1);
        }
    }
}

static inline __attribute__((unused)) void cm_mb_transpose(const double *src, double *dst, size_t rows, size_t cols) {
    for (size_t r = 0; r < rows; r++) {
        for (size_t c = 0; c < cols; c++) {
            dst[c * rows + r] = src[r * cols + c];
        }
    }
}

static inline __attribute__((unused)) void cm_mb_transpose_conv(
    const double *src, double *dst, size_t nf, size_t kw
) {
    memset(dst, 0, kw * 24u * sizeof(double));
    for (size_t f = 0; f < nf; f++) {
        for (size_t td = 0; td < kw; td++) {
            dst[td * 24u + f] = src[f * kw + td];
        }
    }
}

/* ---------- Public @foreign #1: Bit-exact GEMM over BE f64 in slab ---------- */

int64_t cm_mb_gemm_f64_simd(
    uint8_t *slab, size_t slab_len,
    int64_t a_off, int64_t b_off, int64_t c_off,
    int64_t m, int64_t n_k_packed
) {
    if (slab == NULL || a_off < 0 || b_off < 0 || c_off < 0 || m < 0) return -1;
    int64_t n = (int64_t)(((uint64_t)n_k_packed >> 32) & 0xFFFFFFFFULL);
    int64_t k = (int64_t)((uint64_t)n_k_packed & 0xFFFFFFFFULL);
    if (m > 4096 || n < 0 || n > 4096 || k < 0 || k > 4096) return -1;

    size_t mu = (size_t)m, nu = (size_t)n, ku = (size_t)k;
    size_t need_a = mu * ku * 8u;
    size_t need_b = ku * nu * 8u;
    size_t need_c = mu * nu * 8u;
    size_t ao = (size_t)a_off, bo = (size_t)b_off, co = (size_t)c_off;
    if (ao > slab_len || need_a > slab_len - ao) return -2;
    if (bo > slab_len || need_b > slab_len - bo) return -2;
    if (co > slab_len || need_c > slab_len - co) return -2;
    if (need_c > 0u && ((need_a > 0u && co < ao + need_a && ao < co + need_c) ||
                        (need_b > 0u && co < bo + need_b && bo < co + need_c))) {
        return -3;
    }
    if (mu == 0u || nu == 0u) return 0;

    const uint8_t *ap = slab + ao;
    const uint8_t *bp = slab + bo;
    uint8_t *cp = slab + co;

    /* Tiled 4-wide across columns j..j+3, sequential p = 0..k-1: 0 malloc, 0 ULPs vs scalar. */
    double b_tile[64][4];
    for (size_t j = 0; j < nu; j += 4u) {
        size_t jw = (j + 4u <= nu) ? 4u : (nu - j);
        for (size_t i = 0; i < mu; i++) {
            cm_mb_v4d acc = cm_mb_v4_zero();
            for (size_t p0 = 0; p0 < ku; p0 += 64u) {
                size_t pw = (p0 + 64u <= ku) ? 64u : (ku - p0);
                for (size_t t = 0; t < pw; t++) {
                    const uint8_t *brow = bp + ((p0 + t) * nu + j) * 8u;
                    b_tile[t][0] = cm_mb_read_be_f64(brow);
                    b_tile[t][1] = (jw > 1u) ? cm_mb_read_be_f64(brow + 8u) : 0.0;
                    b_tile[t][2] = (jw > 2u) ? cm_mb_read_be_f64(brow + 16u) : 0.0;
                    b_tile[t][3] = (jw > 3u) ? cm_mb_read_be_f64(brow + 24u) : 0.0;
                }
                const uint8_t *arow = ap + (i * ku + p0) * 8u;
                for (size_t t = 0; t < pw; t++) {
                    cm_mb_v4d va = cm_mb_v4_set1(cm_mb_read_be_f64(arow + t * 8u));
                    cm_mb_v4d vb = cm_mb_v4_loadu(b_tile[t]);
                    acc = cm_mb_v4_muladd(acc, va, vb);
                }
            }
            double out4[4];
            cm_mb_v4_storeu(out4, acc);
            uint8_t *crow = cp + (i * nu + j) * 8u;
            for (size_t lane = 0; lane < jw; lane++) {
                cm_mb_write_be_f64(crow + lane * 8u, out4[lane]);
            }
        }
    }
    return (int64_t)(mu * nu);
}

/* ---------- Public @foreign #2: Zero-alloc tokenizer into slab slot ---------- */

int64_t cm_mb_tokenize_into_slab(
    const char *s, size_t s_len,
    uint8_t *slab, size_t slab_len,
    int64_t slot_off
) {
    if (slab == NULL || slot_off < 0) return -1;
    if (s == NULL && s_len > 0u) return -1;
    size_t so = (size_t)slot_off;
    if (so > slab_len || CM_MB_TOK_SLOT_BYTES > slab_len - so) return -2;

    uint8_t *slot = slab + so;
    memset(slot, 0, CM_MB_TOK_SLOT_BYTES);
    uint8_t *lens = slot + 1u;
    uint8_t *ids = slot + 16u;

    size_t nt = 0;
    size_t i = 0;
    while (i < s_len && nt < CM_MB_MAX_TOKENS) {
        while (i < s_len) {
            uint8_t c = (uint8_t)s[i];
            if (c != 32u && c != 9u && c != 10u && c != 13u) break;
            i++;
        }
        if (i >= s_len) break;
        size_t len = 0;
        size_t base = nt * CM_MB_MAX_TOK_LEN;
        while (i < s_len) {
            uint8_t raw_c = (uint8_t)s[i];
            if (raw_c == 32u || raw_c == 9u || raw_c == 10u || raw_c == 13u) break;
            if (len < CM_MB_MAX_TOK_LEN) {
                uint32_t c = (raw_c >= 97u && raw_c <= 122u) ? (uint32_t)(raw_c - 32u) : (uint32_t)raw_c;
                ids[base + len] = (uint8_t)((c ^ (c >> 6)) & 63u);
                len++;
            }
            i++;
        }
        lens[nt] = (uint8_t)len;
        nt++;
    }
    slot[0] = (uint8_t)nt;
    return (int64_t)nt;
}

/* ---------- Deterministic 4-lane SIMD AdamW core (0 ULPs vs stand-in) ---------- */

static inline __attribute__((unused)) double cm_mb_gn2_4lane_native(const double *g, size_t n) {
    cm_mb_v4d vacc = cm_mb_v4_zero();
    size_t i = 0;
    for (; i + 4u <= n; i += 4u) {
        cm_mb_v4d vg = cm_mb_v4_loadu(g + i);
        vacc = cm_mb_v4_muladd(vacc, vg, vg);
    }
    double lanes[4];
    cm_mb_v4_storeu(lanes, vacc);
    for (; i < n; i++) {
        lanes[0] = lanes[0] + g[i] * g[i];
    }
    return (lanes[0] + lanes[1]) + (lanes[2] + lanes[3]);
}

static inline __attribute__((unused)) void cm_mb_adamw_update_tile(
    double *th, const double *g, double *m, double *v, size_t len,
    double lr, double decay, double sc, double bc1, double bc2
) {
    cm_mb_v4d v_sc = cm_mb_v4_set1(sc);
    cm_mb_v4d v_b1 = cm_mb_v4_set1(0.9);
    cm_mb_v4d v_1mb1 = cm_mb_v4_set1(0.1);
    cm_mb_v4d v_b2 = cm_mb_v4_set1(0.999);
    cm_mb_v4d v_1mb2 = cm_mb_v4_set1(0.001);
    cm_mb_v4d v_decay = cm_mb_v4_set1(decay);
    cm_mb_v4d v_lr = cm_mb_v4_set1(lr);
    cm_mb_v4d v_bc1 = cm_mb_v4_set1(bc1);
    cm_mb_v4d v_bc2 = cm_mb_v4_set1(bc2);
    cm_mb_v4d v_eps = cm_mb_v4_set1(1e-8);

    size_t i = 0;
    for (; i + 4u <= len; i += 4u) {
        cm_mb_v4d vg = cm_mb_v4_mul(cm_mb_v4_loadu(g + i), v_sc);
        cm_mb_v4d vm = cm_mb_v4_add(cm_mb_v4_mul(v_b1, cm_mb_v4_loadu(m + i)), cm_mb_v4_mul(v_1mb1, vg));
        cm_mb_v4d vv = cm_mb_v4_add(cm_mb_v4_mul(v_b2, cm_mb_v4_loadu(v + i)), cm_mb_v4_mul(cm_mb_v4_mul(v_1mb2, vg), vg));
        cm_mb_v4d v_mhat = cm_mb_v4_div(vm, v_bc1);
        cm_mb_v4d v_vhat = cm_mb_v4_div(vv, v_bc2);
        cm_mb_v4d v_den = cm_mb_v4_add(cm_mb_v4_sqrt(v_vhat), v_eps);
        cm_mb_v4d v_step = cm_mb_v4_div(cm_mb_v4_mul(v_lr, v_mhat), v_den);
        cm_mb_v4d v_th = cm_mb_v4_sub(cm_mb_v4_mul(cm_mb_v4_loadu(th + i), v_decay), v_step);
        cm_mb_v4_storeu(m + i, vm);
        cm_mb_v4_storeu(v + i, vv);
        cm_mb_v4_storeu(th + i, v_th);
    }
    for (; i < len; i++) {
        double gi = g[i] * sc;
        double mi = 0.9 * m[i] + 0.1 * gi;
        double vi = 0.999 * v[i] + (0.001 * gi) * gi;
        m[i] = mi;
        v[i] = vi;
        th[i] = th[i] * decay - (lr * (mi / bc1)) / (sqrt(vi / bc2) + 1e-8);
    }
}

/* ---------- Public @foreign #3: Standalone bit-exact AdamW step over slab ---------- */

static inline __attribute__((unused)) int64_t cm_mb_adamw_validate_vecs(
    const uint8_t *th_be, const uint8_t *g_be,
    const uint8_t *m_be, const uint8_t *v_be, size_t nu
) {
    for (size_t i = 0; i < nu; i++) {
        double ti = cm_mb_read_be_f64(th_be + i * 8u);
        double gi = cm_mb_read_be_f64(g_be + i * 8u);
        double mi = cm_mb_read_be_f64(m_be + i * 8u);
        double vi = cm_mb_read_be_f64(v_be + i * 8u);
        if (!cm_mb_is_fin(ti) || !cm_mb_is_fin(gi) || !cm_mb_is_fin(mi) || !cm_mb_is_fin(vi)) {
            return -4;
        }
        if (vi < 0.0) return -1;
    }
    return 0;
}

static inline __attribute__((unused)) int cm_mb_adamw_can_commit(
    const uint8_t *th_be, const uint8_t *g_be,
    const uint8_t *m_be, const uint8_t *v_be,
    size_t nu, double lr, double decay, double sc, double bc1, double bc2
) {
    double tbuf[256], gbuf[256], mbuf[256], vbuf[256];
    size_t pos = 0;
    while (pos < nu) {
        size_t chunk = (nu - pos >= 256u) ? 256u : (nu - pos);
        cm_mb_unpack_f64(th_be + pos * 8u, tbuf, chunk);
        cm_mb_unpack_f64(g_be + pos * 8u, gbuf, chunk);
        cm_mb_unpack_f64(m_be + pos * 8u, mbuf, chunk);
        cm_mb_unpack_f64(v_be + pos * 8u, vbuf, chunk);
        cm_mb_adamw_update_tile(tbuf, gbuf, mbuf, vbuf, chunk, lr, decay, sc, bc1, bc2);
        for (size_t j = 0; j < chunk; j++) {
            if (!cm_mb_is_fin(tbuf[j]) || !cm_mb_is_fin(mbuf[j]) || !cm_mb_is_fin(vbuf[j])) {
                return 0;
            }
        }
        pos += chunk;
    }
    return 1;
}

int64_t cm_mb_adamw_step_slab(
    uint8_t *slab, size_t slab_len,
    int64_t n, int64_t data_off, int64_t hp_off
) {
    if (slab == NULL || n < 1 || n > 1048576 || data_off < 0 || hp_off < 0) return -1;
    size_t nu = (size_t)n;
    size_t doff = (size_t)data_off;
    size_t hoff = (size_t)hp_off;
    size_t vec_bytes = nu * 8u;
    size_t need_data = vec_bytes * 4u;
    if (hoff > slab_len || 40u > slab_len - hoff) return -2;
    if (doff > slab_len || need_data > slab_len - doff) return -2;

    double lr   = cm_mb_read_be_f64(slab + hoff + 0u);
    double wd   = cm_mb_read_be_f64(slab + hoff + 8u);
    double clip = cm_mb_read_be_f64(slab + hoff + 16u);
    double bc1  = cm_mb_read_be_f64(slab + hoff + 24u);
    double bc2  = cm_mb_read_be_f64(slab + hoff + 32u);
    if (!cm_mb_is_fin(lr) || !cm_mb_is_fin(wd) || !cm_mb_is_fin(clip) || !cm_mb_is_fin(bc1) || !cm_mb_is_fin(bc2)) {
        return -4;
    }
    if (lr < 0.0 || wd < 0.0 || clip < 0.0 || bc1 <= 0.0 || bc2 <= 0.0) return -1;
    double decay = 1.0 - lr * wd;
    if (!cm_mb_is_fin(decay)) return -4;

    uint8_t *th_be = slab + doff;
    const uint8_t *g_be = slab + doff + vec_bytes;
    uint8_t *m_be = slab + doff + vec_bytes * 2u;
    uint8_t *v_be = slab + doff + vec_bytes * 3u;
    int64_t vrc = cm_mb_adamw_validate_vecs(th_be, g_be, m_be, v_be, nu);
    if (vrc != 0) return vrc;

    /* Pass 1: 4-lane deterministic gn2 over 256-element tiles (256 is a multiple of 4). */
    double gbuf[256];
    cm_mb_v4d vacc = cm_mb_v4_zero();
    size_t pos = 0;
    size_t n4 = nu & ~(size_t)3u;
    while (pos < n4) {
        size_t chunk = (n4 - pos >= 256u) ? 256u : (n4 - pos);
        cm_mb_unpack_f64(g_be + pos * 8u, gbuf, chunk);
        for (size_t j = 0; j < chunk; j += 4u) {
            cm_mb_v4d vg = cm_mb_v4_loadu(gbuf + j);
            vacc = cm_mb_v4_muladd(vacc, vg, vg);
        }
        pos += chunk;
    }
    double lanes[4];
    cm_mb_v4_storeu(lanes, vacc);
    for (size_t i = n4; i < nu; i++) {
        double gi = cm_mb_read_be_f64(g_be + i * 8u);
        lanes[0] = lanes[0] + gi * gi;
    }
    double gn2 = (lanes[0] + lanes[1]) + (lanes[2] + lanes[3]);
    if (!cm_mb_is_fin(gn2)) return -4;
    double gn = sqrt(gn2);
    double sc = (gn > clip && clip > 0.0) ? (clip / gn) : 1.0;
    if (!cm_mb_adamw_can_commit(th_be, g_be, m_be, v_be, nu, lr, decay, sc, bc1, bc2)) {
        return -4;
    }

    /* Pass 2: 4-wide SIMD parameter update over 256-element tiles. */
    double tbuf[256], mbuf[256], vbuf[256];
    pos = 0;
    while (pos < nu) {
        size_t chunk = (nu - pos >= 256u) ? 256u : (nu - pos);
        cm_mb_unpack_f64(th_be + pos * 8u, tbuf, chunk);
        cm_mb_unpack_f64(g_be + pos * 8u, gbuf, chunk);
        cm_mb_unpack_f64(m_be + pos * 8u, mbuf, chunk);
        cm_mb_unpack_f64(v_be + pos * 8u, vbuf, chunk);
        cm_mb_adamw_update_tile(tbuf, gbuf, mbuf, vbuf, chunk, lr, decay, sc, bc1, bc2);
        cm_mb_pack_f64(tbuf, th_be + pos * 8u, chunk);
        cm_mb_pack_f64(mbuf, m_be + pos * 8u, chunk);
        cm_mb_pack_f64(vbuf, v_be + pos * 8u, chunk);
        pos += chunk;
    }
    return 0;
}

/* ---------- Encoder layer helpers for cm_mb_batch_step_slab ---------- */

static inline __attribute__((unused)) void cm_mb_cnn_bank_fwd(
    const double *cbuf, size_t tl, size_t k, size_t nf, size_t co,
    const double *w_T, const double *bias_pad,
    uint8_t *arg_row, double *pre_row, double *emb_row
) {
    size_t span = (tl >= k) ? (tl - k + 1u) : 1u;
    for (size_t f0 = 0; f0 < nf; f0 += 4u) {
        size_t fw = (f0 + 4u <= nf) ? 4u : (nf - f0);
        double best[4] = {-1e30, -1e30, -1e30, -1e30};
        uint8_t bp[4] = {0u, 0u, 0u, 0u};
        cm_mb_v4d vb = cm_mb_v4_loadu(bias_pad + co + f0);
        for (size_t p = 0; p < span; p++) {
            size_t k_eff = (tl > p) ? ((tl - p < k) ? (tl - p) : k) : 0u;
            size_t n_taps = k_eff * 8u;
            const double *xp = cbuf + p * 8u;
            cm_mb_v4d acc = vb;
            for (size_t td = 0; td < n_taps; td++) {
                cm_mb_v4d vw = cm_mb_v4_loadu(w_T + td * 24u + f0);
                acc = cm_mb_v4_muladd(acc, vw, cm_mb_v4_set1(xp[td]));
            }
            double vals[4];
            cm_mb_v4_storeu(vals, acc);
            for (size_t lane = 0; lane < fw; lane++) {
                if (vals[lane] > best[lane]) {
                    best[lane] = vals[lane];
                    bp[lane] = (uint8_t)p;
                }
            }
        }
        for (size_t lane = 0; lane < fw; lane++) {
            size_t idx = co + f0 + lane;
            arg_row[idx] = bp[lane];
            pre_row[idx] = best[lane];
            emb_row[idx] = cm_mb_gelu(best[lane]);
        }
    }
}

static inline __attribute__((unused)) void cm_mb_ln_fwd(
    const double *x, const double *g, const double *b,
    double *out, double *inv_out, size_t T
) {
    for (size_t t = 0; t < T; t++) {
        const double *xt = x + t * 64u;
        double *yt = out + t * 64u;
        double mu = 0.0;
        for (size_t d = 0; d < 64u; d++) mu += xt[d];
        mu /= 64.0;
        double vs = 0.0;
        for (size_t d = 0; d < 64u; d++) {
            double df = xt[d] - mu;
            vs += df * df;
        }
        double inv = 1.0 / sqrt(vs / 64.0 + 1e-5);
        inv_out[t] = inv;
        cm_mb_v4d vmu = cm_mb_v4_set1(mu);
        cm_mb_v4d vinv = cm_mb_v4_set1(inv);
        for (size_t d = 0; d < 64u; d += 4u) {
            cm_mb_v4d xh = cm_mb_v4_mul(cm_mb_v4_sub(cm_mb_v4_loadu(xt + d), vmu), vinv);
            cm_mb_v4d y = cm_mb_v4_add(cm_mb_v4_mul(xh, cm_mb_v4_loadu(g + d)), cm_mb_v4_loadu(b + d));
            cm_mb_v4_storeu(yt + d, y);
        }
    }
}

static inline __attribute__((unused)) void cm_mb_ln_bwd_add(
    const double *d_out, const double *x, const double *inv_arr,
    const double *g, double *grad_g, double *grad_b, double *d_x_acc, size_t T
) {
    for (size_t t = 0; t < T; t++) {
        const double *xt = x + t * 64u;
        const double *dyt = d_out + t * 64u;
        double *dxt = d_x_acc + t * 64u;
        double inv = inv_arr[t];
        double mu = 0.0;
        for (size_t d = 0; d < 64u; d++) mu += xt[d];
        mu /= 64.0;
        double s1 = 0.0, s2 = 0.0;
        for (size_t d = 0; d < 64u; d++) {
            double xh = (xt[d] - mu) * inv;
            double dy = dyt[d];
            grad_g[d] = grad_g[d] + dy * xh;
            grad_b[d] = grad_b[d] + dy;
            double dxh = dy * g[d];
            s1 = s1 + dxh;
            s2 = s2 + dxh * xh;
        }
        double scale = inv / 64.0;
        cm_mb_v4d vmu = cm_mb_v4_set1(mu);
        cm_mb_v4d vinv = cm_mb_v4_set1(inv);
        cm_mb_v4d vscale = cm_mb_v4_set1(scale);
        cm_mb_v4d v64 = cm_mb_v4_set1(64.0);
        cm_mb_v4d vs1 = cm_mb_v4_set1(s1);
        cm_mb_v4d vs2 = cm_mb_v4_set1(s2);
        for (size_t d = 0; d < 64u; d += 4u) {
            cm_mb_v4d xh = cm_mb_v4_mul(cm_mb_v4_sub(cm_mb_v4_loadu(xt + d), vmu), vinv);
            cm_mb_v4d term = cm_mb_v4_mul(cm_mb_v4_mul(v64, cm_mb_v4_loadu(dyt + d)), cm_mb_v4_loadu(g + d));
            cm_mb_v4d dx = cm_mb_v4_mul(vscale, cm_mb_v4_sub(cm_mb_v4_sub(term, vs1), cm_mb_v4_mul(xh, vs2)));
            cm_mb_v4_storeu(dxt + d, cm_mb_v4_add(cm_mb_v4_loadu(dxt + d), dx));
        }
    }
}

static inline __attribute__((unused)) void cm_mb_mhsa_fwd_seq(
    const double *Q, const double *K, const double *V,
    double *attn_p_seq, double *attn_out, size_t tb, size_t nt
) {
    for (size_t h = 0; h < 4u; h++) {
        size_t ho = h * 16u;
        for (size_t qi = 0; qi < nt; qi++) {
            double *ap = attn_p_seq + h * 144u + qi * 12u;
            const double *qq = Q + (tb + qi) * 64u + ho;
            double mx = -1e30;
            for (size_t kj = 0; kj < nt; kj++) {
                const double *kk = K + (tb + kj) * 64u + ho;
                double dot = 0.0;
                for (size_t d = 0; d < 16u; d++) dot += qq[d] * kk[d];
                double sc = dot * 0.25;
                ap[kj] = sc;
                if (sc > mx) mx = sc;
            }
            double den = 0.0;
            for (size_t kj = 0; kj < nt; kj++) {
                double e = cm_mb_exp(ap[kj] - mx);
                ap[kj] = e;
                den += e;
            }
            for (size_t kj = 0; kj < nt; kj++) ap[kj] /= den;

            cm_mb_v4d s0 = cm_mb_v4_zero(), s1 = cm_mb_v4_zero(), s2 = cm_mb_v4_zero(), s3 = cm_mb_v4_zero();
            for (size_t kj = 0; kj < nt; kj++) {
                cm_mb_v4d vw = cm_mb_v4_set1(ap[kj]);
                const double *vv = V + (tb + kj) * 64u + ho;
                s0 = cm_mb_v4_muladd(s0, vw, cm_mb_v4_loadu(vv + 0u));
                s1 = cm_mb_v4_muladd(s1, vw, cm_mb_v4_loadu(vv + 4u));
                s2 = cm_mb_v4_muladd(s2, vw, cm_mb_v4_loadu(vv + 8u));
                s3 = cm_mb_v4_muladd(s3, vw, cm_mb_v4_loadu(vv + 12u));
            }
            double *ao = attn_out + (tb + qi) * 64u + ho;
            cm_mb_v4_storeu(ao + 0u, s0);
            cm_mb_v4_storeu(ao + 4u, s1);
            cm_mb_v4_storeu(ao + 8u, s2);
            cm_mb_v4_storeu(ao + 12u, s3);
        }
    }
}

static inline __attribute__((unused)) void cm_mb_mhsa_bwd_seq(
    const double *Q, const double *K, const double *V,
    const double *attn_p_seq, const double *d_attn,
    double *dQ, double *dK, double *dV, size_t tb, size_t nt
) {
    double dar[12];
    for (size_t h = 0; h < 4u; h++) {
        size_t ho = h * 16u;
        for (size_t qi = 0; qi < nt; qi++) {
            const double *ap = attn_p_seq + h * 144u + qi * 12u;
            const double *ga = d_attn + (tb + qi) * 64u + ho;
            cm_mb_v4d g0 = cm_mb_v4_loadu(ga + 0u), g1 = cm_mb_v4_loadu(ga + 4u);
            cm_mb_v4d g2 = cm_mb_v4_loadu(ga + 8u), g3 = cm_mb_v4_loadu(ga + 12u);
            double sda = 0.0;
            for (size_t kj = 0; kj < nt; kj++) {
                const double *vv = V + (tb + kj) * 64u + ho;
                double *dv = dV + (tb + kj) * 64u + ho;
                double da = 0.0;
                for (size_t d = 0; d < 16u; d++) da += ga[d] * vv[d];
                cm_mb_v4d vp = cm_mb_v4_set1(ap[kj]);
                cm_mb_v4_storeu(dv + 0u, cm_mb_v4_muladd(cm_mb_v4_loadu(dv + 0u), vp, g0));
                cm_mb_v4_storeu(dv + 4u, cm_mb_v4_muladd(cm_mb_v4_loadu(dv + 4u), vp, g1));
                cm_mb_v4_storeu(dv + 8u, cm_mb_v4_muladd(cm_mb_v4_loadu(dv + 8u), vp, g2));
                cm_mb_v4_storeu(dv + 12u, cm_mb_v4_muladd(cm_mb_v4_loadu(dv + 12u), vp, g3));
                dar[kj] = da;
                sda += ap[kj] * da;
            }
            const double *qq = Q + (tb + qi) * 64u + ho;
            double *dq = dQ + (tb + qi) * 64u + ho;
            cm_mb_v4d qv0 = cm_mb_v4_loadu(qq + 0u), qv1 = cm_mb_v4_loadu(qq + 4u);
            cm_mb_v4d qv2 = cm_mb_v4_loadu(qq + 8u), qv3 = cm_mb_v4_loadu(qq + 12u);
            cm_mb_v4d dq0 = cm_mb_v4_loadu(dq + 0u), dq1 = cm_mb_v4_loadu(dq + 4u);
            cm_mb_v4d dq2 = cm_mb_v4_loadu(dq + 8u), dq3 = cm_mb_v4_loadu(dq + 12u);
            for (size_t kj = 0; kj < nt; kj++) {
                double ds = ap[kj] * (dar[kj] - sda) * 0.25;
                cm_mb_v4d vds = cm_mb_v4_set1(ds);
                const double *kk = K + (tb + kj) * 64u + ho;
                double *dk = dK + (tb + kj) * 64u + ho;
                dq0 = cm_mb_v4_muladd(dq0, vds, cm_mb_v4_loadu(kk + 0u));
                dq1 = cm_mb_v4_muladd(dq1, vds, cm_mb_v4_loadu(kk + 4u));
                dq2 = cm_mb_v4_muladd(dq2, vds, cm_mb_v4_loadu(kk + 8u));
                dq3 = cm_mb_v4_muladd(dq3, vds, cm_mb_v4_loadu(kk + 12u));
                cm_mb_v4_storeu(dk + 0u, cm_mb_v4_muladd(cm_mb_v4_loadu(dk + 0u), vds, qv0));
                cm_mb_v4_storeu(dk + 4u, cm_mb_v4_muladd(cm_mb_v4_loadu(dk + 4u), vds, qv1));
                cm_mb_v4_storeu(dk + 8u, cm_mb_v4_muladd(cm_mb_v4_loadu(dk + 8u), vds, qv2));
                cm_mb_v4_storeu(dk + 12u, cm_mb_v4_muladd(cm_mb_v4_loadu(dk + 12u), vds, qv3));
            }
            cm_mb_v4_storeu(dq + 0u, dq0);
            cm_mb_v4_storeu(dq + 4u, dq1);
            cm_mb_v4_storeu(dq + 8u, dq2);
            cm_mb_v4_storeu(dq + 12u, dq3);
        }
    }
}

static inline __attribute__((unused)) void cm_mb_cnn_bwd_k_seq(
    const double *th_d, const uint8_t *slot, size_t tb, size_t nt,
    const uint8_t *argmax_p, const double *cnn_pre, const double *d_tok,
    size_t kk, double *grad_d
) {
    size_t nf = (kk == 3u) ? 22u : 21u;
    size_t co = (kk == 3u) ? 0u : ((kk == 4u) ? 22u : 43u);
    size_t wo = (kk == 3u) ? CM_MB_OFF_C3 : ((kk == 4u) ? CM_MB_OFF_C4 : CM_MB_OFF_C5);
    const uint8_t *lens = slot + 1u;
    const uint8_t *ids = slot + 16u;
    for (size_t t = 0; t < nt; t++) {
        size_t tl = (size_t)lens[t];
        size_t t_idx = (tb + t) * 64u + co;
        for (size_t f = 0; f < nf; f++) {
            double g = d_tok[t_idx + f] * cm_mb_gelu_grad(cnn_pre[t_idx + f]);
            grad_d[CM_MB_OFF_CB + co + f] = grad_d[CM_MB_OFF_CB + co + f] + g;
            size_t bp = (size_t)argmax_p[t_idx + f];
            cm_mb_v4d vg = cm_mb_v4_set1(g);
            for (size_t tap = 0; tap < kk; tap++) {
                if (bp + tap < tl) {
                    size_t cid = (size_t)ids[t * CM_MB_MAX_TOK_LEN + bp + tap];
                    size_t w_idx = wo + (f * kk + tap) * 8u;
                    size_t c_idx = cid * 8u;
                    cm_mb_v4d cw0 = cm_mb_v4_loadu(th_d + c_idx);
                    cm_mb_v4d cw1 = cm_mb_v4_loadu(th_d + c_idx + 4u);
                    cm_mb_v4d ww0 = cm_mb_v4_loadu(th_d + w_idx);
                    cm_mb_v4d ww1 = cm_mb_v4_loadu(th_d + w_idx + 4u);
                    cm_mb_v4_storeu(grad_d + w_idx,      cm_mb_v4_muladd(cm_mb_v4_loadu(grad_d + w_idx),      vg, cw0));
                    cm_mb_v4_storeu(grad_d + w_idx + 4u, cm_mb_v4_muladd(cm_mb_v4_loadu(grad_d + w_idx + 4u), vg, cw1));
                    cm_mb_v4_storeu(grad_d + c_idx,      cm_mb_v4_muladd(cm_mb_v4_loadu(grad_d + c_idx),      vg, ww0));
                    cm_mb_v4_storeu(grad_d + c_idx + 4u, cm_mb_v4_muladd(cm_mb_v4_loadu(grad_d + c_idx + 4u), vg, ww1));
                }
            }
        }
    }
}

static inline __attribute__((unused)) double cm_mb_dot64(const double *a, const double *b) {
    double s = 0.0;
    for (size_t d = 0; d < 64u; d++) s += a[d] * b[d];
    return s;
}

static inline __attribute__((unused)) double cm_mb_loss_and_grad(
    const double *out_emb, size_t B, double tau, double hn_w, double margin, double *d_emb
) {
    double inv_b = 1.0 / (double)B;
    double pr[CM_MB_MAX_BATCH + 1];
    double loss = 0.0;
    size_t po = B;
    size_t no = 2u * B;

    for (size_t bi = 0; bi < B; bi++) {
        const double *ea = out_emb + bi * 64u;
        double mx = -1e30;
        double s_pos = 0.0;
        double s_neg = 0.0;
        for (size_t k = 0; k <= B; k++) {
            size_t c_seq = (k == 0u) ? (po + bi)
                         : (k == 1u) ? (no + bi)
                         : (po + ((k - 2u < bi) ? (k - 2u) : (k - 1u)));
            double dot = cm_mb_dot64(ea, out_emb + c_seq * 64u);
            if (k == 0u) s_pos = dot;
            if (k == 1u) s_neg = dot;
            double z = (k == 1u) ? ((dot + margin) / tau) : (dot / tau);
            pr[k] = z;
            if (z > mx) mx = z;
        }
        double p0_shift = pr[0] - mx;
        double den = 0.0;
        for (size_t k = 0; k <= B; k++) {
            double e = cm_mb_exp(pr[k] - mx);
            pr[k] = e;
            den += e;
        }
        double row_loss = (cm_mb_ln(den) - p0_shift) / (double)B;

        double *da = d_emb + bi * 64u;
        for (size_t k = 0; k <= B; k++) {
            size_t c_seq = (k == 0u) ? (po + bi)
                         : (k == 1u) ? (no + bi)
                         : (po + ((k - 2u < bi) ? (k - 2u) : (k - 1u)));
            double w = (pr[k] / den - ((k == 0u) ? 1.0 : 0.0)) / (tau * (double)B);
            cm_mb_v4d vw = cm_mb_v4_set1(w);
            const double *ec = out_emb + c_seq * 64u;
            double *dc = d_emb + c_seq * 64u;
            for (size_t d = 0; d < 64u; d += 4u) {
                cm_mb_v4_storeu(da + d, cm_mb_v4_muladd(cm_mb_v4_loadu(da + d), vw, cm_mb_v4_loadu(ec + d)));
                cm_mb_v4_storeu(dc + d, cm_mb_v4_muladd(cm_mb_v4_loadu(dc + d), vw, cm_mb_v4_loadu(ea + d)));
            }
        }
        if (hn_w > 0.0) {
            double delta = (s_neg - s_pos + margin) / tau;
            double sp_val = (delta > 0.0)
                ? (delta + cm_mb_ln(1.0 + cm_mb_exp(0.0 - delta)))
                : cm_mb_ln(1.0 + cm_mb_exp(delta));
            row_loss = row_loss + (hn_w * tau * sp_val) / (double)B;
            double sig = cm_mb_sigmoid(delta);
            double hw = (hn_w * sig) / (double)B;
            cm_mb_v4d vhw = cm_mb_v4_set1(hw);
            const double *ep = out_emb + (po + bi) * 64u;
            const double *en = out_emb + (no + bi) * 64u;
            double *dp = d_emb + (po + bi) * 64u;
            double *dn = d_emb + (no + bi) * 64u;
            for (size_t d = 0; d < 64u; d += 4u) {
                cm_mb_v4d vea = cm_mb_v4_loadu(ea + d);
                cm_mb_v4d vdiff = cm_mb_v4_sub(cm_mb_v4_loadu(en + d), cm_mb_v4_loadu(ep + d));
                cm_mb_v4_storeu(da + d, cm_mb_v4_muladd(cm_mb_v4_loadu(da + d), vhw, vdiff));
                cm_mb_v4_storeu(dp + d, cm_mb_v4_sub(cm_mb_v4_loadu(dp + d), cm_mb_v4_mul(vhw, vea)));
                cm_mb_v4_storeu(dn + d, cm_mb_v4_muladd(cm_mb_v4_loadu(dn + d), vhw, vea));
            }
        }
        loss = loss + row_loss;
    }
    (void)inv_b;
    return loss;
}

/* ---------- Public @foreign #4: Batched forward / loss / backward / fused AdamW ---------- */

int64_t cm_mb_batch_step_slab(
    uint8_t *slab, size_t slab_len,
    int64_t batch_size, int64_t mode_flags
) {
    if (slab == NULL || batch_size < 1 || batch_size > CM_MB_MAX_BATCH) return -1;
    size_t B = (size_t)batch_size;
    size_t S = 3u * B;
    int use_skip = (mode_flags & 1) != 0;
    int do_adamw = (mode_flags & 2) != 0;
    int eval_cal = (mode_flags & 4) != 0;
    size_t n_params = use_skip ? CM_MB_THETA_SKIP : CM_MB_THETA_BASE;

    size_t need_min = CM_MB_SLAB_SCRATCH + 561152u + 278528u * B;
    if (slab_len < need_min) return -2;

    double tau    = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 0u);
    double hn_w   = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 8u);
    double margin = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 16u);
    if (!cm_mb_is_fin(tau) || !cm_mb_is_fin(hn_w) || !cm_mb_is_fin(margin)) return -4;
    if (tau <= 0.0 || hn_w < 0.0 || margin < 0.0) return -1;

    /* Validate tokenized slots and compute exact T_total. */
    size_t seq_tok_off[3 * CM_MB_MAX_BATCH];
    size_t seq_nt[3 * CM_MB_MAX_BATCH];
    size_t T = 0;
    for (size_t s = 0; s < S; s++) {
        const uint8_t *slot = slab + CM_MB_SLAB_TOKS + s * CM_MB_TOK_SLOT_BYTES;
        size_t nt = (size_t)slot[0];
        if (nt < 1u || nt > CM_MB_MAX_TOKENS) return -3;
        for (size_t t = 0; t < nt; t++) {
            size_t tl = (size_t)slot[1u + t];
            if (tl < 1u || tl > CM_MB_MAX_TOK_LEN) return -3;
            for (size_t p = 0; p < tl; p++) {
                if (slot[16u + t * CM_MB_MAX_TOK_LEN + p] >= 64u) return -1;
            }
        }
        seq_tok_off[s] = T;
        seq_nt[s] = nt;
        T += nt;
    }

    /* Bump-allocate aligned working arrays from slab scratch (0 heap allocs). */
    cm_mb_arena ar;
    cm_mb_arena_init(&ar, slab + CM_MB_SLAB_SCRATCH, slab_len - CM_MB_SLAB_SCRATCH);

    double *th_d   = cm_mb_arena_dbl(&ar, CM_MB_THETA_SKIP);
    double *grad_d = cm_mb_arena_dbl(&ar, CM_MB_THETA_SKIP);
    double *c3_T   = cm_mb_arena_dbl(&ar, 24u * 24u);
    double *c4_T   = cm_mb_arena_dbl(&ar, 32u * 24u);
    double *c5_T   = cm_mb_arena_dbl(&ar, 40u * 24u);
    double *wq_T   = cm_mb_arena_dbl(&ar, 4096u);
    double *wk_T   = cm_mb_arena_dbl(&ar, 4096u);
    double *wv_T   = cm_mb_arena_dbl(&ar, 4096u);
    double *wo_T   = cm_mb_arena_dbl(&ar, 4096u);
    double *fw1_T  = cm_mb_arena_dbl(&ar, 2048u);
    double *fw2_T  = cm_mb_arena_dbl(&ar, 2048u);

    double *fnv_d    = cm_mb_arena_dbl(&ar, S * 64u);
    double *raw_emb  = cm_mb_arena_dbl(&ar, S * 64u);
    double *v_neural = cm_mb_arena_dbl(&ar, S * 64u);
    double *u_skip   = cm_mb_arena_dbl(&ar, S * 64u);
    double *out_emb  = cm_mb_arena_dbl(&ar, S * 64u);
    double *d_emb    = cm_mb_arena_dbl(&ar, S * 64u);
    double *norm_r   = cm_mb_arena_dbl(&ar, S);
    double *norm_u   = cm_mb_arena_dbl(&ar, S);
    double *pool_p   = cm_mb_arena_dbl(&ar, S * 12u);
    double *attn_p   = cm_mb_arena_dbl(&ar, S * 576u);

    uint8_t *argmax_p = (uint8_t *)cm_mb_arena_alloc(&ar, T * 64u);
    double *cnn_pre   = cm_mb_arena_dbl(&ar, T * 64u);
    double *tok_emb   = cm_mb_arena_dbl(&ar, T * 64u);
    double *ln1_out   = cm_mb_arena_dbl(&ar, T * 64u);
    double *ln1_inv   = cm_mb_arena_dbl(&ar, T);
    double *q_buf     = cm_mb_arena_dbl(&ar, T * 64u);
    double *k_buf     = cm_mb_arena_dbl(&ar, T * 64u);
    double *v_buf     = cm_mb_arena_dbl(&ar, T * 64u);
    double *attn_out  = cm_mb_arena_dbl(&ar, T * 64u);
    double *res1      = cm_mb_arena_dbl(&ar, T * 64u);
    double *ln2_out   = cm_mb_arena_dbl(&ar, T * 64u);
    double *ln2_inv   = cm_mb_arena_dbl(&ar, T);
    double *ffn_pre   = cm_mb_arena_dbl(&ar, T * 32u);
    double *ffn_hid   = cm_mb_arena_dbl(&ar, T * 32u);
    double *res2      = cm_mb_arena_dbl(&ar, T * 64u);
    double *d_r2      = cm_mb_arena_dbl(&ar, T * 64u);
    double *d_ln2     = cm_mb_arena_dbl(&ar, T * 64u);
    double *dh_buf    = cm_mb_arena_dbl(&ar, T * 32u);
    if (ar.oom) return -2;

    /* Unpack parameters & optional FNV vectors from BE f64. */
    cm_mb_unpack_f64(slab + CM_MB_SLAB_THETA, th_d, n_params);
    for (size_t i = 0; i < n_params; i++) {
        if (!cm_mb_is_fin(th_d[i])) return -4;
    }
    if (use_skip) {
        cm_mb_unpack_f64(slab + CM_MB_SLAB_FNV, fnv_d, S * 64u);
        for (size_t i = 0; i < S * 64u; i++) {
            if (!cm_mb_is_fin(fnv_d[i])) return -4;
        }
    }

    /* Transpose weights once per mini-batch for 4x8 SIMD GEMMs. */
    cm_mb_transpose_conv(th_d + CM_MB_OFF_C3, c3_T, 22u, 24u);
    cm_mb_transpose_conv(th_d + CM_MB_OFF_C4, c4_T, 21u, 32u);
    cm_mb_transpose_conv(th_d + CM_MB_OFF_C5, c5_T, 21u, 40u);
    cm_mb_transpose(th_d + CM_MB_OFF_WQ,  wq_T,  64u, 64u);
    cm_mb_transpose(th_d + CM_MB_OFF_WK,  wk_T,  64u, 64u);
    cm_mb_transpose(th_d + CM_MB_OFF_WV,  wv_T,  64u, 64u);
    cm_mb_transpose(th_d + CM_MB_OFF_WO,  wo_T,  64u, 64u);
    cm_mb_transpose(th_d + CM_MB_OFF_FW1, fw1_T, 32u, 64u);
    cm_mb_transpose(th_d + CM_MB_OFF_FW2, fw2_T, 64u, 32u);

    double bias_pad[68];
    memcpy(bias_pad, th_d + CM_MB_OFF_CB, 64u * sizeof(double));
    bias_pad[64] = 0.0; bias_pad[65] = 0.0; bias_pad[66] = 0.0; bias_pad[67] = 0.0;

    /* 1. Char-CNN forward over all S sequences / T tokens. */
    double cbuf[CM_MB_MAX_TOK_LEN * 8];
    for (size_t s = 0; s < S; s++) {
        const uint8_t *slot = slab + CM_MB_SLAB_TOKS + s * CM_MB_TOK_SLOT_BYTES;
        const uint8_t *lens = slot + 1u;
        const uint8_t *ids  = slot + 16u;
        size_t tb = seq_tok_off[s];
        size_t nt = seq_nt[s];
        for (size_t t = 0; t < nt; t++) {
            size_t tl = (size_t)lens[t];
            for (size_t p = 0; p < tl; p++) {
                size_t cid = (size_t)ids[t * CM_MB_MAX_TOK_LEN + p];
                memcpy(cbuf + p * 8u, th_d + cid * 8u, 8u * sizeof(double));
            }
            size_t row = (tb + t) * 64u;
            cm_mb_cnn_bank_fwd(cbuf, tl, 3u, 22u, 0u,  c3_T, bias_pad, argmax_p + row, cnn_pre + row, tok_emb + row);
            cm_mb_cnn_bank_fwd(cbuf, tl, 4u, 21u, 22u, c4_T, bias_pad, argmax_p + row, cnn_pre + row, tok_emb + row);
            cm_mb_cnn_bank_fwd(cbuf, tl, 5u, 21u, 43u, c5_T, bias_pad, argmax_p + row, cnn_pre + row, tok_emb + row);
        }
    }

    /* 2. LN1 + Q/K/V batched GEMMs + 4-head MHSA + Wo + residual 1. */
    cm_mb_ln_fwd(tok_emb, th_d + CM_MB_OFF_LN1G, th_d + CM_MB_OFF_LN1B, ln1_out, ln1_inv, T);
    cm_mb_gemm_nn_b(ln1_out, wq_T, NULL, q_buf, T, 64u, 64u);
    cm_mb_gemm_nn_b(ln1_out, wk_T, NULL, k_buf, T, 64u, 64u);
    cm_mb_gemm_nn_b(ln1_out, wv_T, NULL, v_buf, T, 64u, 64u);
    for (size_t s = 0; s < S; s++) {
        cm_mb_mhsa_fwd_seq(q_buf, k_buf, v_buf, attn_p + s * 576u, attn_out, seq_tok_off[s], seq_nt[s]);
    }
    cm_mb_gemm_nn_b(attn_out, wo_T, NULL, res1, T, 64u, 64u);
    for (size_t i = 0; i < T * 64u; i += 4u) {
        cm_mb_v4_storeu(res1 + i, cm_mb_v4_add(cm_mb_v4_loadu(res1 + i), cm_mb_v4_loadu(tok_emb + i)));
    }

    /* 3. LN2 + FFN1 + GELU + FFN2 + residual 2. */
    cm_mb_ln_fwd(res1, th_d + CM_MB_OFF_LN2G, th_d + CM_MB_OFF_LN2B, ln2_out, ln2_inv, T);
    cm_mb_gemm_nn_b(ln2_out, fw1_T, th_d + CM_MB_OFF_FB1, ffn_pre, T, 32u, 64u);
    for (size_t i = 0; i < T * 32u; i++) {
        ffn_hid[i] = cm_mb_gelu(ffn_pre[i]);
    }
    cm_mb_gemm_nn_b(ffn_hid, fw2_T, th_d + CM_MB_OFF_FB2, res2, T, 64u, 32u);
    for (size_t i = 0; i < T * 64u; i += 4u) {
        cm_mb_v4_storeu(res2 + i, cm_mb_v4_add(cm_mb_v4_loadu(res1 + i), cm_mb_v4_loadu(res2 + i)));
    }

    /* 4. Attention pooling + L2 norm + optional FNV-1a residual skip. */
    const double *apw = th_d + CM_MB_OFF_APOOL;
    const double *alpha = th_d + CM_MB_OFF_ALPHA;
    for (size_t s = 0; s < S; s++) {
        size_t tb = seq_tok_off[s];
        size_t nt = seq_nt[s];
        double *pp = pool_p + s * 12u;
        double mx = -1e30;
        for (size_t t = 0; t < nt; t++) {
            double pl = cm_mb_dot64(res2 + (tb + t) * 64u, apw);
            pp[t] = pl;
            if (pl > mx) mx = pl;
        }
        double den = 0.0;
        for (size_t t = 0; t < nt; t++) {
            double e = cm_mb_exp(pp[t] - mx);
            pp[t] = e;
            den += e;
        }
        for (size_t t = 0; t < nt; t++) pp[t] /= den;

        double *re = raw_emb + s * 64u;
        for (size_t d = 0; d < 64u; d += 4u) {
            cm_mb_v4d acc = cm_mb_v4_zero();
            for (size_t t = 0; t < nt; t++) {
                acc = cm_mb_v4_muladd(acc, cm_mb_v4_set1(pp[t]), cm_mb_v4_loadu(res2 + (tb + t) * 64u + d));
            }
            cm_mb_v4_storeu(re + d, acc);
        }
        double n2 = 1e-12;
        for (size_t d = 0; d < 64u; d++) n2 += re[d] * re[d];
        double nr = sqrt(n2);
        norm_r[s] = nr;
        double *vn = v_neural + s * 64u;
        for (size_t d = 0; d < 64u; d++) vn[d] = re[d] / nr;

        double *oe = out_emb + s * 64u;
        if (!use_skip) {
            memcpy(oe, vn, 64u * sizeof(double));
        } else {
            const double *vf = fnv_d + s * 64u;
            double *us = u_skip + s * 64u;
            double nu2 = 1e-12;
            for (size_t d = 0; d < 64u; d++) {
                double u = vf[d] + alpha[d] * vn[d];
                us[d] = u;
                nu2 += u * u;
            }
            double nu = sqrt(nu2);
            norm_u[s] = nu;
            for (size_t d = 0; d < 64u; d++) oe[d] = us[d] / nu;
        }
    }

    /* Fast path: calibration forward-only pairwise loss sum over B triplets. */
    if (eval_cal) {
        double cal_sum = 0.0;
        for (size_t bi = 0; bi < B; bi++) {
            double sp_raw = cm_mb_dot64(out_emb + bi * 64u, out_emb + (B + bi) * 64u);
            double sn_raw = cm_mb_dot64(out_emb + bi * 64u, out_emb + (2u * B + bi) * 64u);
            double zp = sp_raw / tau;
            double zn = (sn_raw + margin) / tau;
            double mx = (zp > zn) ? zp : zn;
            double den = cm_mb_exp(zp - mx) + cm_mb_exp(zn - mx);
            cal_sum = cal_sum + (cm_mb_ln(den) - (zp - mx));
            if (hn_w > 0.0) {
                double delta = (sn_raw - sp_raw + margin) / tau;
                double sp_val = (delta > 0.0)
                    ? (delta + cm_mb_ln(1.0 + cm_mb_exp(0.0 - delta)))
                    : cm_mb_ln(1.0 + cm_mb_exp(delta));
                cal_sum = cal_sum + hn_w * tau * sp_val;
            }
        }
        if (!cm_mb_is_fin(cal_sum)) return -4;
        cm_mb_write_be_f64(slab + CM_MB_SLAB_HDR + 64u, cal_sum);
        return 0;
    }

    /* 5. InfoNCE + smooth hard-negative contrast loss & d_emb. */
    memset(d_emb, 0, S * 64u * sizeof(double));
    memset(grad_d, 0, n_params * sizeof(double));
    double loss = cm_mb_loss_and_grad(out_emb, B, tau, hn_w, margin, d_emb);
    if (!cm_mb_is_fin(loss)) return -4;

    /* 6. Optional FNV-1a skip backward (d_emb -> grad_alpha & d_v_neural in-place). */
    if (use_skip) {
        double *g_alpha = grad_d + CM_MB_OFF_ALPHA;
        for (size_t s = 0; s < S; s++) {
            double *de = d_emb + s * 64u;
            const double *oe = out_emb + s * 64u;
            const double *vn = v_neural + s * 64u;
            double nu = norm_u[s];
            double dot_ue = cm_mb_dot64(de, oe);
            for (size_t d = 0; d < 64u; d++) {
                double du = (de[d] - dot_ue * oe[d]) / nu;
                g_alpha[d] = g_alpha[d] + du * vn[d];
                de[d] = du * alpha[d];
            }
        }
    }

    /* 7. L2 norm + Attention pooling backward -> d_r2 & grad[apool]. */
    double *g_apw = grad_d + CM_MB_OFF_APOOL;
    for (size_t s = 0; s < S; s++) {
        size_t tb = seq_tok_off[s];
        size_t nt = seq_nt[s];
        const double *dv = d_emb + s * 64u;
        const double *vn = v_neural + s * 64u;
        const double *pp = pool_p + s * 12u;
        double nr = norm_r[s];
        double dot_r = cm_mb_dot64(dv, vn);
        double d_raw[64];
        for (size_t d = 0; d < 64u; d++) {
            d_raw[d] = (dv[d] - dot_r * vn[d]) / nr;
        }
        double d_p[12];
        double sdp = 0.0;
        for (size_t t = 0; t < nt; t++) {
            const double *r2t = res2 + (tb + t) * 64u;
            double *dr2t = d_r2 + (tb + t) * 64u;
            double sp = 0.0;
            for (size_t d = 0; d < 64u; d++) {
                dr2t[d] = pp[t] * d_raw[d];
                sp = sp + d_raw[d] * r2t[d];
            }
            d_p[t] = sp;
            sdp = sdp + pp[t] * sp;
        }
        for (size_t t = 0; t < nt; t++) {
            double dl = pp[t] * (d_p[t] - sdp);
            const double *r2t = res2 + (tb + t) * 64u;
            double *dr2t = d_r2 + (tb + t) * 64u;
            cm_mb_v4d vdl = cm_mb_v4_set1(dl);
            for (size_t d = 0; d < 64u; d += 4u) {
                cm_mb_v4_storeu(g_apw + d, cm_mb_v4_muladd(cm_mb_v4_loadu(g_apw + d), vdl, cm_mb_v4_loadu(r2t + d)));
                cm_mb_v4_storeu(dr2t + d,  cm_mb_v4_muladd(cm_mb_v4_loadu(dr2t + d),  vdl, cm_mb_v4_loadu(apw + d)));
            }
        }
    }

    /* 8. FFN2 + GELU + FFN1 backward (batched over all T tokens). */
    double *g_fb2 = grad_d + CM_MB_OFF_FB2;
    for (size_t t = 0; t < T; t++) {
        const double *dr = d_r2 + t * 64u;
        for (size_t r = 0; r < 64u; r += 4u) {
            cm_mb_v4_storeu(g_fb2 + r, cm_mb_v4_add(cm_mb_v4_loadu(g_fb2 + r), cm_mb_v4_loadu(dr + r)));
        }
    }
    cm_mb_gemm_tn_add(d_r2, ffn_hid, grad_d + CM_MB_OFF_FW2, T, 64u, 32u);
    cm_mb_gemm_nn_b(d_r2, th_d + CM_MB_OFF_FW2, NULL, dh_buf, T, 32u, 64u);

    for (size_t i = 0; i < T * 32u; i++) {
        dh_buf[i] = dh_buf[i] * cm_mb_gelu_grad(ffn_pre[i]);
    }
    double *g_fb1 = grad_d + CM_MB_OFF_FB1;
    for (size_t t = 0; t < T; t++) {
        const double *dg = dh_buf + t * 32u;
        for (size_t r = 0; r < 32u; r += 4u) {
            cm_mb_v4_storeu(g_fb1 + r, cm_mb_v4_add(cm_mb_v4_loadu(g_fb1 + r), cm_mb_v4_loadu(dg + r)));
        }
    }
    cm_mb_gemm_tn_add(dh_buf, ln2_out, grad_d + CM_MB_OFF_FW1, T, 32u, 64u);
    cm_mb_gemm_nn_b(dh_buf, th_d + CM_MB_OFF_FW1, NULL, d_ln2, T, 64u, 32u);

    /* 9. LN2 backward -> adds d_r1_ln into d_r2 (now d_r1). */
    cm_mb_ln_bwd_add(d_ln2, res1, ln2_inv, th_d + CM_MB_OFF_LN2G,
                     grad_d + CM_MB_OFF_LN2G, grad_d + CM_MB_OFF_LN2B, d_r2, T);

    /* 10. Wo backward + residual copy (reuse dead res1 as d_tok, dead res2 as d_attn). */
    double *d_tok  = res1;
    double *d_attn = res2;
    memcpy(d_tok, d_r2, T * 64u * sizeof(double));
    cm_mb_gemm_tn_add(d_r2, attn_out, grad_d + CM_MB_OFF_WO, T, 64u, 64u);
    cm_mb_gemm_nn_b(d_r2, th_d + CM_MB_OFF_WO, NULL, d_attn, T, 64u, 64u);

    /* 11. 4-head MHSA backward (reuse dead attn_out->dQ, d_r2->dK, ln2_out->dV). */
    double *dQ = attn_out;
    double *dK = d_r2;
    double *dV = ln2_out;
    memset(dQ, 0, T * 64u * sizeof(double));
    memset(dK, 0, T * 64u * sizeof(double));
    memset(dV, 0, T * 64u * sizeof(double));
    for (size_t s = 0; s < S; s++) {
        cm_mb_mhsa_bwd_seq(q_buf, k_buf, v_buf, attn_p + s * 576u, d_attn, dQ, dK, dV, seq_tok_off[s], seq_nt[s]);
    }

    /* 12. Q, K, V projections backward (reuse dead q_buf as d_ln1). */
    cm_mb_gemm_tn_add(dQ, ln1_out, grad_d + CM_MB_OFF_WQ, T, 64u, 64u);
    cm_mb_gemm_tn_add(dK, ln1_out, grad_d + CM_MB_OFF_WK, T, 64u, 64u);
    cm_mb_gemm_tn_add(dV, ln1_out, grad_d + CM_MB_OFF_WV, T, 64u, 64u);
    double *d_ln1 = q_buf;
    cm_mb_qkv_bwd_x(dQ, dK, dV, th_d + CM_MB_OFF_WQ, th_d + CM_MB_OFF_WK, th_d + CM_MB_OFF_WV, d_ln1, T);

    /* 13. LN1 backward -> adds d_t2 into d_tok. */
    cm_mb_ln_bwd_add(d_ln1, tok_emb, ln1_inv, th_d + CM_MB_OFF_LN1G,
                     grad_d + CM_MB_OFF_LN1G, grad_d + CM_MB_OFF_LN1B, d_tok, T);

    /* 14. Char-CNN backward (per-sequence k=3,4,5 order for 0-ULP char_emb parity). */
    for (size_t s = 0; s < S; s++) {
        const uint8_t *slot = slab + CM_MB_SLAB_TOKS + s * CM_MB_TOK_SLOT_BYTES;
        cm_mb_cnn_bwd_k_seq(th_d, slot, seq_tok_off[s], seq_nt[s], argmax_p, cnn_pre, d_tok, 3u, grad_d);
        cm_mb_cnn_bwd_k_seq(th_d, slot, seq_tok_off[s], seq_nt[s], argmax_p, cnn_pre, d_tok, 4u, grad_d);
        cm_mb_cnn_bwd_k_seq(th_d, slot, seq_tok_off[s], seq_nt[s], argmax_p, cnn_pre, d_tok, 5u, grad_d);
    }

    for (size_t i = 0; i < n_params; i++) {
        if (!cm_mb_is_fin(grad_d[i])) return -4;
    }

    cm_mb_write_be_f64(slab + CM_MB_SLAB_HDR + 64u, loss);
    cm_mb_pack_f64(grad_d, slab + CM_MB_SLAB_GRAD, n_params);

    /* 15. Optional fused in-slab AdamW update (0 Caiman Vec copies per step!). */
    if (do_adamw) {
        double lr   = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 24u);
        double wd   = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 32u);
        double clip = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 40u);
        double bc1  = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 48u);
        double bc2  = cm_mb_read_be_f64(slab + CM_MB_SLAB_HDR + 56u);
        if (!cm_mb_is_fin(lr) || !cm_mb_is_fin(wd) || !cm_mb_is_fin(clip) || !cm_mb_is_fin(bc1) || !cm_mb_is_fin(bc2)) {
            return -4;
        }
        if (lr < 0.0 || wd < 0.0 || clip < 0.0 || bc1 <= 0.0 || bc2 <= 0.0) return -1;
        double decay = 1.0 - lr * wd;
        if (!cm_mb_is_fin(decay)) return -4;

        uint8_t *th_be = slab + CM_MB_SLAB_THETA;
        const uint8_t *g_be = slab + CM_MB_SLAB_GRAD;
        uint8_t *m_be  = slab + CM_MB_SLAB_M;
        uint8_t *v_be  = slab + CM_MB_SLAB_V;
        int64_t vrc = cm_mb_adamw_validate_vecs(th_be, g_be, m_be, v_be, n_params);
        if (vrc != 0) return vrc;

        double gn2 = cm_mb_gn2_4lane_native(grad_d, n_params);
        if (!cm_mb_is_fin(gn2)) return -4;
        double gn = sqrt(gn2);
        double sc = (gn > clip && clip > 0.0) ? (clip / gn) : 1.0;
        if (!cm_mb_adamw_can_commit(th_be, g_be, m_be, v_be, n_params, lr, decay, sc, bc1, bc2)) {
            return -4;
        }

        double mbuf[256], vbuf[256];
        size_t pos = 0;
        while (pos < n_params) {
            size_t chunk = (n_params - pos >= 256u) ? 256u : (n_params - pos);
            cm_mb_unpack_f64(m_be + pos * 8u, mbuf, chunk);
            cm_mb_unpack_f64(v_be + pos * 8u, vbuf, chunk);
            cm_mb_adamw_update_tile(th_d + pos, grad_d + pos, mbuf, vbuf, chunk, lr, decay, sc, bc1, bc2);
            cm_mb_pack_f64(th_d + pos, th_be + pos * 8u, chunk);
            cm_mb_pack_f64(mbuf, m_be + pos * 8u, chunk);
            cm_mb_pack_f64(vbuf, v_be + pos * 8u, chunk);
            pos += chunk;
        }
    }
    return 0;
}
