# std/mlnn: Pure-Caiman Neural Bi-Encoder, Wide & Deep Residual Ranker, Native AdamW Training, and Standalone Export

Status: current
Area: stdlib
Covers: std/mlnn/, prototype/tests/mlnn_pkg.rs, prototype/tests/mlnn_ranker64_act.rs

`std/mlnn` teaches Caiman to encode short text into 64-byte integer vectors, rank candidates with a residual scorer (up to 16 features in v1 or 64 features with Pre-LayerNorm in v2), train both models natively with AdamW across selectable activations (`Gelu`, `LeakyRelu64`, `Relu`), and export them as signed `< 64 KB` binary bundles or self-contained C libraries without Python or ONNX Runtime.

It is a layer-2 nested standard package (`depends = ["std"]`, `shared = ["std"]`) with optional C11/NEON/AVX2 acceleration in `cm_mlnn_simd.c` (`[foreign.MlnnSimd]`, bit-exact `.cm` stand-in bodies, zero external libraries beyond `libc`/`libm`). Package limits (`std/mlnn/caiman.toml`): `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`. Per `B-2435`, `std/mlnn/*.cm` carries no `// core:` comments and leaves `std/caiman.toml` and `CORE_MAP.json` untouched.

## 1. Error Type (`std/mlnn/layers.cm`)

```
enum MlnnError {
    InvalidShape,
    InvalidParam,
    NonFinite,
    EmptyInput,
    BadHash,
    SizeLimit,
    BufferTooSmall,
}
```

`impl Error for MlnnError { code: "E_MLNN", retryable: false, personal: false }`

| Variant | When returned |
| --- | --- |
| `InvalidShape` | Weight/feature vector length mismatch, invalid `d_feat` outside `1..=16` (v1) or `1..=64` (v2), invalid activation tag outside `0..=2`, or invalid `.cmodel` magic/version/length |
| `InvalidParam` | `max_cands` outside `1..=4096`, `temp <= 0.0`, out-of-range quantized integer weights, invalid training hyperparameters, or non-C-identifier / reserved `pkg_name` |
| `NonFinite` | `NaN`, `Inf`, or `f32`-overflowing value in inputs, weights, logits, or `.cmodel` float payloads |
| `EmptyInput` | Zero non-whitespace tokens in `tokens` or `ws.n_tokens` outside `1..=12` |
| `BadHash` | `.cmodel` trailing 32-byte FIPS 180-4 SHA-256 digest mismatch |
| `SizeLimit` | Serialized or loaded `.cmodel` reaches or exceeds `65,536` bytes (`64 KB`) |
| `BufferTooSmall` | `out_i8x64` length is not `64` bytes |

## 2. Architecture & Mixed Precision

