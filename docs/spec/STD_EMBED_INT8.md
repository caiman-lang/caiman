# std/embed_int8: Hashed subword n-gram (FNV-1a) int8x64 Bi-Encoder and zero-FFI-tax C11 SIMD kernels (B-2384)

Status: current
Area: spec
Covers: std/embed_int8/caiman.toml, std/embed_int8/embed_int8.cm, std/embed_int8/cm_embed_simd.c, prototype/tests/embed_int8_ffi.rs, std/mlnn_batch/, prototype/tests/mlnn_minibatch_skip.rs

`std/embed_int8/` is a layer-2 nested package (`embed_int8`) with its own manifest (`std/embed_int8/caiman.toml`), keeping `std/caiman.toml` free of foreign declarations. It provides deterministic FNV-1a 3–5-gram subword tokenization and signed projection into 64 dimensions, symmetric `int8` quantization (`int8x64`), pure-Caiman scalar dot-product and Top-K reference functions, and zero-trampoline C11 SIMD kernels compiled directly into the same `cc` command via `[foreign.EmbedSimd]` (`header = "stdint.h"`, `c_sources = ["cm_embed_simd.c"]`, omitting `link`). Every `@foreign` declaration carries a bit-exact Caiman stand-in body so interpreter/simulator runs and C SIMD builds agree with `max_diff == 0`.

## 1. Types and public API

`enum EmbedError { InvalidDimension, InvalidCount, InvalidTopK, BufferTooSmall }` implements `Error` (`code: "embed"`, `retryable: false`, `personal: false`).

`struct TopKMatch { index: Int, score: Int }` represents one ranked corpus hit (`index` is 0-based document offset, `score` is the exact `int32` dot product).

| Item | Signature / Form | Notes |
|---|---|---|
| `embed_fnv1a_ngrams` | `(text: borrow Bytes): Vec[Int]` | 32-bit FNV-1a (`0x811c9dc5`, `0x01000193`, XOR-fold `h ^ (h >> 16)`) over 3–5-byte sliding windows; empty input gives 64 zeros, 1–2 byte inputs project as a single fallback token |
| `embed_quantize_int8x64` | `(acc: borrow Vec[Int]): Result[EmbedError, Bytes]` | Symmetric integer rounding `(abs(v) * 127 + max_abs / 2) / max_abs` into `[-127, 127]` stored as 64 signed `int8` bytes; `InvalidDimension` if `vec_len(acc) != 64` |
| `embed_encode_int8x64` | `(text: borrow Bytes): Bytes` | Convenience pipeline: `embed_fnv1a_ngrams` followed by `embed_quantize_int8x64` |
| `embed_encode_str` | `(text: borrow Str): Bytes` | UTF-8 string wrapper over `embed_encode_int8x64(bytes_from_str(text))` |
| `embed_dot64_pure` | `(a: borrow Bytes, b: borrow Bytes): Result[EmbedError, Int]` | Pure-Caiman scalar dot product (`widen(bytes_get_i8(a, i)) * widen(bytes_get_i8(b, i))`); no `Foreign` effect |
| `embed_dot64_simd` | `(a: borrow Bytes, b: borrow Bytes): Result[EmbedError, Int] with Foreign[EmbedSimd]` | SIMD-backed `int8x64` dot product (`cm_embed_dot64_simd`) with bit-exact Caiman stand-in |
| `embed_topk_pure` | `(query: borrow Bytes, corpus: borrow Bytes, n_docs: Int, k: Int): Result[EmbedError, Vec[TopKMatch]]` | Pure-Caiman Top-K retrieval; deterministic order: `score` descending, smallest `index` first on ties |
| `embed_topk_simd` | `(query: borrow Bytes, corpus: borrow Bytes, n_docs: Int, k: Int): Result[EmbedError, Vec[TopKMatch]]` with `Foreign[EmbedSimd]` | SIMD-backed Top-K retrieval (`cm_embed_topk_simd`) using an in-place min-heap in the caller's output buffers |
| `embed_batch_scores_simd` | `(query: borrow Bytes, corpus: borrow Bytes, n_docs: Int): Result[EmbedError, Vec[Int]] with Foreign[EmbedSimd]` | Computes all `n_docs` dot-product scores in a single FFI call (`cm_embed_batch_scores_simd`) |

