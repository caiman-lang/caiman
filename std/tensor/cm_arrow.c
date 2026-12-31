/* std/tensor/cm_arrow.c: Apache Arrow C Data Interface & C Device Data Interface (Stage F4, B-2438).
 * Enforces single-shot ownership transfer (setting source .release = NULL), 64-byte alignment checks
 * with single-stage host realignment, zero-copy numeric column compute, ArrowDeviceArrayStream pull,
 * and zero-copy ArrowDeviceArray <-> DlTensorHandle bridging over atomic-RC cm_tensor_buf.
 */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include "vendor/arrow_c_abi.h"
#include "vendor/dlpack.h"
#include "vendor/cm_tensor_buf.h"

#include <errno.h>
#include <limits.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* Compile-time Apache Arrow C Data & C Device Data Interface ABI verification (LP64) */
_Static_assert(sizeof(struct ArrowSchema) == 72, "ArrowSchema size must be 72");
_Static_assert(_Alignof(struct ArrowSchema) == 8, "ArrowSchema align must be 8");
_Static_assert(offsetof(struct ArrowSchema, format) == 0, "ArrowSchema.format offset");
_Static_assert(offsetof(struct ArrowSchema, name) == 8, "ArrowSchema.name offset");
_Static_assert(offsetof(struct ArrowSchema, metadata) == 16, "ArrowSchema.metadata offset");
_Static_assert(offsetof(struct ArrowSchema, flags) == 24, "ArrowSchema.flags offset");
_Static_assert(offsetof(struct ArrowSchema, n_children) == 32, "ArrowSchema.n_children offset");
_Static_assert(offsetof(struct ArrowSchema, children) == 40, "ArrowSchema.children offset");
_Static_assert(offsetof(struct ArrowSchema, dictionary) == 48, "ArrowSchema.dictionary offset");
_Static_assert(offsetof(struct ArrowSchema, release) == 56, "ArrowSchema.release offset");
_Static_assert(offsetof(struct ArrowSchema, private_data) == 64, "ArrowSchema.private_data offset");

_Static_assert(sizeof(struct ArrowArray) == 80, "ArrowArray size must be 80");
_Static_assert(_Alignof(struct ArrowArray) == 8, "ArrowArray align must be 8");
_Static_assert(offsetof(struct ArrowArray, length) == 0, "ArrowArray.length offset");
_Static_assert(offsetof(struct ArrowArray, null_count) == 8, "ArrowArray.null_count offset");
_Static_assert(offsetof(struct ArrowArray, offset) == 16, "ArrowArray.offset offset");
_Static_assert(offsetof(struct ArrowArray, n_buffers) == 24, "ArrowArray.n_buffers offset");
_Static_assert(offsetof(struct ArrowArray, n_children) == 32, "ArrowArray.n_children offset");
_Static_assert(offsetof(struct ArrowArray, buffers) == 40, "ArrowArray.buffers offset");
_Static_assert(offsetof(struct ArrowArray, children) == 48, "ArrowArray.children offset");
_Static_assert(offsetof(struct ArrowArray, dictionary) == 56, "ArrowArray.dictionary offset");
_Static_assert(offsetof(struct ArrowArray, release) == 64, "ArrowArray.release offset");
_Static_assert(offsetof(struct ArrowArray, private_data) == 72, "ArrowArray.private_data offset");

_Static_assert(sizeof(struct ArrowDeviceArray) == 128, "ArrowDeviceArray size must be 128 on LP64");
_Static_assert(_Alignof(struct ArrowDeviceArray) == 8, "ArrowDeviceArray align must be 8");
_Static_assert(offsetof(struct ArrowDeviceArray, array) == 0, "ArrowDeviceArray.array offset");
_Static_assert(offsetof(struct ArrowDeviceArray, device_id) == 80, "ArrowDeviceArray.device_id offset");
_Static_assert(offsetof(struct ArrowDeviceArray, device_type) == 88, "ArrowDeviceArray.device_type offset");
_Static_assert(offsetof(struct ArrowDeviceArray, sync_event) == 96, "ArrowDeviceArray.sync_event offset");
_Static_assert(offsetof(struct ArrowDeviceArray, reserved) == 104, "ArrowDeviceArray.reserved offset");

_Static_assert(sizeof(struct ArrowArrayStream) == 40, "ArrowArrayStream size must be 40");
_Static_assert(sizeof(struct ArrowDeviceArrayStream) == 48, "ArrowDeviceArrayStream size must be 48");
_Static_assert(offsetof(struct ArrowDeviceArrayStream, device_type) == 0, "ArrowDeviceArrayStream.device_type offset");
_Static_assert(offsetof(struct ArrowDeviceArrayStream, get_schema) == 8, "ArrowDeviceArrayStream.get_schema offset");
_Static_assert(offsetof(struct ArrowDeviceArrayStream, get_next) == 16, "ArrowDeviceArrayStream.get_next offset");
_Static_assert(offsetof(struct ArrowDeviceArrayStream, get_last_error) == 24, "ArrowDeviceArrayStream.get_last_error offset");
_Static_assert(offsetof(struct ArrowDeviceArrayStream, release) == 32, "ArrowDeviceArrayStream.release offset");
_Static_assert(offsetof(struct ArrowDeviceArrayStream, private_data) == 40, "ArrowDeviceArrayStream.private_data offset");

_Static_assert(ARROW_DEVICE_CPU == kDLCPU, "Arrow CPU device matches DLPack");
_Static_assert(ARROW_DEVICE_CUDA == kDLCUDA, "Arrow CUDA device matches DLPack");
_Static_assert(ARROW_DEVICE_VULKAN == kDLVulkan, "Arrow Vulkan device matches DLPack");
_Static_assert(ARROW_DEVICE_METAL == kDLMetal, "Arrow Metal device matches DLPack");

