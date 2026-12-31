/* std/tensor/cm_dlpack.c: Zero-copy DLPack v1.0 & v0.8 C11 ABI implementation (B-2438).
 * Enforces single-shot atomic consumer ownership transfer, inbound shape/stride/overflow validation,
 * DLPACK_FLAG_BITMASK_READ_ONLY mutation refusal, CPU vs Device separation, and atomic-RC buffer
 * reclamation decoupled from Caiman rt_blocks / lexical arenas.
 */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include "vendor/dlpack.h"
#include "vendor/cm_tensor_buf.h"

#include <limits.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* Compile-time DLPack v1.0 & v0.8 ABI layout verification */
_Static_assert(DLPACK_MAJOR_VERSION == 1, "DLPACK_MAJOR_VERSION must be 1");
_Static_assert(sizeof(DLDevice) == 8, "DLDevice size must be 8");
_Static_assert(_Alignof(DLDevice) == 4, "DLDevice align must be 4");
_Static_assert(offsetof(DLDevice, device_type) == 0, "DLDevice.device_type offset");
_Static_assert(offsetof(DLDevice, device_id) == 4, "DLDevice.device_id offset");
_Static_assert(sizeof(DLDataType) == 4, "DLDataType size must be 4");
_Static_assert(_Alignof(DLDataType) == 2, "DLDataType align must be 2");
_Static_assert(offsetof(DLDataType, code) == 0, "DLDataType.code offset");
_Static_assert(offsetof(DLDataType, bits) == 1, "DLDataType.bits offset");
_Static_assert(offsetof(DLDataType, lanes) == 2, "DLDataType.lanes offset");
_Static_assert(sizeof(DLTensor) == 48, "DLTensor size must be 48 on LP64");
_Static_assert(offsetof(DLTensor, data) == 0, "DLTensor.data offset");
_Static_assert(offsetof(DLTensor, device) == 8, "DLTensor.device offset");
_Static_assert(offsetof(DLTensor, ndim) == 16, "DLTensor.ndim offset");
_Static_assert(offsetof(DLTensor, dtype) == 20, "DLTensor.dtype offset");
_Static_assert(offsetof(DLTensor, shape) == 24, "DLTensor.shape offset");
_Static_assert(offsetof(DLTensor, strides) == 32, "DLTensor.strides offset");
_Static_assert(offsetof(DLTensor, byte_offset) == 40, "DLTensor.byte_offset offset");
_Static_assert(sizeof(DLManagedTensor) == 64, "DLManagedTensor size must be 64 on LP64");
_Static_assert(offsetof(DLManagedTensor, dl_tensor) == 0, "DLManagedTensor.dl_tensor offset");
_Static_assert(offsetof(DLManagedTensor, manager_ctx) == 48, "DLManagedTensor.manager_ctx offset");
_Static_assert(offsetof(DLManagedTensor, deleter) == 56, "DLManagedTensor.deleter offset");
_Static_assert(sizeof(DLManagedTensorVersioned) == 80, "DLManagedTensorVersioned size must be 80 on LP64");
_Static_assert(offsetof(DLManagedTensorVersioned, version) == 0, "DLManagedTensorVersioned.version offset");
_Static_assert(offsetof(DLManagedTensorVersioned, manager_ctx) == 8, "DLManagedTensorVersioned.manager_ctx offset");
_Static_assert(offsetof(DLManagedTensorVersioned, deleter) == 16, "DLManagedTensorVersioned.deleter offset");
_Static_assert(offsetof(DLManagedTensorVersioned, flags) == 24, "DLManagedTensorVersioned.flags offset");
_Static_assert(offsetof(DLManagedTensorVersioned, dl_tensor) == 32, "DLManagedTensorVersioned.dl_tensor offset");

#define CM_DL_MAX_NDIM 16

#define CM_DL_OK 0
#define CM_DL_ERR_VERSION (-1)
#define CM_DL_ERR_SHAPE (-2)
#define CM_DL_ERR_OVERFLOW (-3)
#define CM_DL_ERR_READONLY (-4)
#define CM_DL_ERR_DEVICE (-5)
#define CM_DL_ERR_CONSUMED (-6)
#define CM_DL_ERR_OOM (-7)
#define CM_DL_ERR_INPUT (-8)

static _Atomic int64_t g_dl_live_handles = 0;
static _Atomic int64_t g_dl_deleter_calls = 0;
static _Thread_local int64_t g_dl_last_status = 0;

typedef struct cm_dlpack_handle {
    cm_tensor_buf* buf;
    int32_t version_major;
    int32_t ndim;
    int64_t shape[CM_DL_MAX_NDIM];
    int64_t strides[CM_DL_MAX_NDIM];
    int has_strides;
    DLDataType dtype;
    uint64_t byte_offset;
    uint64_t dl_flags;
    size_t n_elems;
    size_t byte_span;
    _Atomic int exported_once;
} cm_dlpack_handle;

typedef struct cm_dlpack_capsule {
    int32_t version_kind; /* 1 = DLManagedTensorVersioned, 0 = DLManagedTensor */
    _Atomic(void*) ptr;
} cm_dlpack_capsule;

