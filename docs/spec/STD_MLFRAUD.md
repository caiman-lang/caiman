# std/mlfraud: Pure-Caiman Zero-Alloc Streaming Antifraud Engine & Freestanding C11 ABI

Status: current
Area: stdlib
Covers: std/mlfraud/, prototype/tests/mlfraud_pkg.rs

`std/mlfraud` is a Layer-2 pure-Caiman standard package (`depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`) implementing real-time streaming antifraud primitives and an end-to-end transactional decision pipeline over pre-allocated single-slab `var Bytes` buffers (`0` post-init heap allocations, `< 50 us` fast-path latency, `< 200 us` p99, bit-exact IEEE-754 parity across the interpreter and MIR-C under `-ffp-contract=off`, and freestanding `--emit-c-lib` `.a` + `.h` export with `-lm` only).

Package lint limits (`std/mlfraud/caiman.toml`): `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`, and Sonar cognitive complexity `<= 15`. Nested Layer-2 `.cm` files carry zero `// core:` comments.

## 1. Architecture & Common 64-Byte Slab Header

Every stateful component stores its entire mutable state in one caller-owned `var Bytes` slab so Caiman's `E0113` / `R-BYT-10` / `R-VAR-3` rules and `@export` C-ABI rules (`docs/spec/STD_EXPORT_C_LIB.md`) are satisfied with zero post-init allocations. Floating-point values are serialized in big-endian IEEE-754 format through `-0.0`-canonicalizing helpers (`mf_fbits` / `mf_ffrom`, mapping `-0.0` to `+0.0` bit pattern `0`), and every float-to-int conversion goes through `mf_safe_to_int` (validating finiteness `x - x == 0.0` and explicit bounds before `to_int`).

| Slot | Byte Offset | Meaning |
| --- | --- | --- |
| 0 | 0 | Version-1 component magic (`0x4D460001 + kind * 256`, kinds `1..9`) |
| 1 | 8 | Seed / PRNG state (`0..2^62`) or calibration `n_bad` (RiskCtrl) |
| 2 | 16 | Primary dimension / width / precision / arms / win_cap (`p0`) |
| 3 | 24 | Depth / bins / buckets / d_ctx / cur_len (`p1`) |
| 4 | 32 | Window size / bucket_ms / arm stride / ring_head (`p2`) |
| 5 | 40 | Monotonic event or sequence counter (saturating at `MF_LIM = 2^62`) |
| 6 | 48 | Watermark timestamp in milliseconds (`-1` unset, `< 2^42`) |
| 7 | 56 | Fault flag (`0` valid, non-zero fails closed with `FraudErr::BadState`) |

## 2. Error Codes & FraudAction Semantics (`types.cm`)

```
enum FraudErr { BadConfig, BadState, ShapeMismatch, NonFinite, InvalidParam, CapacityFull, OutOfRange, AuditRefused }
impl Error for FraudErr { code: "E_MLFRAUD", retryable: false, personal: false }
enum FraudAction { Allow, StepUp3ds, ManualReview, Block }
```

| `FraudAction` | C-ABI Code | Spec Concept Mapping | Semantics |
| --- | --- | --- | --- |
| `Allow` | `0` | `Approve` | Confident singleton approval passing conformal risk & margin floor |
| `StepUp3ds` | `1` | `StepUp` | Confident singleton step-up authentication challenge (e.g., 3DS) |
| `ManualReview` | `2` | `AbstainReview` | Conformal abstention (`set_size != 1` or `margin < m_req`) routed to analyst review |
| `Block` | `3` | `Block` | Confident singleton hard decline |

C-ABI negative error codes (`fraud_err_code`): `-1` `BadConfig`, `-2` `BadState`, `-3` `ShapeMismatch`, `-4` `NonFinite`, `-5` `InvalidParam`, `-6` `CapacityFull`, `-7` `OutOfRange`, `-8` `AuditRefused`.

## 3. Modules & Algorithms

### 3.1 `hstree.cm` — Epoch-Stamped Streaming Half-Space Trees & Compact iForest
- **HSTree** (`hst_slab_bytes`, `hst_init_in`, `hst_new`, `hst_score_update`, `hst_score_update_be`, `hst_score_readonly`):
  - Sizing: `n_trees in 1..64`, `depth in 1..12`, `window_size in 1..262143`, `n_features in 1..64`. Default `T=25, h=8, W=256`: `204,480` B (`~204.5 KB`).
  - Layout: `80` B header + `T * (2^(h+1) - 1) * 16` B nodes. Each 16-byte node packs `Word 0 = (r_mass << 44) | (l_mass << 26) | (node_epoch << 16) | feat` (62 bits, positive) and `Word 1 = mf_fbits(split_threshold)`.
  - Lazy counter rotation across `cur_epoch = (events / W) % 1024` avoids window-flip bulk-zeroing spikes (`O(T * h)` worst case per event). Tree construction uses an explicit iterative stack (zero recursion). All `F` features are validated finite before any mass mutation.
