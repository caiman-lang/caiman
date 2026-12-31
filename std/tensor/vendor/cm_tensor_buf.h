/* Shared thread-safe atomic-RC tensor buffer control block for std/tensor (DLPack + Arrow + GPU).
 * Uses 64-byte aligned C heap allocations and C11 <stdatomic.h> refcounts exclusively; NEVER holds
 * Caiman rt_blocks or lexical arena pointers across async/foreign callbacks.
 */
#ifndef CAIMAN_VENDOR_CM_TENSOR_BUF_H
#define CAIMAN_VENDOR_CM_TENSOR_BUF_H

#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define CM_TBUF_ALIGN 64u
#define CM_TBUF_FLAG_READ_ONLY (1u << 0u)
#define CM_TBUF_FLAG_CLASSIFIED (1u << 1u)
#define CM_TBUF_FLAG_EXTERNAL (1u << 2u)
#define CM_TBUF_FLAG_ZERO_ON_FREE (1u << 3u)
#define CM_TBUF_FLAG_DEVICE_STUB (1u << 4u)

typedef void (*cm_tensor_buf_free_fn)(void* ctx, void* data, size_t nbytes);

typedef struct cm_tensor_buf {
    _Atomic int refcnt;
    void* data;
    size_t nbytes;
    int32_t device_type;
    int32_t device_id;
    void* sync_event;
    uint32_t flags;
    cm_tensor_buf_free_fn ext_free;
    void* ext_ctx;
} cm_tensor_buf;

static inline __attribute__((unused)) void cm_tensor_secure_zero(void* ptr, size_t n) {
    if (!ptr || n == 0u) return;
    volatile uint8_t* p = (volatile uint8_t*)ptr;
    for (size_t i = 0u; i < n; i++) {
        p[i] = 0u;
    }
}

static inline __attribute__((unused)) void* cm_tensor_alloc_aligned64(size_t nbytes) {
    size_t alloc_sz = nbytes > 0u ? nbytes : CM_TBUF_ALIGN;
    void* ptr = NULL;
    if (posix_memalign(&ptr, CM_TBUF_ALIGN, alloc_sz) != 0 || !ptr) {
        return NULL;
    }
    memset(ptr, 0, alloc_sz);
    return ptr;
}

static inline __attribute__((unused)) cm_tensor_buf* cm_tensor_buf_alloc_host(size_t nbytes, uint32_t flags) {
    cm_tensor_buf* b = (cm_tensor_buf*)calloc(1u, sizeof(cm_tensor_buf));
    if (!b) return NULL;
    void* ptr = cm_tensor_alloc_aligned64(nbytes);
    if (!ptr) {
        free(b);
        return NULL;
    }
    atomic_init(&b->refcnt, 1);
    b->data = ptr;
    b->nbytes = nbytes;
    b->device_type = 1; /* kDLCPU / ARROW_DEVICE_CPU */
    b->device_id = 0;
    b->sync_event = NULL;
    b->flags = flags;
    b->ext_free = NULL;
    b->ext_ctx = NULL;
    return b;
}

static inline __attribute__((unused)) cm_tensor_buf* cm_tensor_buf_wrap_external(
    void* data,
    size_t nbytes,
    int32_t device_type,
    int32_t device_id,
    void* sync_event,
    uint32_t flags,
    cm_tensor_buf_free_fn ext_free,
    void* ext_ctx
) {
    cm_tensor_buf* b = (cm_tensor_buf*)calloc(1u, sizeof(cm_tensor_buf));
    if (!b) return NULL;
    atomic_init(&b->refcnt, 1);
    b->data = data;
    b->nbytes = nbytes;
    b->device_type = device_type;
    b->device_id = device_id;
    b->sync_event = sync_event;
    b->flags = flags | CM_TBUF_FLAG_EXTERNAL;
    b->ext_free = ext_free;
    b->ext_ctx = ext_ctx;
    return b;
}

static inline __attribute__((unused)) cm_tensor_buf* cm_tensor_buf_retain(cm_tensor_buf* b) {
    if (!b) return NULL;
    atomic_fetch_add_explicit(&b->refcnt, 1, memory_order_relaxed);
    return b;
}

static inline __attribute__((unused)) void cm_tensor_buf_release(cm_tensor_buf* b) {
    if (!b) return;
    if (atomic_fetch_sub_explicit(&b->refcnt, 1, memory_order_acq_rel) == 1) {
        if ((b->flags & (CM_TBUF_FLAG_ZERO_ON_FREE | CM_TBUF_FLAG_CLASSIFIED)) &&
            b->device_type == 1 && !(b->flags & CM_TBUF_FLAG_DEVICE_STUB)) {
            cm_tensor_secure_zero(b->data, b->nbytes);
        }
        if (b->flags & CM_TBUF_FLAG_EXTERNAL) {
            if (b->ext_free) {
                b->ext_free(b->ext_ctx, b->data, b->nbytes);
            }
        } else if (b->data && !(b->flags & CM_TBUF_FLAG_DEVICE_STUB)) {
            free(b->data);
        }
        b->data = NULL;
        free(b);
    }
}

/* Cross-module zero-copy bridge hooks implemented in cm_dlpack.c and called by cm_arrow.c. */
void* cm_dlpack_from_tensor_buf(
    cm_tensor_buf* buf,
    int32_t ndim,
    const int64_t* shape,
    uint8_t dtype_code,
    uint8_t dtype_bits,
    uint16_t dtype_lanes,
    uint64_t byte_offset,
    uint64_t dl_flags
);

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
);

#endif /* CAIMAN_VENDOR_CM_TENSOR_BUF_H */
