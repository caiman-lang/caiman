# std/tensor: Zero-Copy DLPack v1.0/v0.8, Arrow C Device Data (Stage F4), GPU Adapters, and Compile-Time VRAM Safety

Status: current
Area: stdlib
Covers: std/tensor/, prototype/tests/tensor_dlpack_arrow.rs

`std/tensor/` is a Layer-2 standard package (`package = "tensor"`, depending on `std` with `shared = ["std"]`, `opaque = ["ClassifiedHostTensor"]`) delivering zero-copy tensor interchange and hardware-independent GPU resource safety with zero core language changes (`+0` keywords, `+0` error codes, `0` mandatory build-host GPU SDKs). Programs that do not import `std.tensor.*` emit byte-identical C and link no dynamic loader or tensor runtime symbols.

Applications import submodules directly (`import std.tensor.dlpack;`, `import std.tensor.arrow;`, `import std.tensor.gpu;`), declare `"tensor"` (and `"std"` when naming `Classified` / `RevealEntry`) in `depends` and `shared`, and annotate functions calling foreign entrypoints with `Foreign[DlPack]`, `Foreign[Arrow]`, or `Foreign[Gpu]` (plus `Suspend` for Stage F3 blocking waits and audited reveals).

Design authority: `docs/design/ML_TENSOR_AND_GPU_COMPUTE_SPEC.md` (Parts 3–5), `DECISIONS.md` (`103.23`, `103.24`, `116.183`, `118.64`, `118.74`, `119.1`, `119.2`), and `docs/design/FFI_DESIGN.md` (Stages F2–F4).

## 1. Vendored Headers, `caiman.lock`, and Compile-Time `_Static_assert` ABI Checks

All C11 ABI headers live under `std/tensor/vendor/` and are pinned by SHA-256 alongside `cm_dlpack.c`, `cm_arrow.c`, and `cm_gpu.c` in `std/tensor/caiman.lock` (`caiman-proto --lock-write std/tensor` / `--lock-check std/tensor`):

- `std/tensor/vendor/dlpack.h`: freestanding DLPack v1.0 (`DLPACK_MAJOR_VERSION 1`) + v0.8 ABI definitions.
- `std/tensor/vendor/arrow_c_abi.h`: freestanding Apache Arrow C Data Interface, C Stream Interface, and C Device Data Interface definitions.
- `std/tensor/vendor/cm_tensor_buf.h`: shared thread-safe C11 `<stdatomic.h>` reference-counted buffer control block (`cm_tensor_buf`, 64-byte aligned `posix_memalign`, volatile zeroization, decoupled from Caiman `rt_blocks` and arenas).
- `std/tensor/vendor/cm_{dlpack,arrow,gpu}_abi.h`: `caiman bind` contract probe headers paired with `std/tensor/{dlpack,arrow,gpu}.cbind.toml`.

Both the C11 runtime shims (`cm_dlpack.c`, `cm_arrow.c`, `cm_gpu.c`) and the `caiman bind` contracts enforce LP64 layout invariants at compile time via `_Static_assert`:

| ABI Type | Verified `sizeof` | Verified `_Alignof` | Verified Offsets / Constants |
| --- | --- | --- | --- |
| `DLDevice` | `8` | `4` | `device_type` (0), `device_id` (4), `DLPACK_MAJOR_VERSION == 1` |
| `DLDataType` | `4` | `2` | `code` (0), `bits` (1), `lanes` (2) |
| `DLTensor` | `48` | `8` | `data` (0), `device` (8), `ndim` (16), `dtype` (20), `shape` (24), `strides` (32), `byte_offset` (40) |
| `DLManagedTensor` | `64` | `8` | `dl_tensor` (0), `manager_ctx` (48), `deleter` (56) |
| `DLManagedTensorVersioned` | `80` | `8` | `version` (0), `manager_ctx` (8), `deleter` (16), `flags` (24), `dl_tensor` (32) |
| `struct ArrowSchema` | `72` | `8` | All 9 fields (`format` 0 .. `private_data` 64) |
| `struct ArrowArray` | `80` | `8` | All 10 fields (`length` 0 .. `private_data` 72) |
| `struct ArrowDeviceArray` | `128` | `8` | `array` (0), `device_id` (80), `device_type` (88), `sync_event` (96), `reserved` (104) |
| `struct ArrowDeviceArrayStream` | `48` | `8` | `device_type` (0), `get_schema` (8), `get_next` (16), `get_last_error` (24), `release` (32), `private_data` (40) |
| `CmGpuDeviceInfo` | `16` | `4` | `device_type` (0), `device_id` (4), `backend_id` (8), `supports_private_vram` (12) |

## 2. DLPack v1.0 & v0.8 Zero-Copy Module (`std/tensor/dlpack.cm`)