- **Dimensions**: `MLNN_MAX_TOKENS = 12`, `MLNN_MAX_TOKEN_LEN = 32`, `MLNN_VOCAB = 64` (byte hash `(c ^ (c >> 6)) & 63` with ASCII lowercase folding), `MLNN_D_CHAR = 8`, `MLNN_D_MODEL = 64`, `MLNN_N_HEADS = 4`, `MLNN_D_HEAD = 16`, `MLNN_FFN_DIM = 32`, `MLNN_MAX_FEAT_V2 = 64`.
- **Configurable Activations (`ranker64.cm`)**: `enum MlnnAct { Gelu, LeakyRelu64, Relu }` (wire tags `0`, `1`, `2`). `Gelu` uses the IEEE-754 `tanh` approximation clamped at `[-10.0, 10.0]`; `LeakyRelu64` uses `x * 0.015625` in `Float` and `x >> 6` in fixed-point `i32`; `Relu` uses `if x <= 0.0 { 0.0 } else { x }` in `Float` (preserving `NaN` for `AUD-ML03` overflow detection) and `if raw > 0 { raw } else { 0 }` in fixed-point `i32`. Both `mlnn_biencoder_act_encode` / `mlnn_train_biencoder_act_adamw` and `MlnnResRanker64` honor `MlnnAct`.
- **1D Multi-Scale Char-CNN (`layers.cm`)**: Three filter banks (`k=3` with `22` filters, `k=4` with `21` filters, `k=5` with `21` filters) -> `64` channels + max-over-time pooling per token. Convolutions use `Int16 -> Int32` fixed-point MACs (`Q_ACT=64`, `Q_WT=128`, `Q_PROD=8192`), followed by `GELU`, `LeakyReLU(1/64)`, or `ReLU`.
- **1-Block Micro-Transformer Bi-Encoder (`transformer.cm`, `ranker64.cm`)**: `Pre-LayerNorm` (`Float`, `-ffp-contract=off`) -> `Int16 -> Int32` `Q/K/V` projections -> `4 x 16-d` Multi-Head Self-Attention (`12x12` `Float` softmax) -> `O` projection + residual -> `Pre-LayerNorm` -> FFN (`64 -> 32 -> 64`) + residual -> Attention Pooling (`64 -> 1` softmax over `L`) -> L2 normalization (`1e-12` epsilon) -> symmetric `int8x64` quantization (`round(127 * v / ||v||_2)` clamped to `[-127, 127]`), directly compatible with `std/embed_int8`.
- **v1 2-Block Wide & Deep Residual Ranker (`layers.cm`)**: `d_feat in 1..=16`, `d_feat -> 32` residual block 1 -> `32 -> 16 -> 16` residual block 2 + linear Wide branch `w_wide . x + b_wide` + explicit `null_logit` + temperature-scaled softmax (`[cand_0..cand_{K-1}, p_null]`), directly compatible with `std/mlseq/conformal.cm`.
- **v2 64-Feature Pre-LN Wide & Deep Residual Ranker (`ranker64.cm`, `ranker64_train.cm`)**: Supports `d_feat in 1..=64` with selectable `MlnnAct` and `33 * d_feat + 2131` trainable parameters:
  1. Stage 0 (`d_feat -> 32`): `p0 = W0 x + b0`, `y0 = LN0(p0)`, `h0 = Act(y0)`.
  2. Stage 1 (`32 -> 32` Pre-LN residual): `y1 = LN1(h0)`, `h1 = Act(W1 y1 + b1) + h0`.
  3. Stage 2a (`32 -> 16` Pre-LN residual): `y2 = LN2(h1)`, `h2[i] = Act((W2 y2 + b2)[i]) + 0.5 * (h1[2i] + h1[2i+1])`.
  4. Stage 2b (`16 -> 16` Pre-LN residual): `y3 = LN3(h2)`, `h3 = Act(W3 y3 + b3) + h2`.
  5. Output: `deep = w_deep_out . h3 + b_deep_out`, `wide = w_wide . x + b_wide`, `z = (deep + wide) / temp`, temperature softmax with `null_logit / temp` at index `n_cands`. All `LayerNorm` blocks use `eps = 1e-5`. `MlnnRanker64Ws` pre-allocates every scratch buffer once so steady-state scoring has zero `alloc_grow`.