typedef struct cm_dlpack_v1_box {
    _Atomic int deleted;
    cm_tensor_buf* buf;
    int64_t shape[CM_DL_MAX_NDIM];
    int64_t strides[CM_DL_MAX_NDIM];
    DLManagedTensorVersioned managed;
} cm_dlpack_v1_box;

typedef struct cm_dlpack_v0_box {
    _Atomic int deleted;
    cm_tensor_buf* buf;
    int64_t shape[CM_DL_MAX_NDIM];
    int64_t strides[CM_DL_MAX_NDIM];
    DLManagedTensor managed;
} cm_dlpack_v0_box;

typedef struct cm_dlpack_ext_v1_owner {
    DLManagedTensorVersioned* m;
} cm_dlpack_ext_v1_owner;

typedef struct cm_dlpack_ext_v0_owner {
    DLManagedTensor* m;
} cm_dlpack_ext_v0_owner;

static int32_t cm_dl_elem_bytes(DLDataType dt, uint64_t* out_bytes) {
    if (dt.bits == 0u || (dt.bits % 8u) != 0u || dt.lanes == 0u) return CM_DL_ERR_INPUT;
    uint64_t b = (uint64_t)(dt.bits / 8u);
    uint64_t total = 0u;
    if (__builtin_mul_overflow(b, (uint64_t)dt.lanes, &total) || total == 0u) return CM_DL_ERR_OVERFLOW;
    *out_bytes = total;
    return CM_DL_OK;
}

static int32_t cm_dl_validate_tensor(const DLTensor* t, size_t* out_elems, size_t* out_span) {
    if (!t) return CM_DL_ERR_INPUT;
    if (t->ndim < 0 || t->ndim > CM_DL_MAX_NDIM) return CM_DL_ERR_SHAPE;
    if (t->ndim > 0 && !t->shape) return CM_DL_ERR_SHAPE;

    uint64_t elem_b = 0u;
    int32_t rc = cm_dl_elem_bytes(t->dtype, &elem_b);
    if (rc != CM_DL_OK) return rc;

    uint64_t total_elems = 1u;
    for (int32_t i = 0; i < t->ndim; i++) {
        if (t->shape[i] < 0) return CM_DL_ERR_SHAPE;
        if (__builtin_mul_overflow(total_elems, (uint64_t)t->shape[i], &total_elems)) {
            return CM_DL_ERR_OVERFLOW;
        }
    }
    if (t->strides) {
        for (int32_t i = 0; i < t->ndim; i++) {
            if (t->strides[i] < 0) return CM_DL_ERR_SHAPE;
        }
    }

    uint64_t data_bytes = 0u;
    if (total_elems > 0u) {
        if (!t->data) return CM_DL_ERR_SHAPE;
        if (t->strides) {
            uint64_t max_idx = 0u;
            for (int32_t i = 0; i < t->ndim; i++) {
                uint64_t dim_m1 = (uint64_t)(t->shape[i] - 1);
                uint64_t term = 0u;
                if (__builtin_mul_overflow(dim_m1, (uint64_t)t->strides[i], &term)) return CM_DL_ERR_OVERFLOW;
                if (__builtin_add_overflow(max_idx, term, &max_idx)) return CM_DL_ERR_OVERFLOW;
            }
            uint64_t span_elems = 0u;
            if (__builtin_add_overflow(max_idx, 1u, &span_elems)) return CM_DL_ERR_OVERFLOW;
            if (__builtin_mul_overflow(span_elems, elem_b, &data_bytes)) return CM_DL_ERR_OVERFLOW;
        } else {
            if (__builtin_mul_overflow(total_elems, elem_b, &data_bytes)) return CM_DL_ERR_OVERFLOW;
        }
    }

    uint64_t end_bytes = 0u;
    if (__builtin_add_overflow(t->byte_offset, data_bytes, &end_bytes)) return CM_DL_ERR_OVERFLOW;
    if (end_bytes > (uint64_t)SIZE_MAX || total_elems > (uint64_t)SIZE_MAX ||
        end_bytes > (uint64_t)INT64_MAX || total_elems > (uint64_t)INT64_MAX) {
        return CM_DL_ERR_OVERFLOW;
    }

    *out_elems = (size_t)total_elems;
    *out_span = (size_t)data_bytes;
    return CM_DL_OK;
}

static void cm_dlpack_v1_deleter(DLManagedTensorVersioned* self) {
    if (!self) return;
    cm_dlpack_v1_box* box = (cm_dlpack_v1_box*)self->manager_ctx;
    if (!box) return;
    if (atomic_exchange_explicit(&box->deleted, 1, memory_order_acq_rel) == 0) {
        atomic_fetch_add_explicit(&g_dl_deleter_calls, 1, memory_order_relaxed);
        cm_tensor_buf_release(box->buf);
        box->buf = NULL;
        free(box);
    }
}

static void cm_dlpack_v0_deleter(DLManagedTensor* self) {
    if (!self) return;
    cm_dlpack_v0_box* box = (cm_dlpack_v0_box*)self->manager_ctx;
    if (!box) return;
    if (atomic_exchange_explicit(&box->deleted, 1, memory_order_acq_rel) == 0) {
        atomic_fetch_add_explicit(&g_dl_deleter_calls, 1, memory_order_relaxed);
        cm_tensor_buf_release(box->buf);
        box->buf = NULL;
        free(box);
    }
}