The three raw `@foreign` shims (`em_dot64_raw`, `em_topk_raw`, `em_batch_scores_raw`) remain private and unexposed in `std/embed_int8/caiman.toml`. `caiman-proto --foreign-audit std/embed_int8/embed_int8.cm` reports `3 declarations, 0 without stand-in`.

## 2. C11 SIMD kernel (`std/embed_int8/cm_embed_simd.c`)

`cm_embed_simd.c` compiles directly in the program's `cc` invocation (Stage F1 `c_sources`, no dynamic library lookup or trampoline):

- **ARM64 NEON** (`#if defined(__ARM_NEON) || defined(__aarch64__)` with `<arm_neon.h>`): loads 16 `int8` lanes at a time with `vld1q_s8`, widens/multiplies with `vmull_s8(vget_low_s8(...))` / `vmull_s8(vget_high_s8(...))`, accumulates into `int32x4_t` with `vpadalq_s16`, and horizontally reduces via `vaddvq_s32`.
- **x86_64 AVX2** (`#elif defined(__AVX2__)` with `<immintrin.h>`): loads 16 bytes with `_mm_loadu_si128`, sign-extends to `int16` via `_mm256_cvtepi8_epi16`, multiplies and pairwise-adds into `int32` via `_mm256_madd_epi16` (avoiding unsigned/signed `-128 * -128` saturation), accumulates with `_mm256_add_epi32`, and horizontally reduces to scalar `int32_t`.
- **Portable C11 scalar fallback** (`#else`) and explicit scalar reference functions (`cm_embed_dot64_scalar`, `cm_embed_topk_scalar`) for differential testing.

All functions allocate no heap memory, hold no global mutable state, guard against `NULL`, short/misaligned buffers, and `size_t` multiplication overflow, and encode Top-K indices/scores in big-endian byte order into caller `var Bytes` buffers (`out_idx`, `out_scores`) matching Caiman's `bytes_get_i64` / `bytes_get_i32`.

Error codes returned by the raw C shims:

- `cm_embed_dot64_simd` / `cm_embed_dot64_scalar`: `-2147483648` (`-0x80000000`) when `a == NULL`, `b == NULL`, `an != 64`, or `bn != 64` (valid `int8x64` dot products lie strictly within `[-1048576, +1048576]`, so `-1` is a valid score).
- `cm_embed_topk_simd` / `cm_embed_topk_scalar` / `cm_embed_batch_scores_simd`: `-1` (`InvalidDimension`), `-2` (`InvalidCount`), `-3` (`InvalidTopK`), `-4` (`BufferTooSmall`).

## 3. Verification and throughput

`prototype/tests/embed_int8_ffi.rs` and `std/embed_int8/embed_int8.cm` verify:

1. **Both-engine package suite**: `caiman-proto test std/embed_int8/embed_int8.cm` passes all 4 unit tests on `interp+c` with `0 engine diffs` and `CAIMAN_LINT=deny`.
2. **Sanitizer cleanliness**: `caiman-proto test --sanitize std/embed_int8/embed_int8.cm`, `prototype/tests/embed_int8_ffi/app/main.cm` under `--run-c`, and a standalone C11 test driver compiled with `-O0 -g -fsanitize=address,undefined -fno-sanitize-recover=all` and `ASAN_OPTIONS=detect_leaks=1` (via Homebrew LLVM `tools/macos/bin/cc` on macOS) pass with 0 ASan/UBSan/LSan findings.
3. **Differential bit-exactness (`max_diff == 0`)**: interpreter, `-O2` C SIMD, sanitized C, and C11 scalar agree identically across 1,000+ randomized `int8x64` pairs, extremes (`-128`, `-1`, `127`), empty and `< 3`-byte inputs, UTF-8 text, `batch = 1` and `batch = 512` / `1024` Top-K workloads, tie-breaking, and invalid buffer lengths.
4. **`-O2` benchmark rows**: `caiman-proto bench std/embed_int8/embed_int8.cm` (`CAIMAN_CFLAGS="-O2"`) records `_em_bench_single` (`batch = 1`: `78.1 ns`, `2.0 allocs`) and `_em_bench_batch` (`batch = 256, k = 8`: `12.6k ns` including per-iteration corpus setup, `6.0 allocs`).

## 4. Residual FNV-1a + Neural Bi-Encoder Bridge (`std/mlnn_batch`)

`std/mlnn_batch/` (`B-2489`) bridges `std/embed_int8` and `std/mlnn` with a layer-3 package (`depends = ["std", "mlnn", "embed_int8"]`, `shared = ["std", "mlnn", "embed_int8"]`, `exposes = ["*"]`) that pairs mini-batch neural bi-encoder training with a learned residual skip connection over FNV-1a 3–5-gram embeddings.

### 4.1 Package layout and foreign contract

