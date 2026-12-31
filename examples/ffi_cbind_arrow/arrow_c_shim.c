#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include "vendor/arrow_c_abi.h"
#include <stdlib.h>
#include <string.h>


/* ABI layout verification against target C header */
_Static_assert(sizeof(struct ArrowSchema) > 0, "ABI type `ArrowSchema` must be complete");
_Static_assert(sizeof(struct ArrowSchema) == 72, "ABI size mismatch for `ArrowSchema`");
_Static_assert(_Alignof(struct ArrowSchema) == 8, "ABI alignment mismatch for `ArrowSchema`");
_Static_assert(offsetof(struct ArrowSchema, format) == 0, "ABI offset mismatch for `ArrowSchema.format`");
_Static_assert(offsetof(struct ArrowSchema, name) == 8, "ABI offset mismatch for `ArrowSchema.name`");
_Static_assert(offsetof(struct ArrowSchema, metadata) == 16, "ABI offset mismatch for `ArrowSchema.metadata`");
_Static_assert(offsetof(struct ArrowSchema, flags) == 24, "ABI offset mismatch for `ArrowSchema.flags`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowSchema.flags` (expected signed)");
_Static_assert(offsetof(struct ArrowSchema, n_children) == 32, "ABI offset mismatch for `ArrowSchema.n_children`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowSchema.n_children` (expected signed)");
_Static_assert(offsetof(struct ArrowSchema, children) == 40, "ABI offset mismatch for `ArrowSchema.children`");
_Static_assert(offsetof(struct ArrowSchema, dictionary) == 48, "ABI offset mismatch for `ArrowSchema.dictionary`");
_Static_assert(offsetof(struct ArrowSchema, release) == 56, "ABI offset mismatch for `ArrowSchema.release`");
_Static_assert(offsetof(struct ArrowSchema, private_data) == 64, "ABI offset mismatch for `ArrowSchema.private_data`");
_Static_assert(sizeof(struct ArrowArray) > 0, "ABI type `ArrowArray` must be complete");
_Static_assert(sizeof(struct ArrowArray) == 80, "ABI size mismatch for `ArrowArray`");
_Static_assert(_Alignof(struct ArrowArray) == 8, "ABI alignment mismatch for `ArrowArray`");
_Static_assert(offsetof(struct ArrowArray, length) == 0, "ABI offset mismatch for `ArrowArray.length`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowArray.length` (expected signed)");
_Static_assert(offsetof(struct ArrowArray, null_count) == 8, "ABI offset mismatch for `ArrowArray.null_count`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowArray.null_count` (expected signed)");
_Static_assert(offsetof(struct ArrowArray, offset) == 16, "ABI offset mismatch for `ArrowArray.offset`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowArray.offset` (expected signed)");
_Static_assert(offsetof(struct ArrowArray, n_buffers) == 24, "ABI offset mismatch for `ArrowArray.n_buffers`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowArray.n_buffers` (expected signed)");
_Static_assert(offsetof(struct ArrowArray, n_children) == 32, "ABI offset mismatch for `ArrowArray.n_children`");
_Static_assert(((int64_t)-1) < 0, "ABI signedness mismatch for `ArrowArray.n_children` (expected signed)");
_Static_assert(offsetof(struct ArrowArray, buffers) == 40, "ABI offset mismatch for `ArrowArray.buffers`");
_Static_assert(offsetof(struct ArrowArray, children) == 48, "ABI offset mismatch for `ArrowArray.children`");
_Static_assert(offsetof(struct ArrowArray, dictionary) == 56, "ABI offset mismatch for `ArrowArray.dictionary`");
_Static_assert(offsetof(struct ArrowArray, release) == 64, "ABI offset mismatch for `ArrowArray.release`");
_Static_assert(offsetof(struct ArrowArray, private_data) == 72, "ABI offset mismatch for `ArrowArray.private_data`");

void cm_shim_arrow_c_arrow_schema_close(void* p) {
    if (p) cm_arrow_schema_close(((struct ArrowSchema*)p));
}