static void cm_dlpack_ext_v1_free(void* ctx, void* data, size_t nbytes) {
    (void)data;
    (void)nbytes;
    cm_dlpack_ext_v1_owner* own = (cm_dlpack_ext_v1_owner*)ctx;
    if (!own) return;
    if (own->m && own->m->deleter) {
        own->m->deleter(own->m);
    }
    free(own);
}

static void cm_dlpack_ext_v0_free(void* ctx, void* data, size_t nbytes) {
    (void)data;
    (void)nbytes;
    cm_dlpack_ext_v0_owner* own = (cm_dlpack_ext_v0_owner*)ctx;
    if (!own) return;
    if (own->m && own->m->deleter) {
        own->m->deleter(own->m);
    }
    free(own);
}

int64_t cm_dlpack_last_status(void) {
    return g_dl_last_status;
}

int64_t cm_dlpack_live_handles(void) {
    return atomic_load_explicit(&g_dl_live_handles, memory_order_relaxed);
}

int64_t cm_dlpack_deleter_calls(void) {
    return atomic_load_explicit(&g_dl_deleter_calls, memory_order_relaxed);
}

void cm_dlpack_close(void* p) {
    if (!p) return;
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    cm_tensor_buf_release(h->buf);
    h->buf = NULL;
    free(h);
    atomic_fetch_sub_explicit(&g_dl_live_handles, 1, memory_order_relaxed);
}

void cm_dlpack_capsule_close(void* p) {
    if (!p) return;
    cm_dlpack_capsule* cap = (cm_dlpack_capsule*)p;
    void* raw = atomic_exchange_explicit(&cap->ptr, NULL, memory_order_acq_rel);
    if (raw) {
        if (cap->version_kind == 1) {
            DLManagedTensorVersioned* m = (DLManagedTensorVersioned*)raw;
            if (m->deleter) m->deleter(m);
        } else {
            DLManagedTensor* m = (DLManagedTensor*)raw;
            if (m->deleter) m->deleter(m);
        }
    }
    free(cap);
    atomic_fetch_sub_explicit(&g_dl_live_handles, 1, memory_order_relaxed);
}

void* cm_dlpack_from_tensor_buf(
    cm_tensor_buf* buf,
    int32_t ndim,
    const int64_t* shape,
    uint8_t dtype_code,
    uint8_t dtype_bits,
    uint16_t dtype_lanes,
    uint64_t byte_offset,
    uint64_t dl_flags
) {
    if (!buf || ndim < 0 || ndim > CM_DL_MAX_NDIM || (ndim > 0 && !shape)) {
        g_dl_last_status = CM_DL_ERR_SHAPE;
        return NULL;
    }
    DLTensor tmp;
    memset(&tmp, 0, sizeof tmp);
    tmp.data = buf->data;
    tmp.device.device_type = (DLDeviceType)buf->device_type;
    tmp.device.device_id = buf->device_id;
    tmp.ndim = ndim;
    tmp.dtype.code = dtype_code;
    tmp.dtype.bits = dtype_bits;
    tmp.dtype.lanes = dtype_lanes;
    tmp.shape = (int64_t*)shape;
    tmp.strides = NULL;
    tmp.byte_offset = byte_offset;

    size_t n_elems = 0u, span = 0u;
    int32_t rc = cm_dl_validate_tensor(&tmp, &n_elems, &span);
    if (rc != CM_DL_OK) {
        g_dl_last_status = rc;
        return NULL;
    }
    if (byte_offset > (uint64_t)buf->nbytes || (uint64_t)span > (uint64_t)buf->nbytes - byte_offset) {
        g_dl_last_status = CM_DL_ERR_SHAPE;
        return NULL;
    }

    cm_dlpack_handle* h = (cm_dlpack_handle*)calloc(1u, sizeof(cm_dlpack_handle));
    if (!h) {
        g_dl_last_status = CM_DL_ERR_OOM;
        return NULL;
    }
    h->buf = cm_tensor_buf_retain(buf);
    h->version_major = DLPACK_MAJOR_VERSION;
    h->ndim = ndim;
    for (int32_t i = 0; i < ndim; i++) h->shape[i] = shape[i];
    h->has_strides = 0;
    h->dtype = tmp.dtype;
    h->byte_offset = byte_offset;
    h->dl_flags = dl_flags | ((buf->flags & CM_TBUF_FLAG_READ_ONLY) ? DLPACK_FLAG_BITMASK_READ_ONLY : 0ULL);
    h->n_elems = n_elems;
    h->byte_span = span;
    atomic_init(&h->exported_once, 0);
    atomic_fetch_add_explicit(&g_dl_live_handles, 1, memory_order_relaxed);
    g_dl_last_status = CM_DL_OK;
    return h;
}