#define CM_AR_OK 0
#define CM_AR_ERR_RELEASED (-1)
#define CM_AR_ERR_SCHEMA (-2)
#define CM_AR_ERR_ARRAY (-3)
#define CM_AR_ERR_TYPE (-4)
#define CM_AR_ERR_ALIGN (-5)
#define CM_AR_ERR_SMALL (-6)
#define CM_AR_ERR_DEVICE (-7)
#define CM_AR_ERR_STREAM (-8)
#define CM_AR_ERR_OOM (-9)

#define CM_AR_KIND_F32 1
#define CM_AR_KIND_F64 2
#define CM_AR_KIND_I64 3
#define CM_AR_KIND_I32 4
#define CM_AR_KIND_U8 5

static _Atomic int64_t g_ar_live_handles = 0;
static _Atomic int64_t g_ar_release_calls = 0;
static _Atomic int64_t g_ar_staged_align = 0;
static _Thread_local int64_t g_ar_last_status = 0;

typedef struct {
    struct ArrowSchema raw;
} cm_arrow_schema_box;

typedef struct {
    cm_tensor_buf* buf;
    uint8_t* unaligned_backing;
    int32_t elem_kind;
    const void* bufs[2];
} cm_arrow_array_priv;

typedef struct {
    struct ArrowArray raw;
} cm_arrow_array_box;

typedef struct {
    struct ArrowDeviceArray raw;
} cm_arrow_device_box;

typedef struct {
    uint8_t* all_bytes;
    size_t all_len;
    int64_t n_chunks;
    int64_t chunk_elems;
    int64_t cur_chunk;
    int64_t fail_at_chunk;
    int32_t device_type;
    int32_t device_id;
    char err_msg[256];
} cm_arrow_stream_priv;

typedef struct {
    struct ArrowDeviceArrayStream raw;
    char last_err[256];
} cm_arrow_stream_box;

static size_t cm_ar_elem_size(int32_t kind) {
    switch (kind) {
        case CM_AR_KIND_F32: return 4u;
        case CM_AR_KIND_F64: return 8u;
        case CM_AR_KIND_I64: return 8u;
        case CM_AR_KIND_I32: return 4u;
        case CM_AR_KIND_U8:  return 1u;
        default: return 0u;
    }
}

static int cm_ar_kind_to_dl(int32_t kind, uint8_t* code, uint8_t* bits) {
    switch (kind) {
        case CM_AR_KIND_F32: *code = (uint8_t)kDLFloat; *bits = 32u; return 1;
        case CM_AR_KIND_F64: *code = (uint8_t)kDLFloat; *bits = 64u; return 1;
        case CM_AR_KIND_I64: *code = (uint8_t)kDLInt;   *bits = 64u; return 1;
        case CM_AR_KIND_I32: *code = (uint8_t)kDLInt;   *bits = 32u; return 1;
        case CM_AR_KIND_U8:  *code = (uint8_t)kDLUInt;  *bits = 8u;  return 1;
        default: return 0;
    }
}

static int32_t cm_ar_dl_to_kind(uint8_t code, uint8_t bits) {
    if (code == (uint8_t)kDLFloat && bits == 32u) return CM_AR_KIND_F32;
    if (code == (uint8_t)kDLFloat && bits == 64u) return CM_AR_KIND_F64;
    if (code == (uint8_t)kDLInt   && bits == 64u) return CM_AR_KIND_I64;
    if (code == (uint8_t)kDLInt   && bits == 32u) return CM_AR_KIND_I32;
    if (code == (uint8_t)kDLUInt  && bits == 8u)  return CM_AR_KIND_U8;
    return 0;
}

static void cm_ar_schema_rel_cb(struct ArrowSchema* s) {
    if (!s || !s->release) return;
    s->release = NULL;
    free((void*)s->format);
    free((void*)s->name);
    s->format = NULL;
    s->name = NULL;
    atomic_fetch_add_explicit(&g_ar_release_calls, 1, memory_order_relaxed);
}

static void cm_ar_array_rel_cb(struct ArrowArray* a) {
    if (!a || !a->release) return;
    a->release = NULL;
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)a->private_data;
    a->private_data = NULL;
    a->buffers = NULL;
    if (priv) {
        cm_tensor_buf_release(priv->buf);
        free(priv->unaligned_backing);
        free(priv);
    }
    atomic_fetch_add_explicit(&g_ar_release_calls, 1, memory_order_relaxed);
}

int64_t cm_arrow_last_status(void) { return g_ar_last_status; }
int64_t cm_arrow_live_handles(void) { return atomic_load_explicit(&g_ar_live_handles, memory_order_relaxed); }
int64_t cm_arrow_release_calls(void) { return atomic_load_explicit(&g_ar_release_calls, memory_order_relaxed); }
int64_t cm_arrow_staged_align_count(void) { return atomic_load_explicit(&g_ar_staged_align, memory_order_relaxed); }

void cm_arrow_schema_close(void* p) {
    if (!p) return;
    cm_arrow_schema_box* b = (cm_arrow_schema_box*)p;
    if (b->raw.release) b->raw.release(&b->raw);
    free(b);
    atomic_fetch_sub_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
}

void cm_arrow_array_close(void* p) {
    if (!p) return;
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (b->raw.release) b->raw.release(&b->raw);
    free(b);
    atomic_fetch_sub_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
}

void cm_arrow_device_array_close(void* p) {
    if (!p) return;
    cm_arrow_device_box* b = (cm_arrow_device_box*)p;
    if (b->raw.array.release) b->raw.array.release(&b->raw.array);
    free(b);
    atomic_fetch_sub_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
}

void cm_arrow_device_stream_close(void* p) {
    if (!p) return;
    cm_arrow_stream_box* b = (cm_arrow_stream_box*)p;
    if (b->raw.release) b->raw.release(&b->raw);
    free(b);
    atomic_fetch_sub_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
}

