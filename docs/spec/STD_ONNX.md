# std/onnx: ONNX Runtime C API via POSIX dlopen, GPU Execution Providers, cascade, and audited PII redaction

Status: current
Area: spec
Covers: std/onnx/caiman.toml, std/onnx/onnx.cm, std/onnx/cm_onnx.c, std/tensor_metal/tensor_metal.cm, std/tensor_metal/cm_tensor_metal.c, std/tensor_cuda/tensor_cuda.cm, std/tensor_cuda/cm_tensor_cuda.c, prototype/tests/onnx_ffi.rs, prototype/tests/tensor_metal_ffi.rs, prototype/tests/tensor_cuda_ffi.rs

`std/onnx/` is a standalone package (`onnx`, depending on `std` and `tensor` with `shared = ["std", "tensor"]` and `caiman.lock` SHA-256 verification on `cm_onnx.c`): a program that does not import `std.onnx.onnx` has byte-identical emitted C and links no dynamic loader or ONNX Runtime symbols. An application imports it with `import std.onnx.onnx;`, lists `"onnx"` (and `"std"` / `"tensor"` when naming `RevealEntry`, `Classified`, `DlTensorHandle`, or `DeviceTensor`) in `depends` and `shared`, and declares `Foreign[Onnx]` on functions calling the FFI entry points.

Decision record: `DECISIONS.md` round 119 (`119.2`, resolving `B-732` and `B-1154` via `dlopen`-loaded ONNX Runtime with a self-contained C11 `mock_ort` harness), round 124 (`124.5`), and `docs/design/COLLECTION_OPS_CLOSURES_SDK_AND_GPU_SPEC.md` sections 5.1–5.3 (`B-2533`, `B-2534`, `B-2535`).

## 1. Dynamic library lookup and mutex-guarded `OrtEnv` cache

`cm_onnx.c` loads `OrtGetApiBase` dynamically at `onnx_session_open` / `onnx_session_open_ep` via POSIX `dlopen` / `dlsym`:

1. If `CAIMAN_ORT_LIB` is set and non-empty, only that path is opened (missing or unreadable paths fail deterministically with `OnnxError::LibraryNotFound`).
2. Otherwise, standard host paths are probed in order:
   - `/opt/homebrew/lib/libonnxruntime.dylib`
   - `/usr/local/lib/libonnxruntime.dylib`
   - `libonnxruntime.so`
   - `libonnxruntime.so.1`
   - `libonnxruntime.dylib`

Process-wide `(dl_handle, OrtApi*, OrtEnv*)` initialization, reference counting, and teardown are synchronized under a `pthread_mutex_t` (`cm_onnx_mu`) and atomic live-session tracking, eliminating `CreateEnv` initialization races across concurrent threads and riverflows while releasing `OrtEnv` and closing the `dlopen` handle cleanly (`0` LeakSanitizer leaks).

## 2. Fail-closed GPU Execution Providers (`OnnxEp`)

`enum OnnxEp` selects the execution provider explicitly (`CpuOnly` remains the default of `onnx_session_open`):

- `OnnxEp::CpuOnly` (`onnx_ep_cpu()`)
- `OnnxEp::CoreMl(enable_on_subgraphs: Bool, require_ane: Bool)` (`onnx_ep_coreml(...)`)
- `OnnxEp::Cuda(device_id: Int, vram_limit_bytes: Int)` (`onnx_ep_cuda(...)`)
- `OnnxEp::TensorRt(device_id: Int, fp16: Bool)` (`onnx_ep_tensorrt(...)` — exposes **no** `engine_cache_dir` disk persistence field)

