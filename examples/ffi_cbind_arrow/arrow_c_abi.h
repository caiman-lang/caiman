/* Apache Arrow C Data Interface ABI header + zero-copy float64/int64 column helpers (Stage F4 reference). */
#ifndef CAIMAN_ARROW_C_ABI_H
#define CAIMAN_ARROW_C_ABI_H

#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifndef ARROW_C_DATA_INTERFACE
#define ARROW_C_DATA_INTERFACE

#define ARROW_FLAG_DICTIONARY_ORDERED 1
#define ARROW_FLAG_NULLABLE 2
#define ARROW_FLAG_MAP_KEYS_SORTED 4

struct ArrowSchema {
    const char* format;
    const char* name;
    const char* metadata;
    int64_t flags;
    int64_t n_children;
    struct ArrowSchema** children;
    struct ArrowSchema* dictionary;
    void (*release)(struct ArrowSchema*);
    void* private_data;
};

struct ArrowArray {
    int64_t length;
    int64_t null_count;
    int64_t offset;
    int64_t n_buffers;
    int64_t n_children;
    const void** buffers;
    struct ArrowArray** children;
    struct ArrowArray* dictionary;
    void (*release)(struct ArrowArray*);
    void* private_data;
};

#endif /* ARROW_C_DATA_INTERFACE */

static int64_t cm_arrow_live_counter = 0;
static int64_t cm_arrow_released_counter = 0;

static void cm_arrow_schema_release_cb(struct ArrowSchema* s) {
    if (!s || !s->release) return;
    s->release = NULL;
    free((void*)s->name);
    s->name = NULL;
    cm_arrow_live_counter--;
    cm_arrow_released_counter++;
}

static inline void cm_arrow_schema_close(struct ArrowSchema* s) {
    if (!s) return;
    if (s->release) {
        s->release(s);
    }
    free(s);
}

static void cm_arrow_array_release_cb(struct ArrowArray* a) {
    if (!a || !a->release) return;
    a->release = NULL;
    if (a->buffers) {
        if (a->n_buffers >= 2 && a->buffers[1]) {
            free((void*)a->buffers[1]);
        }
        free((void*)a->buffers);
        a->buffers = NULL;
    }
    cm_arrow_live_counter--;
    cm_arrow_released_counter++;
}

static inline void cm_arrow_array_close(struct ArrowArray* a) {
    if (!a) return;
    if (a->release) {
        a->release(a);
    }
    free(a);
}

static inline struct ArrowSchema* cm_arrow_schema_new(const char* fmt, const char* name, size_t name_len) {
    if (!fmt) return NULL;
    struct ArrowSchema* s = (struct ArrowSchema*)calloc(1, sizeof(struct ArrowSchema));
    if (!s) return NULL;
    char* nm = NULL;
    if (name && name_len > 0 && name_len < SIZE_MAX) {
        nm = (char*)malloc(name_len + 1);
        if (!nm) {
            free(s);
            return NULL;
        }
        memcpy(nm, name, name_len);
        nm[name_len] = '\0';
    }
    s->format = fmt;
    s->name = nm;
    s->flags = ARROW_FLAG_NULLABLE;
    s->release = cm_arrow_schema_release_cb;
    cm_arrow_live_counter++;
    return s;
}

static inline struct ArrowSchema* cm_arrow_schema_new_f64(const char* name, size_t name_len) {
    return cm_arrow_schema_new("g", name, name_len);
}

static inline struct ArrowSchema* cm_arrow_schema_new_i64(const char* name, size_t name_len) {
    return cm_arrow_schema_new("l", name, name_len);
}

static inline const char* cm_arrow_schema_format(struct ArrowSchema* s) {
    return s ? s->format : NULL;
}