static char* cm_ar_dup_str(const char* s, size_t n) {
    if (n == SIZE_MAX) return NULL;
    char* out = (char*)malloc(n + 1u);
    if (!out) return NULL;
    if (s && n > 0u) memcpy(out, s, n);
    out[n] = '\0';
    return out;
}

void* cm_arrow_schema_new(const char* fmt, size_t fmt_n, const char* name, size_t name_n) {
    g_ar_last_status = CM_AR_OK;
    if (!fmt || fmt_n == 0u || memchr(fmt, 0, fmt_n)) {
        g_ar_last_status = CM_AR_ERR_SCHEMA;
        return NULL;
    }
    if (name && name_n > 0u && memchr(name, 0, name_n)) {
        g_ar_last_status = CM_AR_ERR_SCHEMA;
        return NULL;
    }
    cm_arrow_schema_box* b = (cm_arrow_schema_box*)calloc(1u, sizeof(cm_arrow_schema_box));
    if (!b) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    char* fcp = cm_ar_dup_str(fmt, fmt_n);
    char* ncp = cm_ar_dup_str(name ? name : "", name_n);
    if (!fcp || !ncp) {
        free(fcp);
        free(ncp);
        free(b);
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    b->raw.format = fcp;
    b->raw.name = ncp;
    b->raw.flags = ARROW_FLAG_NULLABLE;
    b->raw.release = cm_ar_schema_rel_cb;
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return b;
}

void* cm_arrow_schema_move(void* src_p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_schema_box* src = (cm_arrow_schema_box*)src_p;
    if (!src || !src->raw.release) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_schema_box* dst = (cm_arrow_schema_box*)calloc(1u, sizeof(cm_arrow_schema_box));
    if (!dst) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    dst->raw = src->raw;
    memset(&src->raw, 0, sizeof src->raw); /* src->raw.release = NULL per Arrow C Data spec */
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return dst;
}

const char* cm_arrow_schema_str(void* p, int64_t field) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_schema_box* b = (cm_arrow_schema_box*)p;
    if (!b || !b->raw.release) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    if (field == 0) return b->raw.format;
    return b->raw.name ? b->raw.name : "";
}

static int cm_ar_init_array_from_buf(
    struct ArrowArray* out,
    cm_tensor_buf* buf,
    int64_t n_elems,
    int64_t offset,
    int32_t elem_kind
) {
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)calloc(1u, sizeof(cm_arrow_array_priv));
    if (!priv) return CM_AR_ERR_OOM;
    priv->buf = cm_tensor_buf_retain(buf);
    priv->elem_kind = elem_kind;
    priv->bufs[0] = NULL; /* valid NULL bitmap when null_count == 0 */
    priv->bufs[1] = buf->data;
    memset(out, 0, sizeof *out);
    out->length = n_elems;
    out->null_count = 0;
    out->offset = offset;
    out->n_buffers = 2;
    out->n_children = 0;
    out->buffers = priv->bufs;
    out->release = cm_ar_array_rel_cb;
    out->private_data = priv;
    return CM_AR_OK;
}

void* cm_arrow_array_export(const uint8_t* src, size_t src_len, int64_t n_elems, int64_t elem_kind) {
    g_ar_last_status = CM_AR_OK;
    size_t esz = cm_ar_elem_size((int32_t)elem_kind);
    if (esz == 0u) {
        g_ar_last_status = CM_AR_ERR_TYPE;
        return NULL;
    }
    if (n_elems < 0) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    uint64_t need = 0u;
    if (__builtin_mul_overflow((uint64_t)n_elems, (uint64_t)esz, &need) || need > (uint64_t)SIZE_MAX) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    if (need > 0u && (!src || src_len < (size_t)need)) {
        g_ar_last_status = CM_AR_ERR_SMALL;
        return NULL;
    }
    cm_tensor_buf* buf = cm_tensor_buf_alloc_host((size_t)need, 0u);
    if (!buf) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    if (need > 0u) memcpy(buf->data, src, (size_t)need);

    cm_arrow_array_box* box = (cm_arrow_array_box*)calloc(1u, sizeof(cm_arrow_array_box));
    if (!box) {
        cm_tensor_buf_release(buf);
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    int rc = cm_ar_init_array_from_buf(&box->raw, buf, n_elems, 0, (int32_t)elem_kind);
    cm_tensor_buf_release(buf);
    if (rc != CM_AR_OK) {
        free(box);
        g_ar_last_status = rc;
        return NULL;
    }
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return box;
}

/* Creates an ArrowArray with an intentionally misaligned host buffer (ptr + misalign_bytes) for testing 64-byte staging. */
void* cm_arrow_array_make_unaligned(const uint8_t* src, size_t src_len, int64_t n_elems, int64_t elem_kind, int64_t misalign) {
    g_ar_last_status = CM_AR_OK;
    size_t esz = cm_ar_elem_size((int32_t)elem_kind);
    if (esz == 0u || n_elems <= 0 || misalign <= 0 || misalign >= 64) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    uint64_t need = 0u;
    if (__builtin_mul_overflow((uint64_t)n_elems, (uint64_t)esz, &need) || need > (uint64_t)SIZE_MAX - 64u) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    if (!src || src_len < (size_t)need) {
        g_ar_last_status = CM_AR_ERR_SMALL;
        return NULL;
    }
    uint8_t* base = (uint8_t*)cm_tensor_alloc_aligned64((size_t)need + 64u);
    if (!base) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    uint8_t* shifted = base + (size_t)misalign;
    memcpy(shifted, src, (size_t)need);

    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)calloc(1u, sizeof(cm_arrow_array_priv));
    cm_arrow_array_box* box = (cm_arrow_array_box*)calloc(1u, sizeof(cm_arrow_array_box));
    if (!priv || !box) {
        free(base);
        free(priv);
        free(box);
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    priv->buf = NULL;
    priv->unaligned_backing = base;
    priv->elem_kind = (int32_t)elem_kind;
    priv->bufs[0] = NULL;
    priv->bufs[1] = shifted;
    box->raw.length = n_elems;
    box->raw.null_count = 0;
    box->raw.offset = 0;
    box->raw.n_buffers = 2;
    box->raw.buffers = priv->bufs;
    box->raw.release = cm_ar_array_rel_cb;
    box->raw.private_data = priv;
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return box;
}

static int cm_ar_validate_array(const struct ArrowArray* a, size_t esz) {
    if (!a || !a->release) return CM_AR_ERR_RELEASED;
    if (a->length < 0 || a->offset < 0 || a->n_buffers < 2 || !a->buffers) return CM_AR_ERR_ARRAY;
    if (a->null_count > 0 && !a->buffers[0]) return CM_AR_ERR_ARRAY;
    if (a->length > 0 && !a->buffers[1]) return CM_AR_ERR_ARRAY;
    uint64_t end_elems = 0u, end_bytes = 0u;
    if (__builtin_add_overflow((uint64_t)a->offset, (uint64_t)a->length, &end_elems)) return CM_AR_ERR_ARRAY;
    if (__builtin_mul_overflow(end_elems, (uint64_t)esz, &end_bytes) || end_bytes > (uint64_t)SIZE_MAX) {
        return CM_AR_ERR_ARRAY;
    }
    return CM_AR_OK;
}

void* cm_arrow_array_move(void* src_p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_array_box* src = (cm_arrow_array_box*)src_p;
    if (!src || !src->raw.release) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)src->raw.private_data;
    size_t esz = priv ? cm_ar_elem_size(priv->elem_kind) : 1u;
    int vrc = cm_ar_validate_array(&src->raw, esz > 0u ? esz : 1u);
    if (vrc != CM_AR_OK) {
        g_ar_last_status = vrc;
        return NULL;
    }
    cm_arrow_array_box* dst = (cm_arrow_array_box*)calloc(1u, sizeof(cm_arrow_array_box));
    if (!dst) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    dst->raw = src->raw;
    memset(&src->raw, 0, sizeof src->raw); /* src->raw.release = NULL */
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return dst;
}