static int cm_dl_is_contiguous(const cm_dlpack_handle* h) {
    if (!h) return 0;
    if (!h->has_strides) return 1;
    int64_t expected = 1;
    for (int32_t i = h->ndim - 1; i >= 0; i--) {
        if (h->shape[i] == 0) return 1;
        if (h->shape[i] > 1 && h->strides[i] != expected) return 0;
        if (__builtin_mul_overflow(expected, h->shape[i], &expected)) return 0;
    }
    return 1;
}

int32_t cm_dlpack_extract_buf(
    void* dl_handle,
    cm_tensor_buf** out_buf,
    int64_t* out_nelems,
    uint8_t* out_code,
    uint8_t* out_bits,
    int32_t* out_dev_type,
    int32_t* out_dev_id,
    void** out_sync_event,
    uint64_t* out_byte_offset
) {
    if (!dl_handle || !out_buf) return CM_DL_ERR_INPUT;
    cm_dlpack_handle* h = (cm_dlpack_handle*)dl_handle;
    if (!h->buf || h->dtype.lanes != 1u) return CM_DL_ERR_INPUT;
    if (!cm_dl_is_contiguous(h)) return CM_DL_ERR_SHAPE;
    *out_buf = h->buf;
    if (out_nelems) *out_nelems = (int64_t)h->n_elems;
    if (out_code) *out_code = h->dtype.code;
    if (out_bits) *out_bits = h->dtype.bits;
    if (out_dev_type) *out_dev_type = h->buf->device_type;
    if (out_dev_id) *out_dev_id = h->buf->device_id;
    if (out_sync_event) *out_sync_event = h->buf->sync_event;
    if (out_byte_offset) *out_byte_offset = h->byte_offset;
    return CM_DL_OK;
}

void* cm_dlpack_new_cpu(
    const uint8_t* src,
    size_t src_len,
    int64_t d0,
    int64_t d1,
    int64_t dtype_packed,
    int64_t read_only
) {
    g_dl_last_status = CM_DL_OK;
    int32_t ndim = (d1 < 0) ? 1 : 2;
    if (d0 < 0 || (ndim == 2 && d1 < 0)) {
        g_dl_last_status = CM_DL_ERR_SHAPE;
        return NULL;
    }
    DLDataType dt;
    dt.code = (uint8_t)(dtype_packed & 0xFF);
    dt.bits = (uint8_t)((dtype_packed >> 8) & 0xFF);
    dt.lanes = (uint16_t)((dtype_packed >> 16) & 0xFFFF);

    uint64_t elem_b = 0u;
    int32_t rc = cm_dl_elem_bytes(dt, &elem_b);
    if (rc != CM_DL_OK) {
        g_dl_last_status = rc;
        return NULL;
    }
    uint64_t n_elems = (uint64_t)d0;
    if (ndim == 2 && __builtin_mul_overflow(n_elems, (uint64_t)d1, &n_elems)) {
        g_dl_last_status = CM_DL_ERR_OVERFLOW;
        return NULL;
    }
    uint64_t need = 0u;
    if (__builtin_mul_overflow(n_elems, elem_b, &need) || need > (uint64_t)SIZE_MAX) {
        g_dl_last_status = CM_DL_ERR_OVERFLOW;
        return NULL;
    }
    if (need > 0u && (!src || src_len < (size_t)need)) {
        g_dl_last_status = CM_DL_ERR_SHAPE;
        return NULL;
    }

    uint32_t bflags = read_only ? CM_TBUF_FLAG_READ_ONLY : 0u;
    cm_tensor_buf* buf = cm_tensor_buf_alloc_host((size_t)need, bflags);
    if (!buf) {
        g_dl_last_status = CM_DL_ERR_OOM;
        return NULL;
    }
    if (need > 0u) {
        memcpy(buf->data, src, (size_t)need);
    }
    int64_t shape[2] = { d0, d1 };
    uint64_t dl_flags = read_only ? DLPACK_FLAG_BITMASK_READ_ONLY : 0ULL;
    void* h = cm_dlpack_from_tensor_buf(buf, ndim, shape, dt.code, dt.bits, dt.lanes, 0ULL, dl_flags);
    cm_tensor_buf_release(buf);
    return h;
}

