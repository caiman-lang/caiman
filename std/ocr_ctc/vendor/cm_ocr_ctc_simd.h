#ifndef CM_OCR_CTC_SIMD_H
#define CM_OCR_CTC_SIMD_H
#include <stdint.h>
#include <stddef.h>

int64_t cm_ocr_conv(uint8_t *buf, size_t len, int64_t w, int64_t h, int64_t filters);
#endif