/* Adopts an ArrowArray enforcing 64-byte host alignment: zero-copy move if aligned, single stage copy if unaligned. */
void* cm_arrow_array_adopt_aligned(void* src_p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_array_box* src = (cm_arrow_array_box*)src_p;
    if (!src || !src->raw.release) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)src->raw.private_data;
    if (!priv) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    size_t esz = cm_ar_elem_size(priv->elem_kind);
    if (esz == 0u) {
        g_ar_last_status = CM_AR_ERR_TYPE;
        return NULL;
    }
    int vrc = cm_ar_validate_array(&src->raw, esz);
    if (vrc != CM_AR_OK) {
        g_ar_last_status = vrc;
        return NULL;
    }
    const void* data_ptr = src->raw.buffers[1];
    if (src->raw.length == 0 || (((uintptr_t)data_ptr & 63u) == 0u)) {
        return cm_arrow_array_move(src_p);
    }

    size_t need = (size_t)src->raw.length * esz;
    cm_tensor_buf* buf = cm_tensor_buf_alloc_host(need, 0u);
    if (!buf) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    const uint8_t* sp = (const uint8_t*)data_ptr + (size_t)src->raw.offset * esz;
    memcpy(buf->data, sp, need);

    cm_arrow_array_box* dst = (cm_arrow_array_box*)calloc(1u, sizeof(cm_arrow_array_box));
    if (!dst) {
        cm_tensor_buf_release(buf);
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    int rc = cm_ar_init_array_from_buf(&dst->raw, buf, src->raw.length, 0, priv->elem_kind);
    cm_tensor_buf_release(buf);
    if (rc != CM_AR_OK) {
        free(dst);
        g_ar_last_status = rc;
        return NULL;
    }
    /* Single-shot consume: invoke source release once and null it out */
    src->raw.release(&src->raw);
    memset(&src->raw, 0, sizeof src->raw);
    atomic_fetch_add_explicit(&g_ar_staged_align, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return dst;
}

int64_t cm_arrow_array_length(void* p) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    return b->raw.length;
}

int64_t cm_arrow_array_null_count(void* p) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    return b->raw.null_count;
}

int64_t cm_arrow_array_is_aligned64(void* p) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    if (b->raw.n_buffers < 2 || !b->raw.buffers) return CM_AR_ERR_ARRAY;
    if (b->raw.length == 0) return 1;
    return (((uintptr_t)b->raw.buffers[1] & 63u) == 0u) ? 1 : 0;
}

int64_t cm_arrow_array_data_addr(void* p) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release || b->raw.n_buffers < 2 || !b->raw.buffers) return 0;
    return (int64_t)(uintptr_t)b->raw.buffers[1];
}

int64_t cm_arrow_array_import_bytes(void* p, uint8_t* dst, size_t dst_len) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)b->raw.private_data;
    if (!priv) return CM_AR_ERR_ARRAY;
    size_t esz = cm_ar_elem_size(priv->elem_kind);
    int vrc = cm_ar_validate_array(&b->raw, esz);
    if (vrc != CM_AR_OK) return vrc;
    size_t need = (size_t)b->raw.length * esz;
    if (need == 0u) return 0;
    if (!dst || dst_len < need) return CM_AR_ERR_SMALL;
    const uint8_t* src = (const uint8_t*)b->raw.buffers[1] + (size_t)b->raw.offset * esz;
    memcpy(dst, src, need);
    return (int64_t)need;
}