void* cm_dlpack_new_device_stub(
    int64_t dev_type,
    int64_t dev_id,
    int64_t n_elems,
    int64_t dtype_packed,
    int64_t read_only
) {
    g_dl_last_status = CM_DL_OK;
    if (dev_type <= 0 || dev_id < 0 || n_elems < 0) {
        g_dl_last_status = CM_DL_ERR_INPUT;
        return NULL;
    }
    DLDataType dt;
    dt.code = (uint8_t)(dtype_packed & 0xFF);
    dt.bits = (uint8_t)((dtype_packed >> 8) & 0xFF);
    dt.lanes = (uint16_t)((dtype_packed >> 16) & 0xFFFF);
    uint64_t elem_b = 0u, need = 0u;
    int32_t rc = cm_dl_elem_bytes(dt, &elem_b);
    if (rc != CM_DL_OK) {
        g_dl_last_status = rc;
        return NULL;
    }
    if (__builtin_mul_overflow((uint64_t)n_elems, elem_b, &need) || need > (uint64_t)SIZE_MAX) {
        g_dl_last_status = CM_DL_ERR_OVERFLOW;
        return NULL;
    }
    uint32_t bflags = CM_TBUF_FLAG_DEVICE_STUB | (read_only ? CM_TBUF_FLAG_READ_ONLY : 0u);
    void* sentinel = (void*)(uintptr_t)(0xD1000000ULL + ((uint64_t)(dev_id & 0xFFFF) << 12u));
    cm_tensor_buf* buf = cm_tensor_buf_wrap_external(
        sentinel, (size_t)need, (int32_t)dev_type, (int32_t)dev_id,
        (void*)(uintptr_t)0x51C00001ULL, bflags, NULL, NULL
    );
    if (!buf) {
        g_dl_last_status = CM_DL_ERR_OOM;
        return NULL;
    }
    int64_t shape[1] = { n_elems };
    uint64_t dl_flags = read_only ? DLPACK_FLAG_BITMASK_READ_ONLY : 0ULL;
    void* h = cm_dlpack_from_tensor_buf(buf, 1, shape, dt.code, dt.bits, dt.lanes, 0ULL, dl_flags);
    cm_tensor_buf_release(buf);
    return h;
}

void* cm_dlpack_export_capsule(void* p, int64_t want_v1) {
    g_dl_last_status = CM_DL_OK;
    if (!p) {
        g_dl_last_status = CM_DL_ERR_INPUT;
        return NULL;
    }
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    int expected = 0;
    if (!atomic_compare_exchange_strong_explicit(
            &h->exported_once, &expected, 1, memory_order_acq_rel, memory_order_acquire)) {
        g_dl_last_status = CM_DL_ERR_CONSUMED;
        return NULL;
    }
    cm_dlpack_capsule* cap = (cm_dlpack_capsule*)calloc(1u, sizeof(cm_dlpack_capsule));
    if (!cap) {
        g_dl_last_status = CM_DL_ERR_OOM;
        return NULL;
    }

    if (want_v1) {
        cm_dlpack_v1_box* box = (cm_dlpack_v1_box*)calloc(1u, sizeof(cm_dlpack_v1_box));
        if (!box) {
            free(cap);
            g_dl_last_status = CM_DL_ERR_OOM;
            return NULL;
        }
        atomic_init(&box->deleted, 0);
        box->buf = cm_tensor_buf_retain(h->buf);
        for (int32_t i = 0; i < h->ndim; i++) {
            box->shape[i] = h->shape[i];
            box->strides[i] = h->strides[i];
        }
        box->managed.version.major = DLPACK_MAJOR_VERSION;
        box->managed.version.minor = DLPACK_MINOR_VERSION;
        box->managed.manager_ctx = box;
        box->managed.deleter = cm_dlpack_v1_deleter;
        box->managed.flags = h->dl_flags | ((h->buf->flags & CM_TBUF_FLAG_READ_ONLY) ? DLPACK_FLAG_BITMASK_READ_ONLY : 0ULL);
        box->managed.dl_tensor.data = h->buf->data;
        box->managed.dl_tensor.device.device_type = (DLDeviceType)h->buf->device_type;
        box->managed.dl_tensor.device.device_id = h->buf->device_id;
        box->managed.dl_tensor.ndim = h->ndim;
        box->managed.dl_tensor.dtype = h->dtype;
        box->managed.dl_tensor.shape = (h->ndim > 0) ? box->shape : NULL;
        box->managed.dl_tensor.strides = (h->has_strides && h->ndim > 0) ? box->strides : NULL;
        box->managed.dl_tensor.byte_offset = h->byte_offset;
        cap->version_kind = 1;
        atomic_init(&cap->ptr, &box->managed);
    } else {
        cm_dlpack_v0_box* box = (cm_dlpack_v0_box*)calloc(1u, sizeof(cm_dlpack_v0_box));
        if (!box) {
            free(cap);
            g_dl_last_status = CM_DL_ERR_OOM;
            return NULL;
        }
        atomic_init(&box->deleted, 0);
        box->buf = cm_tensor_buf_retain(h->buf);
        for (int32_t i = 0; i < h->ndim; i++) {
            box->shape[i] = h->shape[i];
            box->strides[i] = h->strides[i];
        }
        box->managed.dl_tensor.data = h->buf->data;
        box->managed.dl_tensor.device.device_type = (DLDeviceType)h->buf->device_type;
        box->managed.dl_tensor.device.device_id = h->buf->device_id;
        box->managed.dl_tensor.ndim = h->ndim;
        box->managed.dl_tensor.dtype = h->dtype;
        box->managed.dl_tensor.shape = (h->ndim > 0) ? box->shape : NULL;
        box->managed.dl_tensor.strides = (h->has_strides && h->ndim > 0) ? box->strides : NULL;
        box->managed.dl_tensor.byte_offset = h->byte_offset;
        box->managed.manager_ctx = box;
        box->managed.deleter = cm_dlpack_v0_deleter;
        cap->version_kind = 0;
        atomic_init(&cap->ptr, &box->managed);
    }

    atomic_fetch_add_explicit(&g_dl_live_handles, 1, memory_order_relaxed);
    return cap;
}