- **Compact Isolation Forest** (`iforest_slab_bytes`, `iforest_new`, `iforest_score`):
  - Sizing: `n_trees in 1..128`, `max_depth in 1..12`, `psi in 2..4096`, `n_features in 1..64`. Explicit iterative tree build; returns $2^{-\bar{h}(x) / c(\psi)} \in (0.0, 1.0]$.

### 3.2 `sketch.cm` — Sliding-Window Conservative-Update CMS & Sliding-Window HLL++
- **Count-Min Sketch** (`cms_slab_bytes`, `cms_init_in`, `cms_new`, `cms_observe_cu`, `cms_query`):
  - Supports `CMS_MODE_4BIT` (`0`, cap `15`), `CMS_MODE_32BIT` (`1`, cap `2^32 - 1`), and `CMS_MODE_64BIT` (`2`, cap `2^62`).
  - Layout: `240` B header/scratch + `(B + 1) * 8` B bucket tags + `(B + 1)` physical buckets (`B` active + `1` spare). Every event incrementally zeros `ceil(words_per_bucket / 16)` words of the upcoming spare bucket, eliminating p999 bucket-rollover spikes, with bounded catch-up on multi-bucket time jumps and saturating conservative updates.
- **HyperLogLog++** (`hll_slab_bytes`, `hll_init_in`, `hll_new`, `hll_observe`, `hll_estimate`, `hll_estimate_ro`):
  - Precision `p in 4..14` (`m = 2^p`), `n_buckets in 1..32`. 6-bit registers packed 10 per 8-byte word (`60` bits/word).
  - Maintains a pre-merged `history_sketch` covering the `B - 1` closed active buckets plus an `est_dirty` cache flag (`O(1)` cached reads, `O(m)` single-pass merge using bit-level `2^-r` via `float_from_bits((1023 - r) << 52)`, empirical HLL++ small-range bias adjustment, and Linear Counting fallback).

### 3.3 `drift.cm` — Online Feature Drift Detector
- Entrypoints: `drift_slab_bytes`, `drift_init_in`, `drift_new`, `drift_set_baseline`, `drift_observe`, `drift_observe_be`, `drift_evaluate`, `drift_p2_quantile`.
- Per-feature (`F in 1..32`, `n_bins in 2..16`, `win_size in 8..128`):
  1. **Streaming PSI**: binary search over `n_bins - 1` quantile edges, `1e-6` floor smoothing on both baseline and observed bin proportions.
  2. **P² Streaming Quantile**: exact `O(1)` 5-marker Jain-Chlamtac estimator with parabolic interpolation and linear monotonicity fallback.
  3. **Bounded-Ring Two-Sample KS**: sorted reference buffer (`win_size` floats) + circular current ring (`win_size` floats) evaluated using a shared in-slab `win_size * 8` B scratch buffer sorted via iterative `O(N log N)` in-place heapsort (`0` heap allocations).

### 3.4 `bandit.cm` — Contextual LinUCB & Thompson Sampling
- **Contextual LinUCB** (`linucb_slab_bytes`, `linucb_init_in`, `linucb_new`, `linucb_select`, `linucb_select_be`, `linucb_update`, `linucb_update_be`):
  - Pure-Caiman dimension cap `d_ctx in 1..32` (`n_arms in 1..16`; `d > 32` returns `Err(FraudErr::BadConfig)` per `O11`). Default `A=4, d=16`: `9,600` B slab.
  - Stability guards: finiteness check before mutation, L2 feature norm clipping at `R_max = 16.0`, singularity guard `gamma = 1 + x^T v > 1e-12`, variance non-negativity floor `max(0.0, x^T v)`, per-update explicit symmetrization `0.5 * (M_ij + M_ji)`, diagonal positivity floor `1e-12`, and discounted trace ceiling `diag_cap = 10000.0 / lambda_reg`.
- **Thompson Sampling**:
  - **Beta-Bernoulli** (`ts_beta_slab_bytes`, `ts_beta_new`, `ts_beta_select`, `ts_beta_update`) and **Linear Gaussian** (`ts_lin_slab_bytes`, `ts_lin_new`, `ts_lin_select`, `ts_lin_update`).
  - Deterministic Xorshift64 + bounded Marsaglia polar normal (`iter < 64`, `0` trig calls) + Marsaglia-Tsang Gamma (`std.num` `num_ln`, `num_pow`, `sqrt`).

### 3.5 `conformal.cm` — Sliding Split Conformal Risk Control
- Entrypoints: `riskctrl_slab_bytes`, `riskctrl_init_in`, `riskctrl_new`, `riskctrl_margin_req`, `riskctrl_observe_cal`, `riskctrl_decide`, `riskctrl_decide4`, `riskctrl_decide_be`.
- Maintains an exact `O(log N)` **Dual Indexed Heap** (`max_h` + `min_h` + `ring_val` + `ring_seq` + `ring_loc`) inside the pre-allocated slab for sliding windows `win_cap in 1..4096` (`0` heap allocations, `O(1)` exact quantile read, deterministic `(score, seq)` tie-breaking, zero `O(N^2)` sorting).
- Updates $\lambda_{t+1} = \text{clamp}(\lambda_t + \eta (\alpha_{\text{risk}} - L_t), 0.01, 0.99)$, enforces the safety margin floor $m_{\text{req}} = \max(0.08, 2.5 / \text{float}(n_{\text{bad}} + 1))$, and abstains to `FraudAction::ManualReview` whenever `set_size != 1` or `margin < m_req`.