int64_t cm_arrow_array_sum_f64_slot(void* p, uint8_t* out8, size_t out_len) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)b->raw.private_data;
    if (!priv || priv->elem_kind != CM_AR_KIND_F64) return CM_AR_ERR_TYPE;
    int vrc = cm_ar_validate_array(&b->raw, sizeof(double));
    if (vrc != CM_AR_OK) return vrc;
    if (!out8 || out_len < 8u) return CM_AR_ERR_SMALL;
    const uint8_t* base = (const uint8_t*)b->raw.buffers[1];
    double acc = 0.0;
    for (int64_t i = 0; i < b->raw.length; i++) {
        double v = 0.0;
        memcpy(&v, base + (size_t)(i + b->raw.offset) * sizeof(double), sizeof(double));
        acc += v;
    }
    memcpy(out8, &acc, sizeof(double));
    return CM_AR_OK;
}

int64_t cm_arrow_array_sum_f32_slot(void* p, uint8_t* out8, size_t out_len) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)b->raw.private_data;
    if (!priv || priv->elem_kind != CM_AR_KIND_F32) return CM_AR_ERR_TYPE;
    int vrc = cm_ar_validate_array(&b->raw, sizeof(float));
    if (vrc != CM_AR_OK) return vrc;
    if (!out8 || out_len < 8u) return CM_AR_ERR_SMALL;
    const uint8_t* base = (const uint8_t*)b->raw.buffers[1];
    double acc = 0.0;
    for (int64_t i = 0; i < b->raw.length; i++) {
        float v = 0.0f;
        memcpy(&v, base + (size_t)(i + b->raw.offset) * sizeof(float), sizeof(float));
        acc += (double)v;
    }
    memcpy(out8, &acc, sizeof(double));
    return CM_AR_OK;
}

int64_t cm_arrow_array_sum_i64_slot(void* p, uint8_t* out8, size_t out_len) {
    cm_arrow_array_box* b = (cm_arrow_array_box*)p;
    if (!b || !b->raw.release) return CM_AR_ERR_RELEASED;
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)b->raw.private_data;
    if (!priv || priv->elem_kind != CM_AR_KIND_I64) return CM_AR_ERR_TYPE;
    int vrc = cm_ar_validate_array(&b->raw, sizeof(int64_t));
    if (vrc != CM_AR_OK) return vrc;
    if (!out8 || out_len < 8u) return CM_AR_ERR_SMALL;
    const uint8_t* base = (const uint8_t*)b->raw.buffers[1];
    uint64_t uacc = 0u;
    for (int64_t i = 0; i < b->raw.length; i++) {
        int64_t v = 0;
        memcpy(&v, base + (size_t)(i + b->raw.offset) * sizeof(int64_t), sizeof(int64_t));
        uacc += (uint64_t)v;
    }
    int64_t acc = (int64_t)uacc;
    memcpy(out8, &acc, sizeof(int64_t));
    return CM_AR_OK;
}

int64_t cm_arrow_array_dot_f32_slot(void* pa, void* pb, uint8_t* out8, size_t out_len) {
    cm_arrow_array_box* a = (cm_arrow_array_box*)pa;
    cm_arrow_array_box* b = (cm_arrow_array_box*)pb;
    if (!a || !a->raw.release || !b || !b->raw.release) return CM_AR_ERR_RELEASED;
    cm_arrow_array_priv* pra = (cm_arrow_array_priv*)a->raw.private_data;
    cm_arrow_array_priv* prb = (cm_arrow_array_priv*)b->raw.private_data;
    if (!pra || !prb || pra->elem_kind != CM_AR_KIND_F32 || prb->elem_kind != CM_AR_KIND_F32) return CM_AR_ERR_TYPE;
    if (a->raw.length != b->raw.length) return CM_AR_ERR_ARRAY;
    int rc1 = cm_ar_validate_array(&a->raw, sizeof(float));
    int rc2 = cm_ar_validate_array(&b->raw, sizeof(float));
    if (rc1 != CM_AR_OK) return rc1;
    if (rc2 != CM_AR_OK) return rc2;
    if (!out8 || out_len < 8u) return CM_AR_ERR_SMALL;
    const uint8_t* ba = (const uint8_t*)a->raw.buffers[1];
    const uint8_t* bb = (const uint8_t*)b->raw.buffers[1];
    double acc = 0.0;
    for (int64_t i = 0; i < a->raw.length; i++) {
        float va = 0.0f, vb = 0.0f;
        memcpy(&va, ba + (size_t)(i + a->raw.offset) * sizeof(float), sizeof(float));
        memcpy(&vb, bb + (size_t)(i + b->raw.offset) * sizeof(float), sizeof(float));
        acc += (double)va * (double)vb;
    }
    memcpy(out8, &acc, sizeof(double));
    return CM_AR_OK;
}