void* cm_dlpack_adopt_capsule(void* cap_p) {
    g_dl_last_status = CM_DL_OK;
    if (!cap_p) {
        g_dl_last_status = CM_DL_ERR_INPUT;
        return NULL;
    }
    cm_dlpack_capsule* cap = (cm_dlpack_capsule*)cap_p;
    void* raw = atomic_exchange_explicit(&cap->ptr, NULL, memory_order_acq_rel);
    if (!raw) {
        g_dl_last_status = CM_DL_ERR_CONSUMED;
        return NULL;
    }

    const DLTensor* t = NULL;
    uint64_t flags = 0ULL;
    int32_t ver_major = 0;

    if (cap->version_kind == 1) {
        DLManagedTensorVersioned* m = (DLManagedTensorVersioned*)raw;
        if (m->version.major != DLPACK_MAJOR_VERSION) {
            if (m->deleter) m->deleter(m);
            g_dl_last_status = CM_DL_ERR_VERSION;
            return NULL;
        }
        t = &m->dl_tensor;
        flags = m->flags;
        ver_major = (int32_t)m->version.major;
    } else {
        DLManagedTensor* m = (DLManagedTensor*)raw;
        t = &m->dl_tensor;
        flags = 0ULL;
        ver_major = 0;
    }

    size_t n_elems = 0u, span = 0u;
    int32_t rc = cm_dl_validate_tensor(t, &n_elems, &span);
    if (rc != CM_DL_OK) {
        if (cap->version_kind == 1) {
            DLManagedTensorVersioned* m = (DLManagedTensorVersioned*)raw;
            if (m->deleter) m->deleter(m);
        } else {
            DLManagedTensor* m = (DLManagedTensor*)raw;
            if (m->deleter) m->deleter(m);
        }
        g_dl_last_status = rc;
        return NULL;
    }

    cm_tensor_buf* buf = NULL;
    uint32_t bflags = (flags & DLPACK_FLAG_BITMASK_READ_ONLY) ? CM_TBUF_FLAG_READ_ONLY : 0u;
    if (t->device.device_type != kDLCPU) bflags |= CM_TBUF_FLAG_DEVICE_STUB;

    if (cap->version_kind == 1) {
        cm_dlpack_ext_v1_owner* own = (cm_dlpack_ext_v1_owner*)calloc(1u, sizeof(cm_dlpack_ext_v1_owner));
        if (!own) {
            DLManagedTensorVersioned* m = (DLManagedTensorVersioned*)raw;
            if (m->deleter) m->deleter(m);
            g_dl_last_status = CM_DL_ERR_OOM;
            return NULL;
        }
        own->m = (DLManagedTensorVersioned*)raw;
        buf = cm_tensor_buf_wrap_external(
            t->data, span, (int32_t)t->device.device_type, t->device.device_id,
            NULL, bflags, cm_dlpack_ext_v1_free, own
        );
        if (!buf) {
            cm_dlpack_ext_v1_free(own, NULL, 0u);
            g_dl_last_status = CM_DL_ERR_OOM;
            return NULL;
        }
    } else {
        cm_dlpack_ext_v0_owner* own = (cm_dlpack_ext_v0_owner*)calloc(1u, sizeof(cm_dlpack_ext_v0_owner));
        if (!own) {
            DLManagedTensor* m = (DLManagedTensor*)raw;
            if (m->deleter) m->deleter(m);
            g_dl_last_status = CM_DL_ERR_OOM;
            return NULL;
        }
        own->m = (DLManagedTensor*)raw;
        buf = cm_tensor_buf_wrap_external(
            t->data, span, (int32_t)t->device.device_type, t->device.device_id,
            NULL, bflags, cm_dlpack_ext_v0_free, own
        );
        if (!buf) {
            cm_dlpack_ext_v0_free(own, NULL, 0u);
            g_dl_last_status = CM_DL_ERR_OOM;
            return NULL;
        }
    }

    cm_dlpack_handle* h = (cm_dlpack_handle*)calloc(1u, sizeof(cm_dlpack_handle));
    if (!h) {
        cm_tensor_buf_release(buf);
        g_dl_last_status = CM_DL_ERR_OOM;
        return NULL;
    }
    h->buf = buf;
    h->version_major = ver_major;
    h->ndim = t->ndim;
    for (int32_t i = 0; i < t->ndim; i++) h->shape[i] = t->shape[i];
    if (t->strides && t->ndim > 0) {
        h->has_strides = 1;
        for (int32_t i = 0; i < t->ndim; i++) h->strides[i] = t->strides[i];
    }
    h->dtype = t->dtype;
    h->byte_offset = t->byte_offset;
    h->dl_flags = flags;
    h->n_elems = n_elems;
    h->byte_span = span;
    atomic_init(&h->exported_once, 0);
    atomic_fetch_add_explicit(&g_dl_live_handles, 1, memory_order_relaxed);
    return h;
}