- **Types:** `@repr(c)` value structs `DLDevice` and `DLDataType`; Stage-F2 linear handles `DlTensorHandle` and `DlCapsule` (`closes DlPackError`, `!Send`, `E0107` if unclosed).
- **Single-Shot Consumer Ownership Transfer:**
  - `dlpack_export_v1` / `dlpack_export_v0` atomically marks a tensor exported once (`_Atomic int exported_once`) and emits a `DlCapsule` wrapping a `DLManagedTensorVersioned*` or legacy `DLManagedTensor*`. A second export fails with `Err(DlPackError::AlreadyConsumed)`.
  - `dlpack_adopt` atomically claims the producer pointer via `atomic_exchange(&cap->ptr, NULL)`. A second consume returns `Err(DlPackError::AlreadyConsumed)`. The capsule's `deleter` runs **exactly once** (either when the adopted `DlTensorHandle` closes, on validation failure inside `dlpack_adopt`, or when an unconsumed `DlCapsule` closes).
- **Inbound Boundary Validation & Safety:**
  - Enforces `version.major == 1` (v1.0), `0 <= ndim <= 16`, non-NULL `shape` when `ndim > 0`, non-negative shapes and strides, and `__builtin_mul_overflow` / `__builtin_add_overflow` byte-extent checks.
  - Enforces `DLPACK_FLAG_BITMASK_READ_ONLY`: `dlpack_mut_write_f32` and `dlpack_mut_write_i64` reject read-only tensors with `Err(DlPackError::ReadOnly)`.
  - Enforces strict CPU vs Device separation: CPU byte reads/writes (`dlpack_copy_to_bytes`, `dlpack_read_*`, `dlpack_mut_write_*`) reject non-CPU device types (`kDLCUDA=2`, `kDLVulkan=7`, `kDLMetal=8`) with `Err(DlPackError::DeviceMismatch)` without dereferencing device pointers.
- **Thread-Safe Atomic-RC Control Block:** Buffers live in 64-byte aligned C heap allocations (`cm_tensor_buf`) with `<stdatomic.h>` refcounting so foreign threads invoking `deleter` never touch Caiman `rt_blocks` or lexical arenas.

## 3. Apache Arrow C Data & C Device Data Interface (`std/tensor/arrow.cm`, Stage F4)