`onnx_session_open_ep(model_path: borrow Str, ep: OnnxEp, intra_threads: Int): Result[OnnxError, OrtSession] with Foreign[Onnx]` resolves `OrtSessionOptionsAppendExecutionProvider_CoreML`, `OrtSessionOptionsAppendExecutionProvider_CUDA` / `SessionOptionsAppendExecutionProvider_CUDA_V2`, or `OrtSessionOptionsAppendExecutionProvider_TensorRT` / `SessionOptionsAppendExecutionProvider_TensorRT_V2` via `dlsym`. If the requested EP plugin symbol is missing (`OnnxError::LibraryNotFound`) or the hardware accelerator/device rejects registration (`OnnxError::ModelLoad`), session creation **fails closed** with zero silent fallback to CPU execution (`docs/design/FAILURE_MODEL.md` #15).

## 3. Handle lifecycle and errors

- `resource type OrtSession closes OnnxError { }` is a Stage-F2 foreign handle closed by `cm_onnx_session_close(void *)` once on `.close()`, `with` block exit, or cancelled riverflow unwind (`E0107` if unclosed).
- `resource type OnnxDlpackPair closes OnnxError { }` holds linear custody of the `(DlTensorHandle, DeviceTensor)` buffers across and after Stage-F3 `onnx_run_dlpack_async`. On mid-flight cancellation or timeout, `cm_onnx_dlpack_pair_close` orphans the running job slot in `O(1)` so the Stage-F3 OS worker releases the buffers only after `OrtApi::RunWithBinding` returns (`0` use-after-free).

`enum OnnxError { LibraryNotFound, ModelLoad, ShapeMismatch, RunFailed, AuditRefused, InvalidInput }` implements `Error` (`code: "onnx"`).

| Source | `OnnxError` |
| --- | --- |
| `dlopen` failure, missing `OrtGetApiBase`, incomplete `OrtApi` table, or missing requested EP plugin symbol | `LibraryNotFound` |
| `CreateSession` failure, hardware EP device rejection, or model with 0 inputs / 0 outputs | `ModelLoad` |
| Input `Bytes` / DLPack shape mismatch, output element-type mismatch, or small output buffer | `ShapeMismatch` |
| `OrtApi::Run` / `RunWithBinding` error status, Stage-F3 deadline expiry, non-finite OCR float logits, or invalid UTF-8 | `RunFailed` |
| `cls_reveal_str` refused by a full `Fail`, `DropNewest`, or `DropOldest` audit channel | `AuditRefused` |
| Empty/NUL model path, negative EP device id, non-positive deadline/shape, or private/classified raw DLPack buffer | `InvalidInput` |

## 4. Zero-copy Stage-F3 DLPack `IoBinding`, cascade arbiter, and PII gate

- **Zero-copy DLPack + GPU `IoBinding`:**
  - `onnx_run_dlpack_async(sess: borrow OrtSession, own input: DlTensorHandle, own out_buf: DeviceTensor, deadline_ms: Int): Result[OnnxError, OnnxDlpackPair] with Foreign[Onnx], Suspend, Clock` binds the underlying `DlTensorHandle` and `DeviceTensor` memory pointers directly via `CreateMemoryInfo` + `CreateTensorWithDataAsOrtValue` + `CreateIoBinding` / `BindInput` / `BindOutput` and dispatches `RunWithBinding` on the Stage-F3 blocking pool with **`0` host `malloc`/`memcpy` bounce copies** (`onnx_dlpack_bounce_copies() == 0`).
  - Callers reclaim linear ownership via `onnx_dlpack_pair_take_input` and `onnx_dlpack_pair_take_output`.
  - Passing `Classified[T]` or `ClassifiedDeviceTensor` to `onnx_run_dlpack_async` fails at compile time with **`E1401`**.
- **Host tensor inference & cascade arbiter:**
  - `onnx_run_f32` / `onnx_run_f32_into`, `onnx_run_u8` / `onnx_run_u8_into`, and `onnx_run_cascade[V: CascadeValidator]` / `onnx_run_cascade_u8[V: CascadeValidator]`.
- **Classified OCR boundary & audited PII redaction:**
  - `onnx_ocr_run_u8`, `onnx_ocr_run_ep_u8`, `onnx_ocr_run_f32`, and `onnx_ocr_run_cascade_u8` return `Result[OnnxError, Classified[Str]]` (validating float finiteness `f - f == 0.0` and `[0.0, 255.5)` range before `to_int` on float32 character logits, and keeping TensorRT disk engine serialization disabled). Passing unredacted OCR text to `print`/`log` fails with `E0406` and `disk_write` fails with `E1002`.
  - `onnx_redact_pii` records an audited `RevealEntry` via `cls_reveal_str` and returns opaque `RedactedOcrText` (`E0706` outside `std/onnx`).

## 5. Companion Hardware GPU Compute Packages (`std/tensor_metal` & `std/tensor_cuda`)

Device buffers consumed or produced by `onnx_run_dlpack_async` interoperate directly with the Layer-3 GPU compute packages built over `std/tensor`:

- **`std/tensor_metal` (`B-2533`, Apple Silicon Unified Memory & MPS):**
  - Promotes 16 KiB page-aligned `PinnedHostBuffer` allocations (`metal_pinned_alloc_aligned`) into `MTLResourceStorageModeShared` `DeviceTensor` handles with zero byte copies (`metal_tensor_from_pinned_shared`, `RN-D5-6` `bytes_copied == 0`, linear `E0102` move blocking host CPU aliasing until `metal_reclaim_pinned_shared`).
  - Dispatches non-blocking MPS kernels (`metal_matmul`, `metal_gemm_int8`, `metal_softmax`, `metal_layernorm`, `metal_conv1d`) backed by a 64-entry LRU graph plan cache, enforces `MTLResourceStorageModePrivate` + zero-fill scrub on `ClassifiedDeviceTensor`, keeps `cm_gpu_*_close < 500` instructions on mid-flight cancellation, and returns `Err(GpuError::BackendUnavailable)` cleanly on Linux when `CAIMAN_METAL_LIB` is unset.
- **`std/tensor_cuda` (`B-2534`, Stream-Ordered `cuMemAllocAsync`, `cuBLASLt` & Reactor `cuEvent` Fences):**
  - Allocates stream-ordered VRAM (`cuda_alloc_async`), enqueues async DMA (`cuda_upload_async`, `cuda_download_async`), and runs `cuda_cublaslt_gemm` (`Fp32Pedantic`, `Tf32Fast`, `Fp16AccumFp32`, `Bf16AccumFp32`, `Int8AccumInt32`) over a pre-allocated stream workspace (`8 MiB` default, `32 MiB` cap) with zero per-call VRAM allocations.
  - Verifies embedded PTX kernels (`cuda_softmax`, `cuda_layernorm`, `cuda_conv1d`) against `std/tensor_cuda/caiman.lock` (`E1502`) and runtime SHA-256 digests, polls `cuEventQuery` with an `eventfd`/pipe reactor watcher (`0` blocked shard threads), and retains cancelled/timed-out DMA slabs in a deferred reclaim ring until `cuEvent` signals (`0` DMA use-after-free).

## 6. Verification

- `std/onnx/onnx.cm`, `std/tensor_metal/tensor_metal.cm`, and `std/tensor_cuda/tensor_cuda.cm` inline `test` blocks verify pure helpers, `onnx_redact_pii`, `OnnxEp` / `CudaComputeMode` constructors, and `AuditRefused` on both interpreter and C engines.
- `prototype/tests/onnx_ffi.rs`, `prototype/tests/tensor_metal_ffi.rs`, and `prototype/tests/tensor_cuda_ffi.rs` verify plain and sanitized (`ASan+UBSan+LSan`) builds across CPU and mock GPU drivers (`mock_ort`, `mock_metal.c`, `mock_cuda.c`), fail-closed missing-EP refusal, 8-thread concurrent `OrtEnv` open/run/close stress, zero-copy `onnx_run_dlpack_async` pointer identity, mid-flight DMA cancel reclaim (`0` UAF, `< 500` closer instructions), `200` `--seed` cancellation schedules, and `E0102`/`E0107`/`E0406`/`E1002`/`E0706`/`E1401`/`E1502` compile-fail gates.
