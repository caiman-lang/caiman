/* std/embed_int8/cm_embed_simd.c (B-2384): C11 SIMD kernels for int8x64 dot-product,
   batch scoring, and Top-K selection. Compiles directly in the same cc invocation via
   [foreign.EmbedSimd] c_sources without dynamic trampoline overhead.
   - ARM64 NEON: vmull_s8 + vpadalq_s16 + vaddvq_s32
   - x86_64 AVX2: _mm256_cvtepi8_epi16 + _mm256_madd_epi16 + _mm256_add_epi32
   - Portable C11 scalar fallback + explicit scalar reference helpers.
   Zero heap allocation, zero global mutable state, zero UB on empty/short/unaligned inputs. */
#include <stddef.h>
#include <stdint.h>

#if defined(__ARM_NEON) || defined(__aarch64__)
#include <arm_neon.h>
#elif defined(__AVX2__)
#include <immintrin.h>
#endif

#define CM_EMBED_DIM 64u
#define CM_EMBED_DOT_ERR (-2147483648LL)

static inline __attribute__((unused)) int32_t cm_dot64_scalar_unchecked(const uint8_t *a, const uint8_t *b) {
    int32_t acc = 0;
    for (size_t i = 0; i < CM_EMBED_DIM; i++) {
        acc += (int32_t)(int8_t)a[i] * (int32_t)(int8_t)b[i];
    }
    return acc;
}

#if defined(__ARM_NEON) || defined(__aarch64__)
static inline __attribute__((unused)) int32_t cm_dot64_simd_unchecked(const uint8_t *a, const uint8_t *b) {
    const int8_t *sa = (const int8_t *)a;
    const int8_t *sb = (const int8_t *)b;
    int32x4_t acc = vdupq_n_s32(0);
    for (size_t i = 0; i < CM_EMBED_DIM; i += 16u) {
        int8x16_t va = vld1q_s8(sa + i);
        int8x16_t vb = vld1q_s8(sb + i);
        int16x8_t prod_lo = vmull_s8(vget_low_s8(va), vget_low_s8(vb));
        int16x8_t prod_hi = vmull_s8(vget_high_s8(va), vget_high_s8(vb));
        acc = vpadalq_s16(acc, prod_lo);
        acc = vpadalq_s16(acc, prod_hi);
    }
#if defined(__aarch64__) || defined(_M_ARM64)
    return vaddvq_s32(acc);
#else
    int32x2_t pair = vpadd_s32(vget_low_s32(acc), vget_high_s32(acc));
    pair = vpadd_s32(pair, pair);
    return vget_lane_s32(pair, 0);
#endif
}
#elif defined(__AVX2__)
static inline __attribute__((unused)) int32_t cm_dot64_simd_unchecked(const uint8_t *a, const uint8_t *b) {
    __m256i acc = _mm256_setzero_si256();
    for (size_t i = 0; i < CM_EMBED_DIM; i += 16u) {
        __m128i va8 = _mm_loadu_si128((const __m128i *)(a + i));
        __m128i vb8 = _mm_loadu_si128((const __m128i *)(b + i));
        __m256i va16 = _mm256_cvtepi8_epi16(va8);
        __m256i vb16 = _mm256_cvtepi8_epi16(vb8);
        __m256i prod = _mm256_madd_epi16(va16, vb16);
        acc = _mm256_add_epi32(acc, prod);
    }
    __m128i lo = _mm256_castsi256_si128(acc);
    __m128i hi = _mm256_extracti128_si256(acc, 1);
    __m128i sum128 = _mm_add_epi32(lo, hi);
    sum128 = _mm_hadd_epi32(sum128, sum128);
    sum128 = _mm_hadd_epi32(sum128, sum128);
    return _mm_cvtsi128_si32(sum128);
}
#else
static inline __attribute__((unused)) int32_t cm_dot64_simd_unchecked(const uint8_t *a, const uint8_t *b) {
    return cm_dot64_scalar_unchecked(a, b);
}
#endif

int64_t cm_embed_dot64_scalar(const uint8_t *a, size_t an, const uint8_t *b, size_t bn) {
    if (a == NULL || b == NULL || an != CM_EMBED_DIM || bn != CM_EMBED_DIM) {
        return CM_EMBED_DOT_ERR;
    }
    return (int64_t)cm_dot64_scalar_unchecked(a, b);
}