void* cm_arrow_device_export(
    const uint8_t* src,
    size_t src_len,
    int64_t n_elems,
    int64_t elem_kind,
    int64_t device_type,
    int64_t device_id,
    int64_t sync_event_tok
) {
    g_ar_last_status = CM_AR_OK;
    size_t esz = cm_ar_elem_size((int32_t)elem_kind);
    if (esz == 0u) {
        g_ar_last_status = CM_AR_ERR_TYPE;
        return NULL;
    }
    if (n_elems < 0 || device_type <= 0 || device_id < 0) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    uint64_t need = 0u;
    if (__builtin_mul_overflow((uint64_t)n_elems, (uint64_t)esz, &need) || need > (uint64_t)SIZE_MAX) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    cm_tensor_buf* buf = NULL;
    if (device_type == ARROW_DEVICE_CPU) {
        if (need > 0u && (!src || src_len < (size_t)need)) {
            g_ar_last_status = CM_AR_ERR_SMALL;
            return NULL;
        }
        buf = cm_tensor_buf_alloc_host((size_t)need, 0u);
        if (!buf) {
            g_ar_last_status = CM_AR_ERR_OOM;
            return NULL;
        }
        if (need > 0u) memcpy(buf->data, src, (size_t)need);
        buf->device_id = (int32_t)device_id;
        buf->sync_event = (void*)(uintptr_t)sync_event_tok;
    } else {
        void* sentinel = (void*)(uintptr_t)(0xA2000000ULL + ((uint64_t)(device_id & 0xFFFF) << 12u));
        buf = cm_tensor_buf_wrap_external(
            sentinel, (size_t)need, (int32_t)device_type, (int32_t)device_id,
            (void*)(uintptr_t)sync_event_tok, CM_TBUF_FLAG_DEVICE_STUB, NULL, NULL
        );
        if (!buf) {
            g_ar_last_status = CM_AR_ERR_OOM;
            return NULL;
        }
    }

    cm_arrow_device_box* box = (cm_arrow_device_box*)calloc(1u, sizeof(cm_arrow_device_box));
    if (!box) {
        cm_tensor_buf_release(buf);
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    int rc = cm_ar_init_array_from_buf(&box->raw.array, buf, n_elems, 0, (int32_t)elem_kind);
    cm_tensor_buf_release(buf);
    if (rc != CM_AR_OK) {
        free(box);
        g_ar_last_status = rc;
        return NULL;
    }
    box->raw.device_id = device_id;
    box->raw.device_type = (ArrowDeviceType)device_type;
    box->raw.sync_event = (void*)(uintptr_t)sync_event_tok;
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return box;
}

void* cm_arrow_device_move(void* src_p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_device_box* src = (cm_arrow_device_box*)src_p;
    if (!src || !src->raw.array.release) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_device_box* dst = (cm_arrow_device_box*)calloc(1u, sizeof(cm_arrow_device_box));
    if (!dst) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    dst->raw = src->raw;
    memset(&src->raw, 0, sizeof src->raw); /* src->raw.array.release = NULL */
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return dst;
}

int64_t cm_arrow_device_type(void* p) {
    cm_arrow_device_box* b = (cm_arrow_device_box*)p;
    if (!b || !b->raw.array.release) return CM_AR_ERR_RELEASED;
    return (int64_t)b->raw.device_type;
}

int64_t cm_arrow_device_id(void* p) {
    cm_arrow_device_box* b = (cm_arrow_device_box*)p;
    if (!b || !b->raw.array.release) return CM_AR_ERR_RELEASED;
    return b->raw.device_id;
}

int64_t cm_arrow_device_sync_event(void* p) {
    cm_arrow_device_box* b = (cm_arrow_device_box*)p;
    if (!b || !b->raw.array.release) return CM_AR_ERR_RELEASED;
    return (int64_t)(uintptr_t)b->raw.sync_event;
}

int64_t cm_arrow_device_length(void* p) {
    cm_arrow_device_box* b = (cm_arrow_device_box*)p;
    if (!b || !b->raw.array.release) return CM_AR_ERR_RELEASED;
    return b->raw.array.length;
}

int64_t cm_arrow_device_data_addr(void* p) {
    cm_arrow_device_box* b = (cm_arrow_device_box*)p;
    if (!b || !b->raw.array.release || b->raw.array.n_buffers < 2 || !b->raw.array.buffers) return 0;
    return (int64_t)(uintptr_t)b->raw.array.buffers[1];
}

/* Zero-copy ArrowDeviceArray -> DlTensorHandle bridge propagating device_type, device_id, sync_event. */
void* cm_arrow_device_to_dlpack(void* da_p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_device_box* b = (cm_arrow_device_box*)da_p;
    if (!b || !b->raw.array.release) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_array_priv* priv = (cm_arrow_array_priv*)b->raw.array.private_data;
    if (!priv || !priv->buf) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    uint8_t code = 0u, bits = 0u;
    if (!cm_ar_kind_to_dl(priv->elem_kind, &code, &bits)) {
        g_ar_last_status = CM_AR_ERR_TYPE;
        return NULL;
    }
    size_t esz = cm_ar_elem_size(priv->elem_kind);
    int64_t shape[1] = { b->raw.array.length };
    uint64_t boff = 0u;
    if (__builtin_mul_overflow((uint64_t)b->raw.array.offset, (uint64_t)esz, &boff)) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    uint64_t dl_flags = (priv->buf->flags & CM_TBUF_FLAG_READ_ONLY) ? DLPACK_FLAG_BITMASK_READ_ONLY : 0ULL;
    void* dl = cm_dlpack_from_tensor_buf(priv->buf, 1, shape, code, bits, 1u, boff, dl_flags);
    if (!dl) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    return dl;
}

/* Zero-copy DlTensorHandle -> ArrowDeviceArray bridge propagating device_type, device_id, sync_event. */
void* cm_arrow_device_from_dlpack(void* dl_p) {
    g_ar_last_status = CM_AR_OK;
    cm_tensor_buf* buf = NULL;
    int64_t n_elems = 0;
    uint8_t code = 0u, bits = 0u;
    int32_t dev_type = 0, dev_id = 0;
    void* sync_ev = NULL;
    uint64_t boff = 0u;
    if (cm_dlpack_extract_buf(dl_p, &buf, &n_elems, &code, &bits, &dev_type, &dev_id, &sync_ev, &boff) != 0) {
        g_ar_last_status = CM_AR_ERR_ARRAY;
        return NULL;
    }
    int32_t kind = cm_ar_dl_to_kind(code, bits);
    if (kind == 0) {
        g_ar_last_status = CM_AR_ERR_TYPE;
        return NULL;
    }
    size_t esz = cm_ar_elem_size(kind);
    if (boff % (uint64_t)esz != 0u || (boff / (uint64_t)esz) > (uint64_t)INT64_MAX) {
        g_ar_last_status = CM_AR_ERR_ALIGN;
        return NULL;
    }
    cm_arrow_device_box* box = (cm_arrow_device_box*)calloc(1u, sizeof(cm_arrow_device_box));
    if (!box) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    int rc = cm_ar_init_array_from_buf(&box->raw.array, buf, n_elems, (int64_t)(boff / (uint64_t)esz), kind);
    if (rc != CM_AR_OK) {
        free(box);
        g_ar_last_status = rc;
        return NULL;
    }
    box->raw.device_type = (ArrowDeviceType)dev_type;
    box->raw.device_id = (int64_t)dev_id;
    box->raw.sync_event = sync_ev;
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return box;
}

/* ---- ArrowDeviceArrayStream implementation ---- */

static int cm_ar_stream_get_schema(struct ArrowDeviceArrayStream* st, struct ArrowSchema* out) {
    if (!st || !st->private_data || !out) return EINVAL;
    memset(out, 0, sizeof *out);
    char* fcp = cm_ar_dup_str("f", 1u);
    char* ncp = cm_ar_dup_str("chunk_f32", 9u);
    if (!fcp || !ncp) {
        free(fcp);
        free(ncp);
        return ENOMEM;
    }
    out->format = fcp;
    out->name = ncp;
    out->flags = ARROW_FLAG_NULLABLE;
    out->release = cm_ar_schema_rel_cb;
    return 0;
}

static int cm_ar_stream_get_next(struct ArrowDeviceArrayStream* st, struct ArrowDeviceArray* out) {
    if (!st || !st->private_data || !out) return EINVAL;
    memset(out, 0, sizeof *out);
    cm_arrow_stream_priv* sp = (cm_arrow_stream_priv*)st->private_data;
    if (sp->fail_at_chunk >= 0 && sp->cur_chunk == sp->fail_at_chunk) {
        const char* msg = "simulated ArrowDeviceArrayStream chunk error";
        size_t n = strlen(msg);
        memcpy(sp->err_msg, msg, n + 1u);
        return EIO;
    }
    if (sp->cur_chunk >= sp->n_chunks) {
        /* Arrow C spec end-of-stream sentinel: out->array.release == NULL */
        out->array.release = NULL;
        return 0;
    }
    size_t chunk_bytes = (size_t)sp->chunk_elems * sizeof(float);
    size_t byte_off = (size_t)sp->cur_chunk * chunk_bytes;
    cm_tensor_buf* buf = cm_tensor_buf_alloc_host(chunk_bytes, 0u);
    if (!buf) return ENOMEM;
    if (chunk_bytes > 0u && sp->all_bytes && byte_off + chunk_bytes <= sp->all_len) {
        memcpy(buf->data, sp->all_bytes + byte_off, chunk_bytes);
    }
    buf->device_type = sp->device_type;
    buf->device_id = sp->device_id;
    buf->sync_event = (void*)(uintptr_t)(0x5E000000ULL + (uint64_t)sp->cur_chunk);
    int rc = cm_ar_init_array_from_buf(&out->array, buf, sp->chunk_elems, 0, CM_AR_KIND_F32);
    cm_tensor_buf_release(buf);
    if (rc != CM_AR_OK) return ENOMEM;
    out->device_type = (ArrowDeviceType)sp->device_type;
    out->device_id = (int64_t)sp->device_id;
    out->sync_event = (void*)(uintptr_t)(0x5E000000ULL + (uint64_t)sp->cur_chunk);
    sp->cur_chunk++;
    return 0;
}

static const char* cm_ar_stream_get_last_error(struct ArrowDeviceArrayStream* st) {
    if (!st || !st->private_data) return "released stream";
    cm_arrow_stream_priv* sp = (cm_arrow_stream_priv*)st->private_data;
    return sp->err_msg[0] ? sp->err_msg : "";
}

static void cm_ar_stream_rel_cb(struct ArrowDeviceArrayStream* st) {
    if (!st || !st->release) return;
    st->release = NULL;
    cm_arrow_stream_priv* sp = (cm_arrow_stream_priv*)st->private_data;
    st->private_data = NULL;
    if (sp) {
        free(sp->all_bytes);
        free(sp);
    }
    atomic_fetch_add_explicit(&g_ar_release_calls, 1, memory_order_relaxed);
}

void* cm_arrow_stream_new_f32(
    const uint8_t* data,
    size_t data_len,
    int64_t n_chunks,
    int64_t chunk_elems,
    int64_t device_type,
    int64_t fail_at_chunk
) {
    g_ar_last_status = CM_AR_OK;
    if (n_chunks < 0 || chunk_elems < 0 || device_type <= 0) {
        g_ar_last_status = CM_AR_ERR_STREAM;
        return NULL;
    }
    uint64_t total_elems = 0u, total_bytes = 0u;
    if (__builtin_mul_overflow((uint64_t)n_chunks, (uint64_t)chunk_elems, &total_elems) ||
        __builtin_mul_overflow(total_elems, (uint64_t)sizeof(float), &total_bytes) ||
        total_bytes > (uint64_t)SIZE_MAX) {
        g_ar_last_status = CM_AR_ERR_STREAM;
        return NULL;
    }
    if (total_bytes > 0u && (!data || data_len < (size_t)total_bytes)) {
        g_ar_last_status = CM_AR_ERR_SMALL;
        return NULL;
    }
    cm_arrow_stream_priv* sp = (cm_arrow_stream_priv*)calloc(1u, sizeof(cm_arrow_stream_priv));
    cm_arrow_stream_box* box = (cm_arrow_stream_box*)calloc(1u, sizeof(cm_arrow_stream_box));
    if (!sp || !box) {
        free(sp);
        free(box);
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    if (total_bytes > 0u) {
        sp->all_bytes = (uint8_t*)malloc((size_t)total_bytes);
        if (!sp->all_bytes) {
            free(sp);
            free(box);
            g_ar_last_status = CM_AR_ERR_OOM;
            return NULL;
        }
        memcpy(sp->all_bytes, data, (size_t)total_bytes);
        sp->all_len = (size_t)total_bytes;
    }
    sp->n_chunks = n_chunks;
    sp->chunk_elems = chunk_elems;
    sp->cur_chunk = 0;
    sp->fail_at_chunk = fail_at_chunk;
    sp->device_type = (int32_t)device_type;
    sp->device_id = 0;
    box->raw.device_type = (ArrowDeviceType)device_type;
    box->raw.get_schema = cm_ar_stream_get_schema;
    box->raw.get_next = cm_ar_stream_get_next;
    box->raw.get_last_error = cm_ar_stream_get_last_error;
    box->raw.release = cm_ar_stream_rel_cb;
    box->raw.private_data = sp;
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return box;
}

void* cm_arrow_stream_schema(void* p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_stream_box* b = (cm_arrow_stream_box*)p;
    if (!b || !b->raw.release || !b->raw.get_schema) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_schema_box* sb = (cm_arrow_schema_box*)calloc(1u, sizeof(cm_arrow_schema_box));
    if (!sb) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    int rc = b->raw.get_schema(&b->raw, &sb->raw);
    if (rc != 0 || !sb->raw.release) {
        free(sb);
        g_ar_last_status = CM_AR_ERR_STREAM;
        return NULL;
    }
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return sb;
}

void* cm_arrow_stream_next(void* p) {
    g_ar_last_status = CM_AR_OK;
    cm_arrow_stream_box* b = (cm_arrow_stream_box*)p;
    if (!b || !b->raw.release || !b->raw.get_next) {
        g_ar_last_status = CM_AR_ERR_RELEASED;
        return NULL;
    }
    cm_arrow_device_box* db = (cm_arrow_device_box*)calloc(1u, sizeof(cm_arrow_device_box));
    if (!db) {
        g_ar_last_status = CM_AR_ERR_OOM;
        return NULL;
    }
    int rc = b->raw.get_next(&b->raw, &db->raw);
    if (rc != 0) {
        const char* err = b->raw.get_last_error ? b->raw.get_last_error(&b->raw) : "stream error";
        size_t n = err ? strlen(err) : 0u;
        if (n >= sizeof b->last_err) n = sizeof b->last_err - 1u;
        if (n > 0u) memcpy(b->last_err, err, n);
        b->last_err[n] = '\0';
        free(db);
        g_ar_last_status = CM_AR_ERR_STREAM;
        return NULL;
    }
    if (!db->raw.array.release) {
        /* End of stream (g_ar_last_status stays CM_AR_OK so Caiman maps NULL + OK to Ok(None)) */
        free(db);
        return NULL;
    }
    atomic_fetch_add_explicit(&g_ar_live_handles, 1, memory_order_relaxed);
    return db;
}

const char* cm_arrow_stream_last_err(void* p) {
    cm_arrow_stream_box* b = (cm_arrow_stream_box*)p;
    return b ? b->last_err : "";
}

void* cm_arrow_array_export_ex(const uint8_t* src, size_t src_len, int64_t n_elems, int64_t elem_kind, int64_t misalign) {
    if (misalign == 0) {
        return cm_arrow_array_export(src, src_len, n_elems, elem_kind);
    }
    return cm_arrow_array_make_unaligned(src, src_len, n_elems, elem_kind, misalign);
}

void* cm_arrow_array_transfer(void* src_p, int64_t require_aligned64) {
    return require_aligned64 ? cm_arrow_array_adopt_aligned(src_p) : cm_arrow_array_move(src_p);
}

int64_t cm_arrow_array_meta(void* p, int64_t field) {
    if (field == 0) return cm_arrow_array_length(p);
    if (field == 1) return cm_arrow_array_null_count(p);
    if (field == 2) return cm_arrow_array_is_aligned64(p);
    return CM_AR_ERR_ARRAY;
}

int64_t cm_arrow_array_sum_slot(void* p, int64_t kind, uint8_t* out8, size_t out_len) {
    if (kind == CM_AR_KIND_F64) return cm_arrow_array_sum_f64_slot(p, out8, out_len);
    if (kind == CM_AR_KIND_F32) return cm_arrow_array_sum_f32_slot(p, out8, out_len);
    if (kind == CM_AR_KIND_I64) return cm_arrow_array_sum_i64_slot(p, out8, out_len);
    return CM_AR_ERR_TYPE;
}

int64_t cm_arrow_device_meta(void* p, int64_t field) {
    if (field == 0) return cm_arrow_device_type(p);
    if (field == 1) return cm_arrow_device_id(p);
    if (field == 2) return cm_arrow_device_sync_event(p);
    if (field == 3) return cm_arrow_device_length(p);
    return CM_AR_ERR_ARRAY;
}

int64_t cm_arrow_f64_set(uint8_t* buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(double)) return 0;
    memcpy(buf + (size_t)idx * sizeof(double), &val, sizeof(double));
    return 1;
}

double cm_arrow_f64_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(double)) return 0.0;
    double val = 0.0;
    memcpy(&val, buf + (size_t)idx * sizeof(double), sizeof(double));
    return val;
}

int64_t cm_arrow_i64_set(uint8_t* buf, size_t n, int64_t idx, int64_t val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(int64_t)) return 0;
    memcpy(buf + (size_t)idx * sizeof(int64_t), &val, sizeof(int64_t));
    return 1;
}

int64_t cm_arrow_i64_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(int64_t)) return 0;
    int64_t val = 0;
    memcpy(&val, buf + (size_t)idx * sizeof(int64_t), sizeof(int64_t));
    return val;
}

int64_t cm_arrow_i32_set(uint8_t* buf, size_t n, int64_t idx, int64_t val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(int32_t)) return 0;
    int32_t v = (int32_t)val;
    memcpy(buf + (size_t)idx * sizeof(int32_t), &v, sizeof(int32_t));
    return 1;
}

int64_t cm_arrow_i32_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(int32_t)) return 0;
    int32_t v = 0;
    memcpy(&v, buf + (size_t)idx * sizeof(int32_t), sizeof(int32_t));
    return (int64_t)v;
}