- **Manifest & lockfile**: `std/mlnn_batch/caiman.toml` declares `[foreign.MlnnBatchSimd]` (`header = "stdint.h"`, `c_sources = ["cm_mlnn_batch_simd.c"]`, omitting `link`) and enforces `[limits]` (`max_exposed = 120`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`) under `CAIMAN_LINT=deny`. `std/mlnn_batch/caiman.lock` pins `cm_mlnn_batch_simd.c` and `vendor/cm_mlnn_batch_simd.h`.
- **No `// core:` comments**: `std/mlnn_batch/*.cm` omits `// core:` markers so `std/caiman.toml` and `CORE_MAP.json` stay untouched.
- **Bit-exact stand-ins**: every `@foreign` declaration in `std/mlnn_batch/minibatch.cm` carries a bit-exact pure-Caiman stand-in body (`caiman-proto --foreign-audit std/mlnn_batch/minibatch.cm` reports `0 without stand-in`).

### 4.2 Mini-batch SIMD training (`std/mlnn_batch/minibatch.cm`)

- **Batching & slab**: `MlnnBatchTrainCfg` enforces `batch_size` in `16..=64` (`MB_MIN_BATCH = 16`, `MB_MAX_BATCH = 64`), positive `lr`/`tau`, and finite hyperparameters (`InvalidParam` / `NonFinite` otherwise). `mlnn_batch_slab_new` and `mlnn_batch_workspace_new` pre-allocate a reusable flat `Bytes` slab and `MlnnBatchWorkspace`.
- **IEEE-754 parity (`-ffp-contract=off`)**: `cm_mlnn_batch_simd.c` implements ARM64 NEON, x86_64 AVX2, and portable C11 scalar kernels for batched forward projections, InfoNCE + hard-negative backward passes, and AdamW parameter updates (`mlnn_batch_gemm_f64_simd`, `mlnn_batch_loss_grad_core`, `mlnn_batch_loss_grad`, `mlnn_batch_adamw_step_simd`, `mlnn_batch_train_core_ws`, `mlnn_batch_train_biencoder_adamw_ws`, `mlnn_batch_train_biencoder_adamw`). Disabling FMA contraction (`-ffp-contract=off`) keeps interpreter, scalar C, and SIMD C bit-identical (`0` ULP difference).
- **Throughput target**: compiled with C via `cc -O2 -ffp-contract=off` at `batch_size = 32`, mini-batch training sustains `>= 2,000` triplets/s (`prototype/tests/mlnn_minibatch_skip.rs`).

### 4.3 Zero-alloc residual skip gate (`std/mlnn_batch/skip_fnv1a.cm`)

`MlnnSkipBiEncoder` wraps a validated `MlnnBiEncoder` with 64 learned residual gates `alpha: Vec[Float]` and pre-allocated scratch buffers (`fnv_acc: Vec[Int]`, `fnv_norm: Vec[Float]`):

- **Cold-start FNV-1a equivalence**: `mlnn_skip_from_base` initializes `alpha = [0.0; 64]`. Each encode computes the 3–5-gram FNV-1a projection (`v_fnv_norm = L2Norm(fnv_acc)`), the neural pooled representation (`v_neural_norm = L2Norm(ws.pooled)`), and the hybrid vector `v_hybrid = L2Norm(v_fnv_norm + alpha * v_neural_norm)` quantized symmetrically to `int8x64` (`clamp(round(127 * v_hybrid), -127, 127)`). At `alpha == 0.0`, `mlnn_skip_encode_i8x64_into` and `mlnn_skip_encode_i8x64_simd_into` match `mlnn_fnv1a_l2_encode_i8x64_into` across all 64 bytes, while `mlnn_skip_fnv1a_quantize_into` matches `embed_encode_int8x64` byte-for-byte.
- **Direct `std/embed_int8` Top-K search**: `int8x64` outputs feed directly into `embed_topk_simd_into` (also exposed via `mlnn_skip_topk_simd_into`), keeping cosine dot-product retrieval in `std/embed_int8`'s zero-trampoline SIMD kernel.
- **Zero steady-state heap allocations**: both `mlnn_skip_encode_i8x64_into` and `mlnn_skip_encode_i8x64_simd_into` reuse caller-owned `MlnnWorkspace`, `scratch` (`mlnn_simd_scratch_new`), and `out_i8x64` buffers with `CAIMAN_STATS=1` reporting `alloc_grow == 0` and constant `allocs`/`live`/`peak_live_bytes` across `n = 5` vs `n = 2,000` calls.
- **Skip-gate training**: `mlnn_skip_batch_loss_grad`, `mlnn_batch_train_skip_biencoder_adamw_ws`, and `mlnn_batch_train_skip_biencoder_adamw` precompute L2-normalized FNV-1a vectors and train `theta` (`23,512` floats) jointly with `alpha` (`64` floats, total `MB_THETA_SKIP = 23,576`).

### 4.4 `< 64 KB` SHA-256 signed `CMBS` bundle

`mlnn_skip_export_bundle` and `mlnn_skip_load_bundle` serialize and verify `MlnnSkipBiEncoder` in a fixed `49,824`-byte (`< 65,536` bytes, `0` DAE bytes) big-endian binary format:

| Offset | Bytes | Field |
|---|---|---|
| `0..4` | 4 | ASCII magic `"CMBS"` |
| `4..8` | 4 | Format version `1` (`u32` BE) |
| `8..12` | 4 | Residual gate dimension `64` (`u32` BE) |
| `12..16` | 4 | `use_gelu` flag (`0` or `1`, `u32` BE) |
| `16..49280` | 49,264 | Base `MlnnBiEncoder` weights matching `std/mlnn/export.cm` (`0` DAE bytes) |
| `49280..49792` | 512 | `alpha` residual gates (`64` IEEE-754 `f64` BE) |
| `49792..49824` | 32 | Trailing FIPS 180-4 SHA-256 digest over bytes `0..49792` (`mlnn_sha256`) |

On load, `mlnn_skip_load_bundle` rejects any length `!= 49,824` with `MlnnError::InvalidShape`, verifies the SHA-256 digest before parsing header or float payloads (`MlnnError::BadHash` on any 1-byte tamper in header, weights, `alpha`, or digest), checks magic/version/`alpha_dim`/`use_gelu` (`InvalidShape`), and rejects any non-finite float with `MlnnError::NonFinite`.