int64_t cm_embed_dot64_simd(const uint8_t *a, size_t an, const uint8_t *b, size_t bn) {
    if (a == NULL || b == NULL || an != CM_EMBED_DIM || bn != CM_EMBED_DIM) {
        return CM_EMBED_DOT_ERR;
    }
    return (int64_t)cm_dot64_simd_unchecked(a, b);
}

static inline __attribute__((unused)) void cm_write_be32(uint8_t *p, int32_t v) {
    uint32_t u = (uint32_t)v;
    p[0] = (uint8_t)((u >> 24) & 0xFFu);
    p[1] = (uint8_t)((u >> 16) & 0xFFu);
    p[2] = (uint8_t)((u >> 8) & 0xFFu);
    p[3] = (uint8_t)(u & 0xFFu);
}

static inline __attribute__((unused)) int32_t cm_read_be32(const uint8_t *p) {
    uint32_t u = ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
                 ((uint32_t)p[2] << 8) | (uint32_t)p[3];
    return (int32_t)u;
}

static inline __attribute__((unused)) void cm_write_be64(uint8_t *p, int64_t v) {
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

static inline __attribute__((unused)) int64_t cm_read_be64(const uint8_t *p) {
    uint64_t u = ((uint64_t)p[0] << 56) | ((uint64_t)p[1] << 48) |
                 ((uint64_t)p[2] << 40) | ((uint64_t)p[3] << 32) |
                 ((uint64_t)p[4] << 24) | ((uint64_t)p[5] << 16) |
                 ((uint64_t)p[6] << 8) | (uint64_t)p[7];
    return (int64_t)u;
}

static inline __attribute__((unused)) int cm_better(int32_t sa, int64_t ia, int32_t sb, int64_t ib) {
    return (sa > sb) || (sa == sb && ia < ib);
}

static inline __attribute__((unused)) void cm_heap_set(uint8_t *out_idx, uint8_t *out_scores, size_t slot, int64_t idx, int32_t score) {
    cm_write_be64(out_idx + slot * 8u, idx);
    cm_write_be32(out_scores + slot * 4u, score);
}

static inline __attribute__((unused)) void cm_heap_swap(uint8_t *out_idx, uint8_t *out_scores, size_t a, size_t b) {
    int64_t ia = cm_read_be64(out_idx + a * 8u);
    int32_t sa = cm_read_be32(out_scores + a * 4u);
    int64_t ib = cm_read_be64(out_idx + b * 8u);
    int32_t sb = cm_read_be32(out_scores + b * 4u);
    cm_heap_set(out_idx, out_scores, a, ib, sb);
    cm_heap_set(out_idx, out_scores, b, ia, sa);
}

static void cm_heap_sift_up(uint8_t *out_idx, uint8_t *out_scores, size_t pos) {
    while (pos > 0u) {
        size_t parent = (pos - 1u) / 2u;
        int64_t ip = cm_read_be64(out_idx + parent * 8u);
        int32_t sp = cm_read_be32(out_scores + parent * 4u);
        int64_t ic = cm_read_be64(out_idx + pos * 8u);
        int32_t sc = cm_read_be32(out_scores + pos * 4u);
        /* Min-heap by cm_better: worst element stays at root (slot 0). */
        if (cm_better(sp, ip, sc, ic)) {
            cm_heap_set(out_idx, out_scores, parent, ic, sc);
            cm_heap_set(out_idx, out_scores, pos, ip, sp);
            pos = parent;
        } else {
            break;
        }
    }
}

static void cm_heap_sift_down(uint8_t *out_idx, uint8_t *out_scores, size_t n, size_t pos) {
    for (;;) {
        size_t left = pos * 2u + 1u;
        if (left >= n) break;
        size_t worst = pos;
        int64_t iw = cm_read_be64(out_idx + worst * 8u);
        int32_t sw = cm_read_be32(out_scores + worst * 4u);

        int64_t il = cm_read_be64(out_idx + left * 8u);
        int32_t sl = cm_read_be32(out_scores + left * 4u);
        if (cm_better(sw, iw, sl, il)) {
            worst = left;
            iw = il;
            sw = sl;
        }
        size_t right = left + 1u;
        if (right < n) {
            int64_t ir = cm_read_be64(out_idx + right * 8u);
            int32_t sr = cm_read_be32(out_scores + right * 4u);
            if (cm_better(sw, iw, sr, ir)) {
                worst = right;
            }
        }
        if (worst == pos) break;
        cm_heap_swap(out_idx, out_scores, pos, worst);
        pos = worst;
    }
}

static int64_t cm_topk_impl(
    const uint8_t *q, size_t qn,
    const uint8_t *c, size_t cn,
    int64_t n_docs, int64_t k,
    uint8_t *out_idx, size_t out_idx_n,
    uint8_t *out_scores, size_t out_scores_n,
    int use_simd
) {
    if (q == NULL || qn != CM_EMBED_DIM) return -1;
    if (n_docs < 0 || (uint64_t)n_docs > (uint64_t)SIZE_MAX / CM_EMBED_DIM) return -2;
    if (k < 0) return -3;
    size_t need_c = (size_t)n_docs * CM_EMBED_DIM;
    if (n_docs > 0 && c == NULL) return -1;
    if (cn != need_c) return (cn % CM_EMBED_DIM != 0u) ? -1 : -2;

    int64_t eff_k = (k < n_docs) ? k : n_docs;
    if ((uint64_t)eff_k > (uint64_t)SIZE_MAX / 8u) return -4;
    if (out_idx_n < (size_t)eff_k * 8u || out_scores_n < (size_t)eff_k * 4u) return -4;
    if (eff_k > 0 && (out_idx == NULL || out_scores == NULL)) return -4;
    if (eff_k == 0) return 0;

    size_t heap_cap = (size_t)eff_k;
    size_t count = 0u;
    for (int64_t i = 0; i < n_docs; i++) {
        const uint8_t *doc = c + (size_t)i * CM_EMBED_DIM;
        int32_t score = use_simd ? cm_dot64_simd_unchecked(q, doc) : cm_dot64_scalar_unchecked(q, doc);
        if (count < heap_cap) {
            cm_heap_set(out_idx, out_scores, count, i, score);
            cm_heap_sift_up(out_idx, out_scores, count);
            count++;
        } else {
            int64_t root_idx = cm_read_be64(out_idx);
            int32_t root_score = cm_read_be32(out_scores);
            if (cm_better(score, i, root_score, root_idx)) {
                cm_heap_set(out_idx, out_scores, 0u, i, score);
                cm_heap_sift_down(out_idx, out_scores, count, 0u);
            }
        }
    }

    for (size_t heap_sz = count; heap_sz > 1u; heap_sz--) {
        cm_heap_swap(out_idx, out_scores, 0u, heap_sz - 1u);
        cm_heap_sift_down(out_idx, out_scores, heap_sz - 1u, 0u);
    }
    return eff_k;
}

int64_t cm_embed_topk_simd(
    const uint8_t *q, size_t qn,
    const uint8_t *c, size_t cn,
    int64_t n_docs, int64_t k,
    uint8_t *out_idx, size_t out_idx_n,
    uint8_t *out_scores, size_t out_scores_n
) {
    return cm_topk_impl(q, qn, c, cn, n_docs, k, out_idx, out_idx_n, out_scores, out_scores_n, 1);
}

int64_t cm_embed_topk_scalar(
    const uint8_t *q, size_t qn,
    const uint8_t *c, size_t cn,
    int64_t n_docs, int64_t k,
    uint8_t *out_idx, size_t out_idx_n,
    uint8_t *out_scores, size_t out_scores_n
) {
    return cm_topk_impl(q, qn, c, cn, n_docs, k, out_idx, out_idx_n, out_scores, out_scores_n, 0);
}

int64_t cm_embed_batch_scores_simd(
    const uint8_t *q, size_t qn,
    const uint8_t *c, size_t cn,
    int64_t n_docs,
    uint8_t *out_scores, size_t out_scores_n
) {
    if (q == NULL || qn != CM_EMBED_DIM) return -1;
    if (n_docs < 0 || (uint64_t)n_docs > (uint64_t)SIZE_MAX / CM_EMBED_DIM) return -2;
    size_t need_c = (size_t)n_docs * CM_EMBED_DIM;
    if (n_docs > 0 && c == NULL) return -1;
    if (cn != need_c) return (cn % CM_EMBED_DIM != 0u) ? -1 : -2;
    if ((uint64_t)n_docs > (uint64_t)SIZE_MAX / 4u || out_scores_n < (size_t)n_docs * 4u) return -4;
    if (n_docs > 0 && out_scores == NULL) return -4;

    for (int64_t i = 0; i < n_docs; i++) {
        int32_t s = cm_dot64_simd_unchecked(q, c + (size_t)i * CM_EMBED_DIM);
        cm_write_be32(out_scores + (size_t)i * 4u, s);
    }
    return n_docs;
}
