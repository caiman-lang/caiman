/* Self-contained C11 ABI & caiman bind probe header for std/tensor/arrow.cbind.toml. */
#ifndef CAIMAN_VENDOR_CM_ARROW_ABI_H
#define CAIMAN_VENDOR_CM_ARROW_ABI_H

#include "arrow_c_abi.h"
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static inline __attribute__((unused)) void cm_bind_arrow_schema_rel(struct ArrowSchema* s) {
    if (!s || !s->release) return;
    s->release = NULL;
    free((void*)s->name);
    s->name = NULL;
}

static inline __attribute__((unused)) void cm_bind_arrow_schema_close(struct ArrowSchema* s) {
    if (!s) return;
    if (s->release) s->release(s);
    free(s);
}

static inline __attribute__((unused)) struct ArrowSchema* cm_bind_arrow_schema_new_f32(const char* name, size_t n) {
    struct ArrowSchema* s = (struct ArrowSchema*)calloc(1u, sizeof(struct ArrowSchema));
    if (!s) return NULL;
    char* cp = NULL;
    if (name && n > 0u && n < SIZE_MAX) {
        cp = (char*)malloc(n + 1u);
        if (!cp) {
            free(s);
            return NULL;
        }
        memcpy(cp, name, n);
        cp[n] = '\0';
    }
    s->format = "f";
    s->name = cp;
    s->flags = ARROW_FLAG_NULLABLE;
    s->release = cm_bind_arrow_schema_rel;
    return s;
}

static inline __attribute__((unused)) const char* cm_bind_arrow_schema_fmt(struct ArrowSchema* s) {
    return (s && s->release) ? s->format : NULL;
}

static inline __attribute__((unused)) void cm_bind_arrow_arr_rel(struct ArrowArray* a) {
    if (!a || !a->release) return;
    a->release = NULL;
    if (a->buffers) {
        if (a->n_buffers >= 2 && a->buffers[1]) {
            free((void*)a->buffers[1]);
        }
        free((void*)a->buffers);
        a->buffers = NULL;
    }
}

static inline __attribute__((unused)) void cm_bind_arrow_array_close(struct ArrowArray* a) {
    if (!a) return;
    if (a->release) a->release(a);
    free(a);
}

static inline __attribute__((unused)) struct ArrowArray* cm_bind_arrow_array_new_f32(const uint8_t* src, size_t src_n, int64_t n_elems) {
    if (n_elems < 0 || n_elems > 4096) return NULL;
    size_t need = (size_t)n_elems * sizeof(float);
    if (need > 0u && (!src || src_n < need)) return NULL;
    struct ArrowArray* a = (struct ArrowArray*)calloc(1u, sizeof(struct ArrowArray));
    if (!a) return NULL;
    const void** bufs = (const void**)calloc(2u, sizeof(const void*));
    if (!bufs) {
        free(a);
        return NULL;
    }
    void* data = NULL;
    if (need > 0u) {
        if (posix_memalign(&data, 64u, need) != 0 || !data) {
            free((void*)bufs);
            free(a);
            return NULL;
        }
        memcpy(data, src, need);
    }
    bufs[0] = NULL;
    bufs[1] = data;
    a->length = n_elems;
    a->null_count = 0;
    a->offset = 0;
    a->n_buffers = 2;
    a->buffers = bufs;
    a->release = cm_bind_arrow_arr_rel;
    return a;
}

static inline __attribute__((unused)) int64_t cm_bind_arrow_array_len(struct ArrowArray* a) {
    return (a && a->release) ? a->length : -1;
}

static inline __attribute__((unused)) void cm_bind_arrow_dev_close(struct ArrowDeviceArray* da) {
    if (!da) return;
    if (da->array.release) da->array.release(&da->array);
    free(da);
}

static inline __attribute__((unused)) struct ArrowDeviceArray* cm_bind_arrow_dev_new_cpu(int64_t n_elems) {
    if (n_elems < 0 || n_elems > 4096) return NULL;
    struct ArrowDeviceArray* da = (struct ArrowDeviceArray*)calloc(1u, sizeof(struct ArrowDeviceArray));
    if (!da) return NULL;
    const void** bufs = (const void**)calloc(2u, sizeof(const void*));
    if (!bufs) {
        free(da);
        return NULL;
    }
    size_t need = (size_t)n_elems * sizeof(float);
    void* data = NULL;
    if (need > 0u) {
        if (posix_memalign(&data, 64u, need) != 0 || !data) {
            free((void*)bufs);
            free(da);
            return NULL;
        }
        memset(data, 0, need);
    }
    bufs[0] = NULL;
    bufs[1] = data;
    da->array.length = n_elems;
    da->array.null_count = 0;
    da->array.offset = 0;
    da->array.n_buffers = 2;
    da->array.buffers = bufs;
    da->array.release = cm_bind_arrow_arr_rel;
    da->device_id = 0;
    da->device_type = ARROW_DEVICE_CPU;
    da->sync_event = NULL;
    return da;
}

static inline __attribute__((unused)) int32_t cm_bind_arrow_dev_type(struct ArrowDeviceArray* da) {
    return (da && da->array.release) ? da->device_type : -1;
}

static inline __attribute__((unused)) void cm_bind_arrow_stream_rel(struct ArrowDeviceArrayStream* st) {
    if (!st || !st->release) return;
    st->release = NULL;
}

static inline __attribute__((unused)) void cm_bind_arrow_stream_close(struct ArrowDeviceArrayStream* st) {
    if (!st) return;
    if (st->release) st->release(st);
    free(st);
}

static inline __attribute__((unused)) struct ArrowDeviceArrayStream* cm_bind_arrow_stream_empty(void) {
    struct ArrowDeviceArrayStream* st = (struct ArrowDeviceArrayStream*)calloc(1u, sizeof(struct ArrowDeviceArrayStream));
    if (!st) return NULL;
    st->device_type = ARROW_DEVICE_CPU;
    st->release = cm_bind_arrow_stream_rel;
    return st;
}

static inline __attribute__((unused)) int32_t cm_bind_arrow_stream_dev_type(struct ArrowDeviceArrayStream* st) {
    return (st && st->release) ? st->device_type : -1;
}

#endif /* CAIMAN_VENDOR_CM_ARROW_ABI_H */
