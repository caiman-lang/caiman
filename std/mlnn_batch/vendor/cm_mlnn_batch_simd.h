/* std/mlnn_batch/vendor/cm_mlnn_batch_simd.h (B-2489): Exact C11 prototypes for std/mlnn_batch [foreign.MlnnBatchSimd]. */
#ifndef CM_MLNN_BATCH_SIMD_H
#define CM_MLNN_BATCH_SIMD_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

int64_t cm_mb_gemm_f64_simd(
    uint8_t *slab, size_t slab_len,
    int64_t a_off, int64_t b_off, int64_t c_off,
    int64_t m, int64_t n_k_packed
);

int64_t cm_mb_tokenize_into_slab(
    const char *s, size_t s_len,
    uint8_t *slab, size_t slab_len,
    int64_t slot_off
);

int64_t cm_mb_adamw_step_slab(
    uint8_t *slab, size_t slab_len,
    int64_t n, int64_t data_off, int64_t hp_off
);

int64_t cm_mb_batch_step_slab(
    uint8_t *slab, size_t slab_len,
    int64_t batch_size, int64_t mode_flags
);

#ifdef __cplusplus
}
#endif

#endif /* CM_MLNN_BATCH_SIMD_H */