/* Synthetic inbound v1.0 producer capsule builder for validation tests (bad version, ndim, stride, overflow, flags). */
void* cm_dlpack_make_probe_capsule_v1(
    int64_t version_major,
    int64_t ndim,
    int64_t dim0,
    int64_t stride0,
    int64_t byte_offset,
    int64_t flags
) {
    g_dl_last_status = CM_DL_OK;
    cm_dlpack_capsule* cap = (cm_dlpack_capsule*)calloc(1u, sizeof(cm_dlpack_capsule));
    cm_dlpack_v1_box* box = (cm_dlpack_v1_box*)calloc(1u, sizeof(cm_dlpack_v1_box));
    cm_tensor_buf* buf = cm_tensor_buf_alloc_host(64u, (flags & 1) ? CM_TBUF_FLAG_READ_ONLY : 0u);
    if (!cap || !box || !buf) {
        free(cap);
        free(box);
        cm_tensor_buf_release(buf);
        g_dl_last_status = CM_DL_ERR_OOM;
        return NULL;
    }
    atomic_init(&box->deleted, 0);
    box->buf = buf;
    box->shape[0] = dim0;
    box->strides[0] = stride0;
    box->managed.version.major = (uint32_t)version_major;
    box->managed.version.minor = 0u;
    box->managed.manager_ctx = box;
    box->managed.deleter = cm_dlpack_v1_deleter;
    box->managed.flags = (uint64_t)flags;
    box->managed.dl_tensor.data = buf->data;
    box->managed.dl_tensor.device.device_type = kDLCPU;
    box->managed.dl_tensor.device.device_id = 0;
    box->managed.dl_tensor.ndim = (int32_t)ndim;
    box->managed.dl_tensor.dtype.code = (uint8_t)kDLFloat;
    box->managed.dl_tensor.dtype.bits = 32u;
    box->managed.dl_tensor.dtype.lanes = 1u;
    box->managed.dl_tensor.shape = (ndim > 0) ? box->shape : NULL;
    box->managed.dl_tensor.strides = (stride0 != 0) ? box->strides : NULL;
    box->managed.dl_tensor.byte_offset = (uint64_t)byte_offset;
    cap->version_kind = 1;
    atomic_init(&cap->ptr, &box->managed);
    atomic_fetch_add_explicit(&g_dl_live_handles, 1, memory_order_relaxed);
    return cap;
}

int64_t cm_dlpack_ndim(void* p) {
    return p ? (int64_t)((cm_dlpack_handle*)p)->ndim : -1;
}

int64_t cm_dlpack_shape_at(void* p, int64_t dim) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    if (!h || dim < 0 || dim >= h->ndim) return -1;
    return h->shape[dim];
}

int64_t cm_dlpack_byte_size(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    return h ? (int64_t)h->byte_span : -1;
}

int64_t cm_dlpack_device_type(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    return (h && h->buf) ? (int64_t)h->buf->device_type : -1;
}

int64_t cm_dlpack_device_id(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    return (h && h->buf) ? (int64_t)h->buf->device_id : -1;
}

int64_t cm_dlpack_dtype_packed(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    if (!h) return -1;
    return (int64_t)h->dtype.code | ((int64_t)h->dtype.bits << 8) | ((int64_t)h->dtype.lanes << 16);
}

int64_t cm_dlpack_is_read_only(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    if (!h || !h->buf) return 0;
    return ((h->dl_flags & DLPACK_FLAG_BITMASK_READ_ONLY) || (h->buf->flags & CM_TBUF_FLAG_READ_ONLY)) ? 1 : 0;
}

int64_t cm_dlpack_version_major(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    return h ? (int64_t)h->version_major : -1;
}

int64_t cm_dlpack_data_addr(void* p) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    if (!h || !h->buf || !h->buf->data) return 0;
    return (int64_t)((uintptr_t)h->buf->data + (uintptr_t)h->byte_offset);
}

static int32_t cm_dl_check_cpu_access(cm_dlpack_handle* h, int need_write) {
    if (!h || !h->buf) return CM_DL_ERR_INPUT;
    if (h->buf->device_type != kDLCPU || (h->buf->flags & CM_TBUF_FLAG_DEVICE_STUB)) {
        return CM_DL_ERR_DEVICE;
    }
    if (need_write && ((h->dl_flags & DLPACK_FLAG_BITMASK_READ_ONLY) || (h->buf->flags & CM_TBUF_FLAG_READ_ONLY))) {
        return CM_DL_ERR_READONLY;
    }
    return CM_DL_OK;
}

static int cm_dl_elem_byte_offset(const cm_dlpack_handle* h, int64_t idx, size_t elem_sz, int need_write, size_t* out_off) {
    if (!h || idx < 0 || (uint64_t)idx >= (uint64_t)h->n_elems) return 0;
    size_t elem_idx = (size_t)idx;
    if (h->has_strides && h->ndim > 0) {
        uint64_t rem = (uint64_t)idx;
        uint64_t strided_idx = 0u;
        for (int32_t i = h->ndim - 1; i >= 0; i--) {
            uint64_t dim = (uint64_t)h->shape[i];
            if (dim == 0u) return 0;
            if (need_write && dim > 1u && h->strides[i] == 0) return 0;
            uint64_t coord = rem % dim;
            rem /= dim;
            uint64_t term = 0u;
            if (__builtin_mul_overflow(coord, (uint64_t)h->strides[i], &term)) return 0;
            if (__builtin_add_overflow(strided_idx, term, &strided_idx)) return 0;
        }
        if (strided_idx > (uint64_t)SIZE_MAX) return 0;
        elem_idx = (size_t)strided_idx;
    }
    size_t off = 0u;
    if (__builtin_mul_overflow(elem_idx, elem_sz, &off)) return 0;
    if (off > h->byte_span || elem_sz > h->byte_span - off) return 0;
    *out_off = off;
    return 1;
}