static inline struct ArrowArray* cm_arrow_array_export_raw(const uint8_t* src, size_t src_bytes, int64_t n_elems, size_t elem_size) {
    if (n_elems < 0) return NULL;
    if ((uint64_t)n_elems > (uint64_t)(SIZE_MAX / elem_size)) return NULL;
    size_t need = (size_t)n_elems * elem_size;
    if (need > 0 && (!src || src_bytes < need)) return NULL;

    struct ArrowArray* a = (struct ArrowArray*)calloc(1, sizeof(struct ArrowArray));
    if (!a) return NULL;
    const void** bufs = (const void**)calloc(2, sizeof(const void*));
    if (!bufs) {
        free(a);
        return NULL;
    }
    uint8_t* data = NULL;
    if (need > 0) {
        data = (uint8_t*)malloc(need);
        if (!data) {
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
    a->n_children = 0;
    a->buffers = bufs;
    a->release = cm_arrow_array_release_cb;
    cm_arrow_live_counter++;
    return a;
}

static inline struct ArrowArray* cm_arrow_array_export_f64(const uint8_t* src, size_t src_bytes, int64_t n_elems) {
    return cm_arrow_array_export_raw(src, src_bytes, n_elems, sizeof(double));
}

static inline struct ArrowArray* cm_arrow_array_export_i64(const uint8_t* src, size_t src_bytes, int64_t n_elems) {
    return cm_arrow_array_export_raw(src, src_bytes, n_elems, sizeof(int64_t));
}

static inline int64_t cm_arrow_array_length(struct ArrowArray* a) {
    return a ? a->length : -1;
}

static inline int64_t cm_arrow_array_import_f64(struct ArrowArray* a, uint8_t* dst, size_t dst_bytes) {
    if (!a || a->length < 0 || a->n_buffers < 2) return -1;
    if (a->length == 0) return 0;
    if (!a->buffers || !a->buffers[1] || !dst) return -1;
    size_t need = (size_t)a->length * sizeof(double);
    if (dst_bytes < need) return -1;
    memcpy(dst, a->buffers[1], need);
    return a->length;
}

static inline int64_t cm_arrow_array_import_i64(struct ArrowArray* a, uint8_t* dst, size_t dst_bytes) {
    if (!a || a->length < 0 || a->n_buffers < 2) return -1;
    if (a->length == 0) return 0;
    if (!a->buffers || !a->buffers[1] || !dst) return -1;
    size_t need = (size_t)a->length * sizeof(int64_t);
    if (dst_bytes < need) return -1;
    memcpy(dst, a->buffers[1], need);
    return a->length;
}

static inline double cm_arrow_array_sum_f64(struct ArrowArray* a) {
    if (!a || a->length <= 0 || a->n_buffers < 2 || !a->buffers || !a->buffers[1]) return 0.0;
    const uint8_t* p = (const uint8_t*)a->buffers[1];
    double acc = 0.0;
    for (int64_t i = 0; i < a->length; i++) {
        double v = 0.0;
        memcpy(&v, p + (size_t)(i + a->offset) * sizeof(double), sizeof(double));
        acc += v;
    }
    return acc;
}

static inline int64_t cm_arrow_array_sum_i64(struct ArrowArray* a) {
    if (!a || a->length <= 0 || a->n_buffers < 2 || !a->buffers || !a->buffers[1]) return 0;
    const uint8_t* p = (const uint8_t*)a->buffers[1];
    int64_t acc = 0;
    for (int64_t i = 0; i < a->length; i++) {
        int64_t v = 0;
        memcpy(&v, p + (size_t)(i + a->offset) * sizeof(int64_t), sizeof(int64_t));
        acc += v;
    }
    return acc;
}

static inline int32_t cm_arrow_f64_set(uint8_t* buf, size_t n_bytes, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n_bytes / sizeof(double)) return -1;
    memcpy(buf + (size_t)idx * sizeof(double), &val, sizeof(double));
    return 0;
}

static inline double cm_arrow_f64_get(const uint8_t* buf, size_t n_bytes, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n_bytes / sizeof(double)) return 0.0;
    double val = 0.0;
    memcpy(&val, buf + (size_t)idx * sizeof(double), sizeof(double));
    return val;
}

static inline int32_t cm_arrow_i64_set(uint8_t* buf, size_t n_bytes, int64_t idx, int64_t val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n_bytes / sizeof(int64_t)) return -1;
    memcpy(buf + (size_t)idx * sizeof(int64_t), &val, sizeof(int64_t));
    return 0;
}

static inline int64_t cm_arrow_i64_get(const uint8_t* buf, size_t n_bytes, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n_bytes / sizeof(int64_t)) return 0;
    int64_t val = 0;
    memcpy(&val, buf + (size_t)idx * sizeof(int64_t), sizeof(int64_t));
    return val;
}

static inline int64_t cm_arrow_live_count(void) {
    return cm_arrow_live_counter;
}

static inline int64_t cm_arrow_released_count(void) {
    return cm_arrow_released_counter;
}

#endif /* CAIMAN_ARROW_C_ABI_H */
