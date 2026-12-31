/* std/mlnn/cm_mlnn_simd.h (B-2440 / AUD-ML07): Exact C11 prototypes for std/mlnn [foreign.MlnnSimd]. */
#ifndef CM_MLNN_SIMD_H
#define CM_MLNN_SIMD_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

int64_t cm_mlnn_matvec_i16_simd(
    const uint8_t *w_be, size_t w_len,
    const uint8_t *x_be, size_t x_len,
    int64_t rows, int64_t cols,
    uint8_t *out_be, size_t out_len
);

int64_t cm_mlnn_matvec_i16_simd_off(
    uint8_t *buf, size_t buf_len,
    int64_t w_off, int64_t x_off, int64_t out_off,
    int64_t rows, int64_t cols
);

#ifdef __cplusplus
}
#endif

#endif /* CM_MLNN_SIMD_H */