- **`CMNN` v2 Binary Format & AOT v2 (`cmnn_v2.cm`)**:
  - Layout (`< 65,536` bytes even at `d_feat = 64`, `0` DAE bytes):
    - `[0..16)`: `"CMNN"` magic (`4` B), `version = 2` (`4` B BE), `d_feat` (`1..=64`, `4` B BE), `act_tag` (`0..=2`, `4` B BE).
    - `[16..46720)`: Quantized Bi-Encoder tensors in exact `CMNN` v1 order (`46,704` B).
    - `[46720..48000)`: `320` Bi-Encoder big-endian IEEE-754 binary32 (`f32`) floats (`ln1_g, ln1_b, ln2_g, ln2_b, attn_pool_w`, `1,280` B).
    - `[48000 .. 48000 + (33*d_feat + 2132)*4)`: `MlnnResRanker64` big-endian IEEE-754 binary32 (`f32`) weights (`w0, b0, ln0_g, ln0_b, ln1_g, ln1_b, w1, b1, ln2_g, ln2_b, w2, b2, ln3_g, ln3_b, w3, b3, w_deep_out, b_deep_out, w_wide, b_wide, null_logit, temp`).
    - `[end-32..end)`: 32-byte FIPS 180-4 SHA-256 digest over `[0..end-32)`.
    - At `d_feat = 64`, total size is `48,000 + 4,244 * 4 + 32 = 65,008` bytes (`< 65,536` bytes).
  - Pure-Caiman integer IEEE-754 `f64 <-> f32` round-to-nearest-even codec (`float_bits` / `float_from_bits`, zero FPU discrepancies; rejects `NaN`, `Inf`, and `|x|` overflowing `f32` with `MlnnError::NonFinite`).
  - `mlnn_load_cmodel_v2` is backward-compatible with `CMNN` v1 (`ver == 1`, `d_feat in 1..=16`): delegates to `mlnn_load_cmodel` and upgrades `MlnnResRanker` into `MlnnResRanker64` (`act = MlnnAct::Gelu`, `w0 = v1.w1`, `b0 = v1.b1`, identity `ln*_g = 1.0`, `ln*_b = 0.0`, zero Stage-1 `w1 = 0.0`, `b1 = 0.0`).
  - `mlnn_emit_aot_cm_v2` emits a standalone pure-Caiman `.cm` module (`import std.num;`, zero `@foreign`, zero `Foreign[...]`, safe `(-9223372036854775807 - 1)` `i64::MIN` emission, `vec_fill` zero `alloc_grow`) embedding `float_from_bits` weights (`0` ULP diff vs `mlnn_biencoder_act_encode` and `mlnn_ranker64_score`) and exporting `@export(symbol: "<pkg_name>_encode_i8x64")` and `@export(symbol: "<pkg_name>_rank64_score")` (`AUD-ML03`: verifies all `n_cands + 1` probabilities finite before writing any byte to `out_probs_be`).
- **Optional SIMD Kernels (`cm_mlnn_simd.c`, `simd_scratch.cm`)**: `mlnn_char_cnn_pool_simd`, `mlnn_mhsa_1block_encode_simd`, and their reusable-scratch `*_simd_scratch` variants (`with Foreign[MlnnSimd]`) delegate `Int16 -> Int64` projections to ARM64 NEON (`vmull_s16`), x86_64 AVX2, or portable C11 scalar fallback, with bit-exact pure-Caiman stand-in bodies (`0 without stand-in`).

## 3. Public API Summary