void cm_shim_arrow_c_arrow_array_close(void* p) {
    if (p) cm_arrow_array_close(((struct ArrowArray*)p));
}

void* cm_shim_arrow_c_arrow_schema_new_f64(const char* name, size_t name_n) {
    void* r_ = (void*)(cm_arrow_schema_new_f64((name ? name : ""), name_n));
    return r_;
}

void* cm_shim_arrow_c_arrow_schema_new_i64(const char* name, size_t name_n) {
    void* r_ = (void*)(cm_arrow_schema_new_i64((name ? name : ""), name_n));
    return r_;
}

const char* cm_shim_arrow_c_arrow_schema_format(void* s) {
    const char* r_ = cm_arrow_schema_format((struct ArrowSchema*)s);
    return r_;
}

void* cm_shim_arrow_c_arrow_array_export_f64(const uint8_t* src, size_t src_n, int64_t n_elems) {
    void* r_ = (void*)(cm_arrow_array_export_f64((const uint8_t*)(src_n > 0 ? src : NULL), src_n, n_elems));
    return r_;
}

void* cm_shim_arrow_c_arrow_array_export_i64(const uint8_t* src, size_t src_n, int64_t n_elems) {
    void* r_ = (void*)(cm_arrow_array_export_i64((const uint8_t*)(src_n > 0 ? src : NULL), src_n, n_elems));
    return r_;
}

int64_t cm_shim_arrow_c_arrow_array_length(void* arr) {
    int64_t r_ = cm_arrow_array_length((struct ArrowArray*)arr);
    return r_;
}

int64_t cm_shim_arrow_c_arrow_array_import_f64(void* arr, uint8_t* dst, size_t dst_n) {
    int64_t r_ = cm_arrow_array_import_f64((struct ArrowArray*)arr, (uint8_t*)(dst_n > 0 ? dst : NULL), dst_n);
    return r_;
}

int64_t cm_shim_arrow_c_arrow_array_import_i64(void* arr, uint8_t* dst, size_t dst_n) {
    int64_t r_ = cm_arrow_array_import_i64((struct ArrowArray*)arr, (uint8_t*)(dst_n > 0 ? dst : NULL), dst_n);
    return r_;
}

double cm_shim_arrow_c_arrow_array_sum_f64(void* arr) {
    double r_ = cm_arrow_array_sum_f64((struct ArrowArray*)arr);
    return r_;
}

int64_t cm_shim_arrow_c_arrow_array_sum_i64(void* arr) {
    int64_t r_ = cm_arrow_array_sum_i64((struct ArrowArray*)arr);
    return r_;
}

int32_t cm_shim_arrow_c_arrow_f64_set(uint8_t* buf, size_t buf_n, int64_t idx, double val) {
    int32_t r_ = cm_arrow_f64_set((uint8_t*)(buf_n > 0 ? buf : NULL), buf_n, idx, val);
    return r_;
}

double cm_shim_arrow_c_arrow_f64_get(const uint8_t* buf, size_t buf_n, int64_t idx) {
    double r_ = cm_arrow_f64_get((const uint8_t*)(buf_n > 0 ? buf : NULL), buf_n, idx);
    return r_;
}

int32_t cm_shim_arrow_c_arrow_i64_set(uint8_t* buf, size_t buf_n, int64_t idx, int64_t val) {
    int32_t r_ = cm_arrow_i64_set((uint8_t*)(buf_n > 0 ? buf : NULL), buf_n, idx, val);
    return r_;
}

int64_t cm_shim_arrow_c_arrow_i64_get(const uint8_t* buf, size_t buf_n, int64_t idx) {
    int64_t r_ = cm_arrow_i64_get((const uint8_t*)(buf_n > 0 ? buf : NULL), buf_n, idx);
    return r_;
}

int64_t cm_shim_arrow_c_arrow_live_count(void) {
    int64_t r_ = cm_arrow_live_count();
    return r_;
}

int64_t cm_shim_arrow_c_arrow_released_count(void) {
    int64_t r_ = cm_arrow_released_count();
    return r_;
}