- **Handles:** Stage-F2 linear resources `ArrowSchema`, `ArrowArray`, `ArrowDeviceArray`, `ArrowDeviceStream` (`closes ArrowError`).
- **Single-Shot Move Semantics:** `arrow_schema_move`, `arrow_array_move`, and `arrow_device_move` transfer the C struct fields to a new handle and set the source's `.release = NULL` per the Apache Arrow C Data Interface specification. Using or moving a released handle returns `Err(ArrowError::AlreadyReleased)`, and each `release` callback fires **exactly once**.
- **Validation & 64-Byte Alignment:** Validates `offset >= 0`, `length >= 0`, `n_buffers >= 2`, valid `buffers[0] == NULL` when `null_count == 0`, and overflow-safe extent calculations. Caiman-exported buffers are always 64-byte aligned (`((uintptr_t)ptr & 63) == 0`). `arrow_array_adopt_aligned` moves already-aligned host buffers zero-copy and stages unaligned external host buffers once into a 64-byte aligned `cm_tensor_buf`.
- **Zero-Copy Numeric Compute & Stream Pull:** Supports `f32`, `f64`, `i64`, `i32`, and `u8` columns, zero-copy `arrow_array_sum_*` and `arrow_array_dot_f32`, and `ArrowDeviceStream` pulling via `arrow_stream_next` / `arrow_stream_next_opt` (`out.array.release == NULL` signals end-of-stream — `Err(ArrowError::EndOfStream)` or `None` with `arrow_stream_eof_status` returning `Ok(None)`, respecting Caiman's `E0120` no-nested-unique-Result rule; non-zero status captures `get_last_error` and returns `Err(ArrowError::StreamError)`).
- **Zero-Copy `ArrowDeviceArray` <-> `DlTensorHandle` Bridge:** `arrow_device_to_dlpack` and `arrow_device_from_dlpack` retain the shared `cm_tensor_buf` with zero byte copies (identical data pointer address) while propagating `device_type`, `device_id`, and `sync_event`.

## 4. Compile-Time VRAM Safety, Stage F2/F3, and `dlopen` GPU Adapters (`std/tensor/gpu.cm`)

- **Linear Handle Hierarchy (all `!Send` -> `E0403`, unclosed -> `E0107`):**
  - `DeviceContext`: holds atomic child refcount so the driver context survives early `ctx.close()` until the last child stream, tensor, or deferred-reclaim item finishes.
  - `DeviceStream`: atomic-RC stream surviving early `stream.close()` while batches remain in flight.
  - `DeviceTensor`: mutable idle VRAM buffer.
  - `ReadOnlyTensor`: atomic-RC immutable shared weights (`gpu_tensor_freeze`, `gpu_ro_clone`) safe across concurrent streams.
  - `PinnedHostBuffer`: page-locked host DMA buffer (non-classified only).
  - `CommandBatch`: multi-tensor builder (`gpu_batch_begin`, `gpu_batch_bind_rw`, `gpu_batch_bind_pinned`, `gpu_batch_bind_ro`, `gpu_batch_add_h2d/d2h/scale_f32/axpy_f32`, `gpu_batch_submit`).
  - `InFlightTicket`: linear handle representing in-flight asynchronous GPU work.
  - `ClassifiedDeviceTensor`: private non-host-mappable VRAM (`CM_GPU_VRAM_FLAG_PRIVATE`) with mandatory zero-on-free before allocator reuse.
- **Linear `own` Shell-Detach State Transitions (`E0102`):**
  - `gpu_upload_async`, `gpu_batch_bind_rw`, `gpu_batch_bind_pinned`, `gpu_batch_submit`, `gpu_tensor_freeze`, and `gpu_await_batch` accept `own` handles, detach their inner C buffers into the target batch/ticket, and close only the empty outer Caiman shell. Any subsequent use of a moved `DeviceTensor`, `PinnedHostBuffer`, or `CommandBatch` while GPU work is in flight fails compilation with `E0102`.
- **`O(1)` Non-Blocking `close()` / `on_unwind` & Deferred-Reclaim Queue:**
  - Every `closes:` C closer in `cm_gpu.c` is strictly `O(1)` non-blocking on the cooperative scheduler shard thread and never calls `fence_wait` or sleeps. If a fence is still unsignaled or a `ClassifiedDeviceTensor` requires zero-fill, the buffer and fence dependency are pushed onto a mutex-guarded C11 deferred-reclaim queue drained non-blockingly by `gpu_reclaim_poll()` or blockingly by `gpu_reclaim_drain(timeout_ms)`. Fence handles are destroyed only after all dependent buffers have been freed.
- **Stage F3 Blocking Fence Synchronization (`blocking: true`):**
  - `gpu_await_batch` keeps `own ticket: InFlightTicket` live across the Stage F3 wait (`_gpu_f3_await_150` / `_1500` / `_10000`) while passing only the scalar generation-tagged `ticket_id: Int` (never `borrow Handle`, obeying `E1505`).
  - F3 pool workers bind `ctx_set_current` per job, wait on the hardware/mock fence, and handle timeout or riverflow cancellation by marking the ticket slot `SLOT_ORPHANED` so VRAM stays alive until the fence completes (`0` UAF, `0` leaks).
- **`ClassifiedHostTensor` & `ClassifiedDeviceTensor` PII Safety:**
  - `unique type ClassifiedHostTensor { buf: Bytes, audit_tag: Classified[Int] }` is listed in `opaque = ["ClassifiedHostTensor"]`, enforcing `E0706` on external construction/field access, `E0406` on `print`/`log`, `E1002` on `disk_write`, and `E1401` on `==`.
  - `gpu_upload_classified` accepts only `ClassifiedHostTensor`, copies via a temporary host staging buffer scrubbed immediately with volatile zeroing (`cm_tensor_secure_zero`), and allocates private VRAM (`ClassifiedDeviceTensor`) that cannot be exported to DLPack/Arrow or public `DeviceTensor`.
  - `gpu_classified_reveal_sum_f32` gates host readout behind `cls_reveal_int` on a caller-supplied `Channel[RevealEntry]` (returning `Err(GpuError::AuditRefused)` on full `Fail`/`DropNewest`/`DropOldest` channels).
- **`dlopen` Backend Probing (`0` Mandatory Build-Host GPU SDKs):**
  - `gpu_probe_backend` and `gpu_ctx_open` dynamically load `CAIMAN_GPU_MOCK_LIB` (backend `0`), `CAIMAN_CUDA_LIB` / `libcuda.so.1` (`1`), `CAIMAN_VULKAN_LIB` / `libvulkan.so.1` / `libMoltenVK.dylib` (`2`), `Metal.framework` on macOS (`3`), `CAIMAN_GGML_LIB` (`4`), and `CAIMAN_USEARCH_LIB` / `CAIMAN_FAISS_LIB` (`5`), returning `Err(GpuError::BackendUnavailable)` on unsupported platforms or `Err(GpuError::LibraryNotFound)` when absent.

## 5. `caiman bind` Regeneration & Verification Commands

```bash
# Verify vendored headers and C shims against std/tensor/caiman.lock
caiman-proto --lock-check std/tensor

# Regenerate & run sanitized ABI probe harnesses for all three contracts
caiman-proto bind generate std/tensor/dlpack.cbind.toml --out-dir scratch/bind_dlpack
caiman-proto bind test std/tensor/dlpack.cbind.toml --sanitize
caiman-proto bind test std/tensor/arrow.cbind.toml --sanitize
caiman-proto bind test std/tensor/gpu.cbind.toml --sanitize

# Run inline package tests on both interpreter and sanitized C engines under lint=deny
CAIMAN_LINT=deny caiman-proto test std/tensor/*.cm --engine both --sanitize

# Run full Rust integration, sanitizer, compile-fail, and CAIMAN_STATS=1 suite
(cd prototype && cargo test --test tensor_dlpack_arrow)
```