| Module | Symbol | Purpose |
| --- | --- | --- |
| `layers.cm` | `mlnn_workspace_new(max_cands)` | Pre-allocates all v1 Bi-Encoder and ResRanker scratch buffers (0 post-init heap allocs) |
| `layers.cm` | `mlnn_char_cnn_pool` / `mlnn_char_cnn_pool_simd` | Multi-scale `k=3,4,5` Char-CNN + max-over-time pooling into `ws.tok_emb` |
| `layers.cm` | `mlnn_wide_deep_res2_score` | v1 2-block Wide & Deep residual FFN (`d_feat <= 16`) + `null_logit` + temperature softmax |
| `layers.cm` | `mlnn_leaky_relu64_i32` / `mlnn_gelu` / `mlnn_gelu_grad` | Deterministic `>> 6` LeakyReLU and IEEE-754 GELU + derivative |
| `transformer.cm` | `mlnn_mhsa_1block_encode` / `mlnn_mhsa_1block_encode_simd` | Pre-LN + 4x16-d MHSA + FFN + AttnPool + L2-norm + `int8x64` quantization |
| `simd_scratch.cm` | `mlnn_simd_scratch_new` / `*_simd_scratch` | Reusable byte scratch buffer for zero-alloc SIMD inference |
| `train_adamw.cm` | `mlnn_train_biencoder_adamw` | v1 analytical backprop + AdamW + warmup/cosine LR + L2 clip + InfoNCE + pruned DAE + cal early stopping |
| `train_adamw.cm` | `mlnn_train_ranker_adamw` | v1 analytical backprop + AdamW + per-`qid` ListNet (`null_logit`) + hard-conflict margin + cal early stopping |
| `export.cm` | `mlnn_sha256` | Pure-Caiman FIPS 180-4 SHA-256 (0 external crypto deps) |
| `export.cm` | `mlnn_export_cmodel` / `mlnn_load_cmodel` | `< 64 KB` binary `CMNN` v1 export/verify (`BadHash` on tamper, 0 DAE bytes) |
| `export.cm` | `mlnn_emit_aot_cm` | v1 standalone pure-Caiman `.cm` with `@export` entrypoints (`<pkg_name>_encode_i8x64`, `<pkg_name>_rank_score`) |
| `ranker64.cm` | `MlnnAct`, `mlnn_act_to_tag` / `mlnn_act_from_tag` / `mlnn_act_eval` / `mlnn_act_grad` / `mlnn_act_i32_cnn` / `mlnn_act_i32_ffn_q` | Configurable activation enum (`Gelu`, `LeakyRelu64`, `Relu`), wire tag codec, float/grad evaluators, and fixed-point CNN/FFN helpers |
| `ranker64.cm` | `mlnn_ranker64_ws_new` / `mlnn_ranker64_act` / `mlnn_ranker64_shape_ok` / `mlnn_ranker64_fin_ok` / `mlnn_ranker64_score` | 64-feature Pre-LN Wide & Deep residual ranker workspace, borrowed activation accessor, validation, and zero-`alloc_grow` forward scoring |
| `ranker64.cm` | `mlnn_biencoder_act_encode` | Full Char-CNN + 1-block MHSA `int8x64` encoding parameterized by `MlnnAct` |
| `ranker64_train.cm` | `mlnn_ranker64_param_count` / `mlnn_pack_ranker64` / `mlnn_train_ranker64_adamw` | Analytical backprop + AdamW + per-`qid` ListNet + hard-conflict margin training for `MlnnResRanker64` (`d_feat in 1..=64`, all 3 `MlnnAct` variants) |
| `ranker64_train.cm` | `mlnn_train_biencoder_act_adamw` | Analytical backprop + AdamW + InfoNCE + pruned DAE training for `MlnnBiEncoder` parameterized by `MlnnAct` |
| `cmnn_v2.cm` | `MlnnBundleV2`, `mlnn_export_cmodel_v2` / `mlnn_load_cmodel_v2` | `< 64 KB` (`65,008` B at `d_feat = 64`) binary `CMNN` v2 (`f32` floats + SHA-256) export/load with transparent `CMNN` v1 upgrade |
| `cmnn_v2.cm` | `mlnn_emit_aot_cm_v2` | Standalone pure-Caiman `.cm` with static weight tables and `@export` v2 entrypoints (`<pkg_name>_encode_i8x64`, `<pkg_name>_rank64_score`; rejects `rt_*`, `cm_runtime*`, `"main"`, and non-finite weights) |

## 4. Verification Summary

- `CAIMAN_LINT=deny caiman-proto test std/mlnn/{layers,transformer,simd_scratch,train_adamw,export,ranker64,ranker64_train,cmnn_v2}.cm --engine both --sanitize`: all tests pass on both `interp` and C (`ASan+UBSan+LSan`), `0 failed`, `0 engine diffs`, `0` lint violations.
- `caiman-proto --foreign-audit std/mlnn/layers.cm` and `std/mlnn/simd_scratch.cm`: `0 without stand-in`.
- `CAIMAN_STATS=1`: steady-state inference iterations report `alloc_grow=0` for `MlnnWorkspace`, `MlnnRanker64Ws`, `simd_scratch`, and emitted AOT v1/v2 modules.
- Finite-difference gradient checks (`prototype/tests/mlnn_pkg.rs`, `prototype/tests/mlnn_ranker64_act.rs`): analytical backprop matches central finite differences (`< 1e-5` at `eps = 1e-5`) across `Gelu`, `LeakyRelu64`, and `Relu` for both the Bi-Encoder and `MlnnResRanker64` at `d_feat in {16, 17, 24, 64}`.
- `.cmodel` size: `57,184` B (`CMNN` v1, `d_feat = 4`) and `65,008` B (`CMNN` v2, `d_feat = 64`), both `< 65,536` bytes with `0` DAE bytes; 1-bit tamper rejected with `MlnnError::BadHash`; `CMNN` v1 bundles load cleanly through `mlnn_load_cmodel_v2`.
- AOT emitted `.cm` (`mlnn_emit_aot_cm`, `mlnn_emit_aot_cm_v2`): bit-exact `interp == C (-O2 -ffp-contract=off)` freestanding `--from-mir --emit-c-lib` static archive (`lib*.a`) parity across all 3 `MlnnAct` variants, clean symbol visibility, and `ASan+UBSan+LSan` (`detect_leaks=1`) clean.