### 3.6 `pipeline.cm` — PII-Safe Transactional Antifraud Pipeline
- `fraud_hash_classified_id(id, audit, principal, object, reason, key)` (`with Suspend`): audits access to `Classified[Str]` via `std/classified` (`cls_reveal_str`), returning `Err(FraudErr::AuditRefused)` on full `Fail`/`DropNewest`/`DropOldest` audit channels and otherwise returning a keyed 62-bit entity ID via `str_hash64` without exposing raw PII. Accidental `print`/`log` of `Classified[Str]` triggers `E0406`; `disk_write` triggers `E1002`.
- Three zero-alloc stages (`<= 6` params each): `fraud_stage_stream_sketch` (`std/stream` + `std/rules` + `CMS` + `HLL++`), `fraud_extract_features` (normalization + `HSTree` + `Drift`), and `fraud_score_and_act` (`LinUCB` + `Conformal Risk Control` -> `FraudDecision`).

## 4. Freestanding `--emit-c-lib` C11 ABI (`export_abi.cm`)

Build a standalone static archive requiring only `-lm`:

```sh
caiman-proto --from-mir --emit-c-lib out_dir std/mlfraud/export_abi.cm
cc -std=c11 -O2 -ffp-contract=off -fvisibility=hidden -c out_dir/export_abi.c -o out_dir/export_abi.o
ar rcs out_dir/libmlfraud.a out_dir/export_abi.o
```

Exported C11 symbols (`out_dir/export_abi.h`):
- Lifecycle: `cm_runtime_init`, `cm_runtime_shutdown`
- Sizing & init: `cm_mlfraud_slab_bytes`, `cm_mlfraud_hst_init`, `cm_mlfraud_cms_init`, `cm_mlfraud_hll_init`, `cm_mlfraud_drift_init`, `cm_mlfraud_linucb_init`, `cm_mlfraud_riskctrl_init`
- Hot-path steps: `cm_mlfraud_hst_step`, `cm_mlfraud_cms_observe`, `cm_mlfraud_hll_step`, `cm_mlfraud_drift_step`, `cm_mlfraud_linucb_select`, `cm_mlfraud_linucb_update`, `cm_mlfraud_riskctrl_observe`, `cm_mlfraud_riskctrl_decide`

**Concurrency Contract (`O12`):** Current `--emit-c-lib` output uses single-threaded runtime state (`cm_runtime_init`/`cm_runtime_shutdown` and `var Bytes` marshaling). C11 callers MUST treat each process/runtime instance as single-threaded (one caller thread at a time per process) until thread-safe zero-copy `--emit-c-lib` runtime hardening lands (`docs/design/ML_TENSOR_AND_GPU_COMPUTE_SPEC.md` §2.5).

## 5. Verification (`prototype/tests/mlfraud_pkg.rs`)

- **T1 (`t1_inline_tests_and_edge_bounds`)**: `CAIMAN_LINT=deny` dual-engine sanitized inline tests on all 8 modules, `0` size/cognitive lint violations, forged/truncated slabs, NaN/`±Inf` state-preservation, `2^62` saturation, and discounted LinUCB stability.
- **T2 (`t2_dual_engine_parity_and_python_oracle`)**: Bit-exact parity between interpreter and MIR-C (`MIR-O0`/`MIR-O1`, `-O2 -ffp-contract=off` and sanitized `-O0`) over a 2,000-event stream plus an independent Python 3 stdlib oracle.
- **T3 (`t3_zero_post_init_alloc_caiman_stats`)**: `CAIMAN_STATS=1` at `n=10` vs `n=2,000` confirming `alloc_grow == 0`, identical `allocs` and `peak_live_bytes`, and `live == 0` on exit.
- **T4 (`t4_emit_c_lib_static_archive_sanitized_c11_driver`)**: Freestanding `libmlfraud.a` + strict C11 host driver under `-O2 -ffp-contract=off` and ASan+UBSan+LSan (`detect_leaks=1`), confirming bit-exact parity, typed negative errors, `0` leaks, and `0` UB.
- **T5 (`t5_pii_classified_compile_fail_and_audit_refused`)**: Compile-fail `E0406` (`print`/`log`) and `E1002` (`disk_write`) on `Classified[Str]` PAN, plus runtime `AuditRefused` on full `DropNewest`/`DropOldest`/`Fail` channels.
- **T6 (`t6_latency_p99_under_200us_c_o2`)**: Latency check over 2,000 events under `C -O2 -ffp-contract=off` verifying pure-Caiman mean latency and freestanding C11 per-event p99 latency `< 200 us`.
