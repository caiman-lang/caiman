/* Self-contained C11 ABI & caiman bind probe header for std/tensor/dlpack.cbind.toml. */
#ifndef CAIMAN_VENDOR_CM_DLPACK_ABI_H
#define CAIMAN_VENDOR_CM_DLPACK_ABI_H

#include "dlpack.h"
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct CmBindDlBox {
    _Atomic int released;
    DLManagedTensorVersioned managed;
    int64_t shape[1];
} CmBindDlBox;

static inline __attribute__((unused)) void cm_bind_dl_deleter(DLManagedTensorVersioned* self) {
    if (!self) return;
    CmBindDlBox* box = (CmBindDlBox*)self->manager_ctx;
    if (!box) return;
    if (atomic_exchange_explicit(&box->released, 1, memory_order_acq_rel) == 0) {
        free(self->dl_tensor.data);
        self->dl_tensor.data = NULL;
        free(box);
    }
}

static inline __attribute__((unused)) DLManagedTensorVersioned* cm_bind_dlpack_alloc_1d_f32(int64_t n_elems, int32_t read_only) {
    if (n_elems < 0 || n_elems > 4096) return NULL;
    CmBindDlBox* box = (CmBindDlBox*)calloc(1u, sizeof(CmBindDlBox));
    if (!box) return NULL;
    size_t nbytes = (size_t)n_elems * sizeof(float);
    void* data = NULL;
    if (nbytes > 0u) {
        data = calloc(1u, nbytes);
        if (!data) {
            free(box);
            return NULL;
        }
    }
    atomic_init(&box->released, 0);
    box->shape[0] = n_elems;
    box->managed.version.major = DLPACK_MAJOR_VERSION;
    box->managed.version.minor = DLPACK_MINOR_VERSION;
    box->managed.manager_ctx = box;
    box->managed.deleter = cm_bind_dl_deleter;
    box->managed.flags = read_only ? DLPACK_FLAG_BITMASK_READ_ONLY : 0ULL;
    box->managed.dl_tensor.data = data;
    box->managed.dl_tensor.device.device_type = kDLCPU;
    box->managed.dl_tensor.device.device_id = 0;
    box->managed.dl_tensor.ndim = 1;
    box->managed.dl_tensor.dtype.code = (uint8_t)kDLFloat;
    box->managed.dl_tensor.dtype.bits = 32u;
    box->managed.dl_tensor.dtype.lanes = 1u;
    box->managed.dl_tensor.shape = box->shape;
    box->managed.dl_tensor.strides = NULL;
    box->managed.dl_tensor.byte_offset = 0ULL;
    return &box->managed;
}

static inline __attribute__((unused)) void cm_bind_dlpack_close(DLManagedTensorVersioned* m) {
    if (!m) return;
    if (m->deleter) m->deleter(m);
}

static inline __attribute__((unused)) int32_t cm_bind_dlpack_version_major(DLManagedTensorVersioned* m) {
    return m ? (int32_t)m->version.major : -1;
}

static inline __attribute__((unused)) int32_t cm_bind_dlpack_ndim(DLManagedTensorVersioned* m) {
    return m ? m->dl_tensor.ndim : -1;
}

static inline __attribute__((unused)) int32_t cm_bind_dlpack_is_readonly(DLManagedTensorVersioned* m) {
    return (m && (m->flags & DLPACK_FLAG_BITMASK_READ_ONLY)) ? 1 : 0;
}

static inline __attribute__((unused)) DLDevice cm_bind_dlpack_device(DLManagedTensorVersioned* m) {
    DLDevice d = { kDLCPU, 0 };
    if (m) d = m->dl_tensor.device;
    return d;
}

static inline __attribute__((unused)) DLDataType cm_bind_dlpack_dtype(DLManagedTensorVersioned* m) {
    DLDataType dt = { (uint8_t)kDLFloat, 32u, 1u };
    if (m) dt = m->dl_tensor.dtype;
    return dt;
}

#endif /* CAIMAN_VENDOR_CM_DLPACK_ABI_H */