int64_t cm_dlpack_copy_to_bytes(void* p, uint8_t* dst, size_t dst_len) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    int32_t rc = cm_dl_check_cpu_access(h, 0);
    if (rc != CM_DL_OK) return rc;
    if (!cm_dl_is_contiguous(h)) return CM_DL_ERR_SHAPE;
    if (h->byte_span == 0u) return 0;
    if (!dst || dst_len < h->byte_span) return CM_DL_ERR_SHAPE;
    memcpy(dst, (const uint8_t*)h->buf->data + h->byte_offset, h->byte_span);
    return (int64_t)h->byte_span;
}

int64_t cm_dlpack_mut_write_f32(void* p, int64_t idx, double val) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    int32_t rc = cm_dl_check_cpu_access(h, 1);
    if (rc != CM_DL_OK) return rc;
    if (h->dtype.code != kDLFloat || h->dtype.bits != 32u || h->dtype.lanes != 1u) return CM_DL_ERR_INPUT;
    size_t off = 0u;
    if (!cm_dl_elem_byte_offset(h, idx, sizeof(float), 1, &off)) return CM_DL_ERR_SHAPE;
    float f = (float)val;
    memcpy((uint8_t*)h->buf->data + h->byte_offset + off, &f, sizeof(float));
    return CM_DL_OK;
}

static void cm_dl_wr_be64(uint8_t* p, uint64_t v) {
    for (int i = 7; i >= 0; i--) {
        p[i] = (uint8_t)(v & 0xFFu);
        v >>= 8u;
    }
}

int64_t cm_dlpack_read_f32_bits(void* p, int64_t idx, uint8_t* out8, size_t out_len) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    int32_t rc = cm_dl_check_cpu_access(h, 0);
    if (rc != CM_DL_OK) return rc;
    if (h->dtype.code != kDLFloat || h->dtype.bits != 32u || h->dtype.lanes != 1u) return CM_DL_ERR_INPUT;
    size_t off = 0u;
    if (!out8 || out_len < 8u || !cm_dl_elem_byte_offset(h, idx, sizeof(float), 0, &off)) return CM_DL_ERR_SHAPE;
    float f = 0.0f;
    memcpy(&f, (const uint8_t*)h->buf->data + h->byte_offset + off, sizeof(float));
    double d = (double)f;
    uint64_t u = 0u;
    memcpy(&u, &d, sizeof(u));
    cm_dl_wr_be64(out8, u);
    return CM_DL_OK;
}

int64_t cm_dlpack_mut_write_i64(void* p, int64_t idx, int64_t val) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    int32_t rc = cm_dl_check_cpu_access(h, 1);
    if (rc != CM_DL_OK) return rc;
    if (h->dtype.code != kDLInt || h->dtype.bits != 64u || h->dtype.lanes != 1u) return CM_DL_ERR_INPUT;
    size_t off = 0u;
    if (!cm_dl_elem_byte_offset(h, idx, sizeof(int64_t), 1, &off)) return CM_DL_ERR_SHAPE;
    memcpy((uint8_t*)h->buf->data + h->byte_offset + off, &val, sizeof(int64_t));
    return CM_DL_OK;
}

int64_t cm_dlpack_read_i64_slot(void* p, int64_t idx, uint8_t* out8, size_t out_len) {
    cm_dlpack_handle* h = (cm_dlpack_handle*)p;
    int32_t rc = cm_dl_check_cpu_access(h, 0);
    if (rc != CM_DL_OK) return rc;
    if (h->dtype.code != kDLInt || h->dtype.bits != 64u || h->dtype.lanes != 1u) return CM_DL_ERR_INPUT;
    size_t off = 0u;
    if (!out8 || out_len < 8u || !cm_dl_elem_byte_offset(h, idx, sizeof(int64_t), 0, &off)) return CM_DL_ERR_SHAPE;
    int64_t v = 0;
    memcpy(&v, (const uint8_t*)h->buf->data + h->byte_offset + off, sizeof(int64_t));
    cm_dl_wr_be64(out8, (uint64_t)v);
    return CM_DL_OK;
}

int64_t cm_dlpack_f32_set(uint8_t* buf, size_t n, int64_t idx, double val) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(float)) return 0;
    float f = (float)val;
    memcpy(buf + (size_t)idx * sizeof(float), &f, sizeof(float));
    return 1;
}

double cm_dlpack_f32_get(const uint8_t* buf, size_t n, int64_t idx) {
    if (!buf || idx < 0 || (uint64_t)idx >= n / sizeof(float)) return 0.0;
    float f = 0.0f;
    memcpy(&f, buf + (size_t)idx * sizeof(float), sizeof(float));
    return (double)f;
}
