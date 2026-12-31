# ML, Tensor, GPU Compute & Real-Time Antifraud Specification

Status: draft
Area: stdlib
Covers: docs/design/FFI_DESIGN.md, docs/spec/STD_MLNN.md, docs/spec/STD_MLSCORE.md, docs/spec/STD_ONNX.md, docs/spec/STD_EXPORT_C_LIB.md, docs/spec/STD_CLASSIFIED.md, std/mlnn/, std/onnx/, std/mlscore.cm, std/stream.cm, std/rules.cm, std/classified.cm

---

## Executive Summary

**Authority & Precedence:** `DECISIONS.md` (`103.23`, `103.24`, `116.183`, `118.64`, `118.72`, `119.1`, `119.2`, `119.3`) and `docs/design/ARCHITECTURE.md` (`G1`–`G8`) govern all architectural choices in this specification.

Caiman's ML, Tensor, GPU Compute, and Real-Time Antifraud architecture is governed by a strict two-axis boundary:

1. **CPU-resident classical ML, sequence decoding, streaming antifraud (`std/mlfraud`), and compact quantized neural inference** belong in **Pure Caiman** (or **Pure Caiman + C11 Stage-F1 SIMD** with bit-exact `.cm` stand-in bodies), executing with `0` post-init heap allocations, bit-identical IEEE-754 parity under `-ffp-contract=off`, full `G1`–`G7` enforcement, and zero-dependency portability to `--emit-c-lib` static `.a` + `.h` targets (`DECISIONS 119.1`, `119.3`).
2. **High-arithmetic-intensity dense GEMM, large deep transformers, large-scale ANN indexes, industrial MILP/LP solvers, and GPU-accelerated tensor graphs (`std/tensor` = `std/dlpack` + `std/arrow` + `std/gpu`)** belong behind **Hybrid Caiman Routing + FFI (`Stage F2/F3`)** or **Native Engines via `caiman bind` + Arrow/DLPack (`Stage F4`, post-v1 `G8`)** (`DECISIONS 103.23`, `103.24`, `119.2`).

Under `DECISIONS 119.1`, GPU codegen targets (`@gpu` / `target(gpu)`), deep N-D shape-indexed tensor types, and general autodiff remain post-v1 core compiler work. This specification defines the complete **zero-core-cost** architecture requiring **`+0` keywords, `+0` contextual words, `+0` error codes, `+0` new checker rules, `+0` Python runtime dependencies, and `0` mandatory build-host GPU SDKs**, while directly resolving all adversarial findings from source audits of the existing ML stack (`std/mlnn/`, `std/onnx/`, `std/mlscore.cm`, `std/mltrees/`, `std/mlseq/`, `std/mltrain/`, `std/embed_int8/`, `--emit-c-lib`, and `runtime/`).

---

## Part 1 — Taxonomy & Quantitative Decision Matrix (58 ML/AI Algorithm Families)

### 1.1 Quantitative Placement Laws (`L1`–`L6`)

Every algorithm family is placed using six measurable laws derived from `docs/design/ARCHITECTURE.md` (`G1`–`G8`), `docs/design/FFI_DESIGN.md` (`Stages F1–F4`), `docs/design/SIMPLICITY_DOCTRINE.md`, and `DECISIONS 103.23 / 103.24 / 119.1–119.3`:

| Law | Metric | `Pure Caiman` (`PC`) | `Pure Caiman + C11 SIMD (Stage F1)` (`PC+SIMD`) | `Hybrid Caiman Routing + FFI (Stage F2/F3)` (`Hybrid+FFI`) | `Native Engine via caiman bind + F4 (Post-v1 G8)` (`Native+F4`) |
|---|---|---|---|---|---|
| **L1. Per-Event Latency** | $T_{\text{infer}}$ (p99) vs dispatch tax | **$T_{\text{infer}} < 200\text{ us}$** (hot path $< 50\text{ us}$); `0` context switches, `0` FFI copy | **$0.08\text{ us} \le T_{\text{infer}} < 250\text{ us}$** where SIMD MACs $\ge 64$ amortize ~5–15 ns F1 call overhead | **$200\text{ us} \le T_{\text{infer}} \le 50\text{ ms}$**; F3 pool dispatch (~5–25 us + `Suspend`) prevents shard starvation | **$T_{\text{infer}} \ge 1\text{ ms}$** or batch $B \ge 32$; amortizes ~10–100 us GPU launch + F4 descriptor handoff |
| **L2. Post-Init Alloc & Footprint** | Heap allocs/event; per-shard RAM | **`0` allocs post-init** (`alloc_grow == 0`); state $\le 64\text{ MiB}$ (`se_bytes_ceiling <= 256 MiB`, `.cmodel < 64 KB`) | **`0` allocs post-init** when caller pre-allocates `var Bytes` (`std/embed_int8`, `std/mlnn` pure pass); weights $\le 16\text{ MiB}$ | Model weights **$16\text{ MiB}\text{–}2\text{ GiB}$** or solver heap outside `rt_bytes`, owned by Stage-F2 `resource type` (`dlopen`) | Weights/KV/index **$> 256\text{ MiB}$** (`> RT_BYTES_MAX`) or VRAM-resident tensors |
| **L3. Arithmetic Intensity & Branching** | $I = \frac{\text{FLOPs}}{\text{Bytes}_{\text{moved}}}$, warp divergence | **$I < 4\text{ FLOP/byte}$** or branchy/hash/sketch/tree/trellis workloads; cache-resident scalar CPU wins (`D11`) | **$2 \le I < 16\text{ FLOP/byte}$**; regular contiguous `int8`/`int16` dot products & small matvecs ($d \le 128$) | **$I \ge 8\text{ FLOP/byte}$** with $10^5\text{–}10^8$ FLOPs/sample on CPU (`ONNX Runtime`, `HiGHS`, `USearch`, `GGML` CPU) | **$I \ge 16\text{ FLOP/byte}$** and **$> 10^8\text{ FLOPs/batch}$** (large GEMM, Conv2D, FlashAttention, GPU ANN) |
| **L4. Statefulness & Shard Isolation (`G2`, `G7`)** | Mutable state scope & cooperative yield | Shard-local `var Bytes` / `unique type` (`G2` race-free); bounded $O(1)$/$O(\text{depth})$ steps without `Suspend` | Stateless C11 kernels (`0` mutable global state, `reason:` verified) over shard-owned `borrow`/`var Bytes` | Shared thread-safe/worker-isolated C handles (`F2` `!Send` per shard, or `F3` `blocking: true` + `deadline:`) | Multi-stream GPU device handles & pinned host/device memory rings (`F4` Arrow/DLPack) |
| **L5. `--emit-c-lib` Portability (`119.3`)** | Standalone `.a` + `.h` dependencies | **100% freestanding C11** (`libc`/`libm` `-lm` only); zero external libraries | **Freestanding C11** when package `c_sources` compile directly in `cc` (`0` `.so`/`.dylib` links) | **Not standalone-portable**: requires host `dlopen` (`.so`/`.dylib`) or F3 blocking runtime pool | **Not standalone-portable**: requires CUDA/Metal/Vulkan driver, `caiman bind`, and F4 runtime |
| **L6. Determinism & Parity (`-ffp-contract=off`)** | Interpreter vs MIR-C vs host C bit-parity | **Bit-exact (`0` ULP diff)** on margins/trees/sketches; $\le 4\text{ ULP}$ on `std/num` exp/ln/tanh; `-ffp-contract=off` mandatory | **Bit-exact (`0` diff)** against `.cm` stand-in body (`caiman-proto --foreign-audit`: `0 without stand-in`) | **Bounded tolerance** (`1e-5` to `1e-3`); vendor runtimes use FMA/parallel reductions; gated by Caiman `Conformal`/`Rules` | **Hardware-dependent non-bit-exact** (GPU parallel reduction non-associativity, TF32/BF16/FP16) |

**Language & Compiler Guardrails Applied Across All Tiers:**
- **Zero syntax or error expansion (`docs/design/SIMPLICITY_DOCTRINE.md`)**: `+0` keywords (30/35), `+0` contextual words (13, cap 10; recorded debt), `+0` error codes (99/120), `+0` calculus words (`docs/spec/CORE_CALCULUS.md`; verified against `tools/complexity_ratchet.py` and `docs/reviews/PRE_V01_CROSS_PROTOCOL_INVARIANT_AUDIT.md`).
- **Zero-panic contract (`G4`)**: every invalid shape, `NaN`/`Inf`, overflow, or capacity limit returns `Result[ErrEnum, T]` or a typed status code—never calling `to_int` on unvalidated floats (`rt_f_to_int` aborts on `NaN`/`Inf`/out-of-range) and never indexing unchecked user-constructed shapes.
- **PII isolation (`G5`, `docs/spec/STD_CLASSIFIED.md`)**: sensitive identifiers (`pan`, `ssn`, `account_str`) remain `Classified[T]` (`std/classified.cm`), triggering `E0406`/`E1002` on accidental logging/disk writes; ML features consume only keyed hashes or numeric projections.
- **No FMA contraction (`B-1012`)**: all Pure Caiman floating-point targets compile with `-ffp-contract=off` and `#pragma STDC FP_CONTRACT OFF`.

### 1.2 Complete 58-Family Placement Matrix Across All 10 Domains

*Abbreviations:* **AI** = Arithmetic Intensity (`FLOP/byte`); **Verdict**: `PC` = Pure Caiman, `PC+SIMD` = Pure Caiman + C11 Stage-F1 SIMD, `Hybrid+FFI` = Hybrid Caiman Routing + Stage F2/F3 FFI, `Native+F4` = Native Engine via `caiman bind` + Stage F4 (post-v1 `G8`).

| # | (a) Domain | (b) Algorithm Family | (c) Compute Profile (FLOPs/sample, Memory, Control, State) | (d) Verdict | (e) Existing / Target Module | (f) Measurable Boundary Criterion |
|---|---|---|---|---|---|---|
| 1 | **Tabular** | Linear / Ridge / Lasso / Logistic / Softmax GLM | $2F \cdot K$ FLOPs ($< 10^4$); $< 1\text{ MB}$; dense 1D dot; stateless infer | `PC` | `std/mlscore` (`kind linear`), `std/mltrain` (`lbfgs`, `adagrad`, `ftrl`) | $< 5\text{ us}$ ($F \le 1024$); $\le 128\text{ MiB}$ (`2^24` limit); AI $\approx 0.25$; 0-bit parity; `--emit-c-lib` ok |
| 2 | **Tabular** | GBDT Inference (XGBoost / LightGBM / CatBoost trees) | $T \cdot D$ comparisons ($10^2\text{–}10^4$); $100\text{ KB–}16\text{ MB}$; highly branchy; stateless | `PC` | `std/mlscore` (`kind trees`, `compare f32/f64`), `std/mltrees` (`gbdt_train`) | $< 40\text{ us}$ ($T \le 500, D \le 8$); $\le 16\text{ MB}$ ($2^{20}$ nodes); AI $< 0.1$; 0-bit parity; `--emit-c-lib` ok |
| 3 | **Tabular** | Random Forest / ExtraTrees (CART + OOB) | $T \cdot D$ comparisons ($10^2\text{–}10^4$); $< 16\text{ MB}$; branchy pointer walk; stateless | `PC` | `std/mlscore`, `std/mltrees` (`rf_train_oob`, `grouped_oof_rf_stack`) | $< 35\text{ us}$; 8 B/node packed (`std/mlscore`); AI $< 0.1$; 0-bit parity; `--emit-c-lib` ok |
| 4 | **Tabular** | Post-hoc Calibration (Platt / Isotonic / Temperature) | $1\text{–}32$ FLOPs (1 sigmoid or binary search on $\le 1024$ bins); $< 16\text{ KB}$; stateless | `PC` | `std/num` (`num_sigmoid`), `std/mlseq/conformal`, `std/mlfraud` | $< 0.5\text{ us}$; $< 16\text{ KB}$; 0 allocs; $\le 4\text{ ULP}$ parity; `--emit-c-lib` ok |
| 5 | **Tabular** | Naive Bayes / Categorical Likelihood Ratio Scorer | $F$ table lookups + log-sum ($< 10^3$ FLOPs); $< 512\text{ KB}$; table-driven; stateless | `PC` | `std/mlscore` / `std/mlfraud` | $< 2\text{ us}$; $< 512\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 6 | **Tabular** | TabNet / FT-Transformer / SAINT (Tabular Attention) | $10^6\text{–}10^8$ FLOPs; $5\text{–}200\text{ MB}$; dense GEMM + attention; stateless | `Hybrid+FFI` | `std/onnx` (ONNX Runtime F2/F3) | $0.5\text{–}10\text{ ms}$; $> 5\text{ MB}$; AI $> 16$; non-bit-exact FMA; no `--emit-c-lib` |
| 7 | **Tabular** | TabPFN / In-Context Tabular Foundation Models | $10^9\text{–}10^{10}$ FLOPs (context attention over $N \le 10\text{k}$ rows); $100\text{ MB–}2\text{ GB}$; stateless | `Native+F4` | `std/tensor` + `caiman bind` + CUDA/Metal (post-v1 `G8`) | $> 10\text{ ms}$; $> 256\text{ MB}$; AI $> 64$; requires F4 Arrow/DLPack batching |
| 8 | **Ranking** | Pointwise Logistic / Pegasos SVM Scorer | $2F$ FLOPs ($< 4096$); $< 64\text{ KB}$; linear scan; stateless | `PC` | `std/mlscore`, `std/mltrain` (`pegasos`, `lbfgs_train_pointwise`) | $< 2\text{ us}$; $< 64\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 9 | **Ranking** | Pairwise RankNet & Listwise ListNet (Linear / MLP2) | $O(K \cdot d_{\text{in}} \cdot d_h)$ ($10^3\text{–}10^5$ FLOPs); $< 256\text{ KB}$; dense small matvec; stateless | `PC` | `std/mlseq/rankers` (`mlseq_mlp2_score`), `std/mltrain` (`lbfgs_train_ranknet/listnet`) | $< 25\text{ us}$ ($K \le 64, d \le 64$); $< 256\text{ KB}$; AI $1\text{–}4$; 0-bit parity; `--emit-c-lib` ok |
| 10 | **Ranking** | Wide-and-Deep Residual Ranker (`d <= 16`, 2-block ResNet) | $K \cdot (\sim 3000)$ FLOPs ($K \le 4096$); $< 64\text{ KB}$ `.cmodel`; small dense + `num_exp`; stateless | `PC` | `std/mlnn/layers` (`mlnn_wide_deep_res2_score`), `std/mlseq/rankers` | $< 15\text{ us}$ ($K \le 32$); $< 64\text{ KB}$; 0 allocs; $\le 4\text{ ULP}$ parity; `--emit-c-lib` ok |
| 11 | **Ranking** | Order-2 Factorization Machine (FM2, $k \le 16$) | $O(k \cdot d)$ ($< 10^4$ FLOPs); $< 256\text{ KB}$; linear pass; stateless | `PC` | `std/mlseq/rankers` (`mlseq_fm2_score`), `std/mltrain` (`fm_train`) | $< 5\text{ us}$ ($d \le 256, k \le 16$); 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 12 | **Ranking** | LambdaMART GBDT Ranker (`NDCG@k`) | $K \cdot T \cdot D$ comparisons ($10^3\text{–}10^5$); $< 8\text{ MB}$; branchy trees; stateless | `PC` | `std/mltrees` (`lambdamart_train`, `trees_score_row`), `std/mlscore` | $< 60\text{ us}$ ($K \le 32, T \le 64$); $< 8\text{ MB}$; AI $< 0.1$; 0-bit parity; `--emit-c-lib` ok |
| 13 | **Ranking** | Deep Cross Network (DCN-v2) / Transformer Cross-Encoder Reranker | $K \cdot (10^6\text{–}10^8)$ FLOPs; $50\text{–}500\text{ MB}$; batched GEMM/attention; stateless | `Hybrid+FFI` | `std/onnx` (Cascade fallback after `std/mlnn` / `std/mlseq`) | $1\text{–}30\text{ ms}$; $> 50\text{ MB}$; AI $> 16$; Caiman conformal validator gates fallback |
| 14 | **Sequences** | Linear-Chain CRF + Viterbi (`f64` & `milliLog2` fixed-point) | $O(T \cdot S^2)$ ($10^2\text{–}10^4$ ops); $< 64\text{ KB}$; DP trellis; stateless per seq | `PC` | `std/mlseq/viterbi` (`mlseq_crf_viterbi_f64`, `mlseq_viterbi_fixed`) | $< 15\text{ us}$ ($T \le 32, S \le 16$); 0 allocs (`ws_f`/`path_ws`); 0-bit parity; `--emit-c-lib` ok |
| 15 | **Sequences** | Noisy-Channel / De-gluing Segmentation Viterbi | $O(T \cdot L_{\max})$ ($10^2\text{–}10^3$ int ops); $< 32\text{ KB}$; integer DP; stateless | `PC` | `std/mlseq/viterbi` (`mlseq_deglue_viterbi_fixed`) | $< 5\text{ us}$; 0 floats; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 16 | **Sequences** | Hidden Markov Model (HMM Forward-Backward / Viterbi) | $O(T \cdot S^2)$ ($10^2\text{–}10^4$ ops); $< 64\text{ KB}$; log-sum-exp DP; stateless | `PC` | `std/mlseq` / `std/mlfraud` (velocity regime state HMM) | $< 20\text{ us}$ ($S \le 16$); 0 allocs; $\le 4\text{ ULP}$ parity; `--emit-c-lib` ok |
| 17 | **Sequences** | Char-CNN + 1-Block Micro-Transformer ($L \le 12, d=64$) | $\sim 2.5 \times 10^5$ MACs (`Int16->Int32`); $57\text{ KB}$ `.cmodel`; regular small GEMM; stateless | `PC+SIMD` | `std/mlnn` (`mlnn_char_cnn_pool_simd`, `mlnn_mhsa_1block_encode_simd`, `mlnn_emit_aot_cm`) | $\sim 39.6\text{ us}$ AOT C `-O2`; $< 64\text{ KB}$; bit-exact `.cm` stand-in; `--emit-c-lib` ok |
| 18 | **Sequences** | Autoregressive Seq2Seq Transformer / Mamba SSM ($d \ge 256$) | $10^7\text{–}10^{10}$ FLOPs/token; $100\text{ MB–}16\text{ GB}$; KV-cache stateful | `Hybrid+FFI` / `Native+F4` | `std/onnx` (medium CPU) or `caiman bind` + `GGML`/`CUDA`/`Metal` | $> 5\text{ ms/tok}$; $> 100\text{ MB}$; AI $> 16$; KV cache outside `rt_bytes` |
| 19 | **Streaming Antifraud** | Streaming Half-Space Trees (HSTree) | $T \cdot h$ comparisons ($\sim 200$ ops); $100\text{–}250\text{ KB}$; branchy + epoch-stamped mass; stateful | `PC` | `std/mlfraud` (`hstree.cm`) | **$2.5\text{–}5.0\text{ us}$** ($T=25, h=8$); $< 256\text{ KB}$; 0 allocs post-init; 0-bit parity; `--emit-c-lib` ok |
| 20 | **Streaming Antifraud** | Compact Isolation Forest (iForest / Extended iForest) | $T \cdot h$ comparisons ($\sim 800$ ops); $100\text{–}512\text{ KB}$; branchy tree walk; stateless/sliding rebuild | `PC` | `std/mlfraud` (`hstree.cm`) + `std/mlscore` | **$4\text{–}10\text{ us}$** ($T=64, h=8$); $< 512\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 21 | **Streaming Antifraud** | Sliding-Window Count-Min Sketch (Conservative Update) | $d$ hashes + $d$ updates ($\sim 60$ ops); $32\text{–}256\text{ KB}$; bit/slot array; stateful ring | `PC` | `std/mlfraud` (`sketch.cm`) | **$0.5\text{–}1.5\text{ us}$** ($d=4, w=1024, B=8$); 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 22 | **Streaming Antifraud** | HyperLogLog / HyperLogLog++ (Sliding-Window Decay) | $1$ hash + CLZ + 6-bit register store ($\sim 20$ ops); $5\text{–}16\text{ KB}$; bit-packed; stateful | `PC` | `std/mlfraud` (`sketch.cm`) | **$0.25\text{ us}$ update / $0.1\text{–}4\text{ us}$ est**; $\le 16\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 23 | **Streaming Antifraud** | Online Drift Detectors (Streaming PSI, 2-Sample KS, P² Quantile) | $1\text{–}20$ ops/feature update, $O(N)$ KS check; $8\text{–}64\text{ KB}$; bounded rings; stateful | `PC` | `std/mlfraud` (`drift.cm`) | **$0.5\text{–}3.0\text{ us}$** ($F=16$); $< 64\text{ KB}$; 0 allocs; $\le 4\text{ ULP}$ parity; `--emit-c-lib` ok |
| 24 | **Streaming Antifraud** | Keyed Velocity & Outlier Ring + Rules Engine | $O(1)$ open-addressing hash + $R \le 32$ rule evals; $1.6\text{–}25\text{ MB}$ slab; stateful | `PC` | `std/stream` (`se_apply`), `std/rules` (`rl_eval`, `rl_shadow_step`) | **$1.0\text{–}4.0\text{ us}$**; single `Bytes` slab $\le 256\text{ MiB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 25 | **Streaming Antifraud** | Mahalanobis / Robust Covariance / Streaming LOF ($d \le 32$) | $O(d^2)$ ($\le 1024$ FLOPs) for Mahalanobis; $O(N \cdot d)$ for bounded LOF ($N \le 256$); stateful | `PC` | `std/mlfraud` (or `std/mlscore` linear transform) | $< 15\text{ us}$ ($d \le 32$); $< 64\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 26 | **Time Series** | EWMA / Holt-Winters Triple Exponential Smoothing | $3\text{–}10$ FLOPs/step; $< 8\text{ KB}$ per series; scalar recurrences; stateful | `PC` | `std/mlfraud` / `std/stream` | $< 0.2\text{ us}$/series; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 27 | **Time Series** | Online ARIMA / Kalman Filter / State-Space ($s \le 16$) | $O(s^2 \text{–} s^3)$ ($\le 4096$ FLOPs); $< 16\text{ KB}$; tiny matrix update; stateful | `PC` | `std/mlfraud` / pure Caiman state-space | $< 8\text{ us}$ ($s \le 16$); $< 16\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 28 | **Time Series** | Streaming Changepoint Detection (CUSUM / Page-Hinkley / BOCPD) | $O(1)$ (CUSUM/PH) to $O(R_{\max})$ ($R_{\max} \le 128$, BOCPD); $< 32\text{ KB}$; stateful | `PC` | `std/mlfraud` / pure Caiman stream | $< 5\text{ us}$; $< 32\text{ KB}$; 0 allocs; $\le 4\text{ ULP}$ parity; `--emit-c-lib` ok |
| 29 | **Time Series** | Matrix Profile (STOMP / SCRIMP) Anomaly Discovery | $O(N^2)$ FFT/dot sliding correlations ($N \ge 10^4$); $10\text{–}500\text{ MB}$; dense 1D conv; batch | `PC+SIMD` / `Hybrid+FFI` | F1 SIMD for $N \le 4096$; F3/F4 FFT engine for $N > 4096$ | $> 500\text{ us}$ for $N > 4096$; AI $> 8$; offloads off shard via F3/F4 |
| 30 | **Time Series** | Seasonal-Trend Loess (STL) / Prophet-style GAM | $O(N \cdot K)$ iterative smoothing / L-BFGS; $1\text{–}50\text{ MB}$; batch fit | `PC` (small) / `Hybrid+FFI` | `std/mltrain` (`lbfgs`) for GAM; F3 for large STL | $> 1\text{ ms}$ batch fit; F3 pool if on server request path |
| 31 | **Time Series** | Temporal Fusion Transformer (TFT) / PatchTST / Chronos | $10^7\text{–}10^9$ FLOPs; $50\text{ MB–}1\text{ GB}$; multi-horizon attention; stateless infer | `Hybrid+FFI` / `Native+F4` | `std/onnx` (CPU) or `caiman bind` + GPU (post-v1 `G8`) | $> 5\text{ ms}$; $> 50\text{ MB}$; AI $> 16$; non-bit-exact |
| 32 | **Graphs** | Bounded Union-Find / Connected Components / 2-Hop Velocity Ring | $O(\alpha(V))$ amortized ($< 50$ ops); $64\text{ KB–}16\text{ MB}$ slab; pointer/index array; stateful | `PC` | `std/mlfraud` / `std/stream` (bounded slab graph) | $< 3\text{ us}$/edge; $\le 16\text{ MB}$ fixed slab; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 33 | **Graphs** | Bounded Personalized PageRank (PPR) / Random-Walk Risk ($K \le 256$) | $O(\text{walks} \cdot \text{steps})$ or sparse power iter ($10^3\text{–}10^5$ ops); $< 8\text{ MB}$; branchy CSR | `PC` | `std/mlfraud` / local neighborhood CSR slab | $< 50\text{ us}$ on $k$-hop local subgraph ($|V| \le 4096$); 0 allocs; 0-bit parity |
| 34 | **Graphs** | Label Propagation / Belief Propagation (Local Fraud Ring) | $O(I \cdot |E_{\text{local}}|)$ ($10^3\text{–}10^5$ ops); $< 16\text{ MB}$; sparse gather; stateful | `PC` (local) / `Hybrid+FFI` (global) | Local: pure Caiman slab; Global ($|E| > 10^6$): F3 native C++ CSR engine | Local $< 100\text{ us}$; Global $> 10\text{ ms}$, $> 64\text{ MB}$ outside `rt_bytes` |
| 35 | **Graphs** | Louvain / Leiden / Spectral Community Detection | $O(|E| \log |V|)$ or sparse eigensolver ($> 10^7$ ops); $50\text{ MB–}4\text{ GB}$; batch global | `Hybrid+FFI` | `caiman bind` + native C/C++ graph engine (F3 blocking pool) | $> 5\text{ ms}$; $> 50\text{ MB}$; stalls shard if synchronous $\to$ F3 required |
| 36 | **Graphs** | Inductive GraphSAGE / GAT / PinSage Inference (2-hop sampled) | $10^5\text{–}10^7$ FLOPs (neighbor gather + MLP); $10\text{–}500\text{ MB}$; sparse-to-dense | `Hybrid+FFI` | `std/onnx` (after Caiman neighbor feature gather) | $0.5\text{–}15\text{ ms}$; $> 10\text{ MB}$; sparse gather in PC, dense MLP in ONNX |
| 37 | **Graphs** | Heterogeneous Temporal Graph Networks (TGN / TGAT) | $10^7\text{–}10^9$ FLOPs + GPU memory bank; $0.5\text{–}16\text{ GB}$; stateful node memory | `Native+F4` | `caiman bind` + CUDA/Metal GNN engine + F4 Arrow/DLPack (post-v1 `G8`) | $> 5\text{ ms}$; $> 256\text{ MB}$; GPU scatter-gather + attention |
| 38 | **Embeddings/ANN** | FNV-1a Hashed Subword `int8x64` Bi-Encoder + Exact Scan | $64$ MACs/doc (`Int8->Int32`); $64\text{ B/doc}$; regular SIMD; stateless | `PC+SIMD` | `std/embed_int8` (`embed_encode_int8x64`, `embed_topk_simd`) | **$78\text{ ns}$ (1 doc), $12.6\text{ us}$ (256 docs)**; NEON/AVX2 + 0-diff stand-in; `--emit-c-lib` ok |
| 39 | **Embeddings/ANN** | SimHash / MinHash / LSH Banded Near-Duplicate Detection | $O(K)$ hashes + bucket lookup ($< 200$ ops); $64\text{ KB–}16\text{ MB}$; bitwise; stateful | `PC` | `std/mlfraud` / `std/embed_int8` | $< 2\text{ us}$; $< 16\text{ MB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 40 | **Embeddings/ANN** | Perceptual Hashing (2D-DCT `pHash64` + Hamming Distance) | $32\times 32 \to 8\times 8$ DCT ($\sim 10^4$ FLOPs) + 1 POPCNT; $13\text{ KB}$ ws; stateless | `PC` | `std/imgprep/phash` (`img_phash64_dct`, `img_hamming64`) | $< 25\text{ us}$; $13\text{ KB}$ ws; 0 steady-state allocs; 0-bit parity; `--emit-c-lib` ok |
| 41 | **Embeddings/ANN** | Product Quantization (PQ / OPQ / IVFPQ, $M \le 16$ subspaces) | ADC table build ($M \cdot K_c \cdot d_s$) + $N_{\text{scan}} \cdot M$ LUT adds; $1\text{–}64\text{ MB}$ | `PC+SIMD` | Stage-F1 SIMD LUT scan + `.cm` stand-in (`std/embed_int8` pattern) | $20\text{–}200\text{ us}$ ($N_{\text{scan}} \le 8192$); AI $0.5\text{–}2$; `--emit-c-lib` ok |
| 42 | **Embeddings/ANN** | HNSW / DiskANN / Vamana Vector Index ($N > 10^5, d \ge 128$) | Graph traversal + $10^3\text{–}10^4$ SIMD distance evals; $100\text{ MB–}32\text{ GB}$; pointer/mmap | `Hybrid+FFI` | `caiman bind` + `FAISS` / `USearch` (F2 handle + F3 `blocking: true`) | $0.3\text{–}5\text{ ms}$; $> 100\text{ MB}$ index outside `rt_bytes`; F3 prevents shard stall |
| 43 | **Embeddings/ANN** | Dense FP32/FP16 Transformer Embeddings (BGE / E5 / CLIP) & GPU ANN | $10^8\text{–}10^{10}$ FLOPs/query; $100\text{ MB–}4\text{ GB}$; deep transformer + GPU IVF | `Hybrid+FFI` / `Native+F4` | `std/onnx` (CPU) or `caiman bind` + `FAISS-GPU` / `Metal` / `CUDA` (post-v1 `G8`) | $> 2\text{ ms}$; $> 100\text{ MB}$; AI $> 32$; requires GPU/F4 tensor buffers |
| 44 | **Vision** | Grayscale Preprocessing (CLAHE, Sauvola Binarize, Median Deskew) | $O(W \cdot H)$ integral image / histogram ($10^5\text{–}10^6$ int ops); $1\text{–}16\text{ MB}$ ws | `PC` | `std/imgprep/binarize` (`img_clahe`, `img_sauvola_binarize`, `img_deskew_median`) | $0.2\text{–}5\text{ ms}$ (CPU doc scan); 0 steady-state allocs; 0-bit parity; `--emit-c-lib` ok |
| 45 | **Vision** | Classical Keypoint / Descriptor / HOG + Linear SVM | $O(W \cdot H)$ gradients + Hamming/dot; $1\text{–}8\text{ MB}$; integer/fixed-point | `PC+SIMD` | `std/imgprep` + Stage-F1 SIMD descriptor matcher | $0.1\text{–}2\text{ ms}$; $< 8\text{ MB}$; `--emit-c-lib` ok |
| 46 | **Vision** | Classical Document OCR Engine (Tesseract-class C API) | $10^7\text{–}10^9$ ops (layout + LSTM); $20\text{–}200\text{ MB}$; stateful C++ handle | `Hybrid+FFI` | F2 handle + F3 `blocking: true` (`docs/design/FFI_DESIGN.md`) + `Classified[Str]` | $20\text{–}300\text{ ms}$; must use F3 `blocking: true` + `Classified[Str]` PII gate |
| 47 | **Vision** | Lightweight Edge Vision CNN (MobileNetV3 / YOLO-Nano / PP-OCR) | $10^8\text{–}10^9$ FLOPs; $5\text{–}50\text{ MB}$; depthwise/pointwise Conv2D | `Hybrid+FFI` | `std/onnx` (`onnx_ocr_run_u8`, `onnx_run_cascade_u8` + `onnx_redact_pii`) | $2\text{–}40\text{ ms}$ CPU; AI $> 12$; `Classified[Str]` + `AuditRefused` enforced |
| 48 | **Vision** | Vision Transformers / Object Detectors / Diffusion (ViT / DINOv2 / SAM) | $10^{10}\text{–}10^{12}$ FLOPs; $0.3\text{–}16\text{ GB}$; heavy Conv/Attn | `Native+F4` | `caiman bind` + `ONNX Runtime` GPU EP / `Metal` / `CUDA` (post-v1 `G8`) | $> 10\text{ ms}$ GPU ($> 500\text{ ms}$ CPU); $> 300\text{ MB}$; requires F4 DLPack + `G8` |
| 49 | **Deep Learning** | Small Fixed-Dim MLP / Residual Network ($d \le 64$, $\le 4$ layers) | $10^3\text{–}10^5$ FLOPs; $< 64\text{ KB}$; small matvec; stateless infer / native AdamW | `PC` | `std/mlseq/rankers` (`mlseq_mlp2_score`), `std/mlnn` (`train_adamw`) | $< 25\text{ us}$; $< 64\text{ KB}$; 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 50 | **Deep Learning** | Quantized Micro-Transformer ($L \le 12, d=64, \text{Int16}\to\text{Int32}$) | $\sim 2.5 \times 10^5$ MACs; $57\text{ KB}$ `.cmodel`; SIMD matvec + `num_exp` attn | `PC+SIMD` | `std/mlnn` (`layers`, `transformer`, `export`, `cm_mlnn_simd.c`) | $\sim 39.6\text{ us}$ AOT C `-O2`; $< 64\text{ KB}$; bit-exact stand-in; `--emit-c-lib` ok |
| 51 | **Deep Learning** | Medium Neural Inference (BERT-mini/base, ResNet-50, Bi-LSTM) | $10^8\text{–}10^{10}$ FLOPs; $20\text{–}500\text{ MB}$; multi-layer GEMM/Conv | `Hybrid+FFI` | `std/onnx` (`dlopen` `OrtSession` + `CascadeValidator`) | $1\text{–}50\text{ ms}$; $> 20\text{ MB}$; AI $> 16$; F2 handle + optional F3 pool |
| 52 | **Deep Learning** | Quantized LLM / SLM Inference (`GGUF` Q4/Q8 via `GGML`/`llama.cpp`) | $10^9\text{–}10^{11}$ FLOPs/tok; $0.5\text{–}64\text{ GB}$; memory-BW GEMV + KV cache | `Hybrid+FFI` / `Native+F4` | `caiman bind` + `llama.cpp` / `GGML` (F3 CPU / F4 Metal-CUDA GPU) | $10\text{–}200\text{ ms/tok}$; $> 500\text{ MB}$; `Classified[Str]` prompt/output gate |
| 53 | **Deep Learning** | Large-Scale Neural Training / Autodiff / Multi-GPU Tensor Graphs | $10^{11}\text{–}10^{15}$ FLOPs/step; $1\text{–}80\text{ GB}$; backward tape + AllReduce | `Native+F4` | `std/tensor` + `cuBLAS`/`Metal`/`Vulkan`/`Accelerate` (post-v1 `G8`, `103.23`) | Explicitly post-v1 (`103.23`, `119.1`); requires N-D tensor types + autodiff + `G8` |
| 54 | **Bandits / RL** | Multi-Armed Bandits (UCB1, $\epsilon$-Greedy, Sliding-Window UCB) | $O(A)$ ($\le 64$ FLOPs); $< 4\text{ KB}$; scalar arm stats; stateful | `PC` | `std/mlfraud` (`bandit.cm`) | $< 0.3\text{ us}$ ($A \le 16$); $< 4\text{ KB}$; 0 allocs; $\le 4\text{ ULP}$ parity; `--emit-c-lib` ok |
| 55 | **Bandits / RL** | Thompson Sampling (Beta-Bernoulli & Linear Gaussian Posterior) | $O(A)$ Beta or $O(A \cdot d^3)$ LinTS ($\le 5000$ FLOPs); $< 16\text{ KB}$; stateful | `PC` | `std/mlfraud` (`bandit.cm`, Marsaglia polar + deterministic Xorshift) | $< 3.5\text{ us}$ ($A \le 8, d \le 16$); 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 56 | **Bandits / RL** | Disjoint & Hybrid LinUCB (Sherman-Morrison / Cholesky $O(d^2)$) | $O(A \cdot d^2)$ select ($\sim 1.1\text{k}$ FLOPs), $O(d^2)$ update; $< 32\text{ KB}$; stateful | `PC` | `std/mlfraud` (`bandit.cm`) (`d <= 32` PC; `d > 32` F1 SIMD BLAS-2) | **$1.5\text{–}3.5\text{ us}$** ($A \le 4, d \le 16$); `< 50 us` ($d \le 32$); 0 allocs; `--emit-c-lib` ok |
| 57 | **Bandits / RL** | Split Conformal Prediction & Online Risk Control ($\lambda_t$ Thresholding) | $O(K)$ score + $O(\log N)$ dual-heap quantile / $O(1)$ $\lambda_t$ update; $< 64\text{ KB}$; stateful | `PC` | `std/mlseq/conformal`, `std/mltrain/factor_conformal`, `std/mlfraud` (`conformal.cm`) | **$1.0\text{–}4.0\text{ us}$** ($W_{\text{cal}} \le 4096$); 0 allocs; 0-bit parity; `--emit-c-lib` ok |
| 58 | **Bandits / RL** | Deep RL / Offline RL (DQN, PPO, CQL, RLHF Policy Training) | $10^7\text{–}10^{11}$ FLOPs + replay buffers; $100\text{ MB–}16\text{ GB}$; batched autodiff | `Native+F4` | Post-v1 `std/tensor` + GPU backend (inference-only small policy $\to$ `std/onnx`) | Offline training $> 10\text{ ms/step}$; small trained policy exported to `std/mlnn`/`std/onnx` |

*Note on Linear & Integer Optimization (`B-2390`, `docs/spec/STD_OPT.md`):* Small offline LP/MILP ($< 50$ vars, $< 100$ constraints) uses `Pure Caiman` two-phase simplex (`--emit-c-lib` portable); large LP/MILP ($10^3\text{–}10^6$ vars) uses `Hybrid+FFI` (`caiman bind` to HiGHS / OR-Tools on the Stage-F3 blocking pool).

### 1.3 Hardening Prerequisites from the Existing ML Stack Audit

Empirical inspection of existing packages revealed concrete defect classes that this specification explicitly eliminates in `std/mlfraud`, `std/tensor`, and `--emit-c-lib` hardening lanes:

1. **Zero-`to_int` abort on unvalidated floats**: `rt_f_to_int` calls `rt_fail_s` (`exit(1)`) on `NaN`, `±Inf`, or values outside `i64` range (observed in `std/onnx` OCR decoding and `std/mltrees` label validation). Every float-to-int conversion on external/model inputs MUST validate finiteness (`x - x == 0.0`) and range bounds before `to_int(...)`.
2. **Strict `i16`/`i32` weight validation & `i64::MIN` lexer safety**: `std/mlnn` SIMD paths and `.cmodel` export must reject out-of-range `Int` weights (`Err(InvalidParam)`) rather than silently clamping/wrapping, and AOT emitters must never emit `-9223372036854775808` (which fails `prototype/src/lexer.rs` `i64::from_str` after `-`).
3. **Finite hyperparameter & overflow output guards**: Training and scoring entrypoints must check `is_finite` (`x - x == 0.0`) on all hyperparameters and intermediate softmax denominators (`exp`/`sum`), never returning `Ok(0)` with `NaN` payloads.
4. **Zero-allocation `*_into` hot paths**: Inner-loop `Bytes`/`Vec` allocations (`std/mlnn` per-token/bank `Bytes` packs, `std/onnx` `malloc`/`memcpy` inside `run_tensor_common`, `std/embed_int8` unbuffered `topk_simd` allocations) are prohibited in `std/mlfraud` and in `std/tensor` / `std/onnx` `IoBinding` zero-copy paths.

---

## Part 2 — `std/mlfraud`: Pure-Caiman Streaming Antifraud (`< 50–200 us`, `0` Allocs Post-Init, `--emit-c-lib`)

### 2.1 Target Workload & Ecosystem Integration

`std/mlfraud` targets **high-concurrency payment authorization and high-concurrency request antifraud** on server shards (paired with `std/stream.cm`, `std/rules.cm`, `std/classified.cm`, `std/mlscore.cm`, and `std/mlnn/`) and offline/edge/mobile embedded libraries compiled via `--emit-c-lib` (`@export(symbol: "...")`).

```
  Incoming Event (Classified PAN/Account + ts + amount + numeric context x[0..d-1])
       │
       ├──► std/classified: PAN/ID stays Classified[Str] / Classified[Int] (E0406/E1002 enforced)
       │         └─► keyed hash key_id via FNV-1a / std/stream SeKey (never logs raw PII)
       │
       ├──► std/stream (se_apply) + std/rules (rl_eval)
       │         └─► emits SeFeat { amount, wcount, wsum, pcount, psum, since_a, since_s } + RlOut
       │
       ├──► std/mlfraud/sketch (CMS + Sliding HLL++)
       │         └─► updates IP/card/device velocity & distinct-entity cardinality (~0.9 us)
       │
       ├──► std/mlfraud/hstree (HSTree + Compact iForest)
       │         └─► unsupervised streaming anomaly score a_hst, a_if in [0.0, 1.0] (~3.8 us)
       │
       ├──► std/mlfraud/drift (Streaming PSI + P² / Bounded-Ring KS)
       │         └─► detects feature distribution shift & emits DriftOut (~1.6 us avg)
       │
       ├──► std/mlscore / std/mlnn / std/mlseq (supervised fraud probability p_sup)
       │
       ├──► std/mlfraud/bandit (LinUCB / Thompson Sampling)
       │         └─► selects optimal friction action: Approve | StepUp | Block (~2.2 us)
       │
       └──► std/mlfraud/conformal (Dual-Heap / Fenwick Split Conformal Risk Control)
                 └─► enforces finite-sample 1 - alpha safety & adaptive lambda_t threshold (~1.2 us)
```

### 2.2 Package Manifest, Language Compliance & Single-Slab `Bytes` Design

```toml
# std/mlfraud/caiman.toml
package = "mlfraud"
layer = 2
depends = ["std"]
shared = ["std"]
exposes = ["*"]

[limits]
max_exposed = 200
max_fn_lines = 60
max_nesting = 4
max_params = 6
max_file_lines = 500
```

**Why Single-Slab `var Bytes` (`+ float_bits / float_from_bits`) is Mandatory:**
1. **Eliminates `E0113` (`docs/spec/STD_BUILTINS.md` `R-BYT-10`, `R-VAR-3`)**: In Caiman, `vec_push` on a struct field is `E0113` and passing a struct field `s.slab` to `bytes_put_be(s.slab, ...)` is `E0113`. Holding each component's entire pre-allocated state in a single `var Bytes` slab passed directly as an argument avoids all field-path mutability errors.
2. **Matches `@export` C-ABI Constraints (`docs/spec/STD_EXPORT_C_LIB.md` §1)**: `@export(symbol: "...")` accepts only scalars, `borrow Bytes`, `var Bytes`, and `borrow Str` (`E1505` on structs, `Vec`, `Option`, `Result`). Every stateful `std/mlfraud` component packs IEEE-754 `Float`s losslessly via `float_bits(x)` / `float_from_bits(bits)` (`R-FLT-11`, canonicalizing `-0.0` to `+0.0` before bit-packing so state digests match across engines).
3. **Zero post-init allocations**: `CAIMAN_STATS=1` exhibits `alloc_grow == 0`.
4. **Zero `// core:` comments** inside nested Layer-2 package files (`B-2379`).

**Module Layout (8 files, each $\le 500$ lines, `max_params <= 6`):**
- `types.cm`: `FraudErr`, `FraudAction`, config/result structs, deterministic PRNG, `-0.0`-canonicalizing `float_bits`/`float_from_bits` helpers, 64-byte common slab header validator (`_mf_hdr_ok`).
- `hstree.cm`: Streaming Half-Space Trees (epoch-stamped lazy counter reset) & Compact Isolation Forest.
- `sketch.cm`: Time-Bucketed Conservative-Update Count-Min Sketch (incremental spare-bucket zeroing / `bytes_zero`) & Sliding-Window HLL++ (pre-merged history sketch).
- `drift.cm`: Streaming PSI (fixed quantile bins) & `O(1)` P² Quantile Sketch + Bounded-Ring Two-Sample KS.
- `bandit.cm`: Cholesky-stabilized / symmetrized LinUCB (`d <= 32` pure Caiman + optional Stage-F1 SIMD BLAS-2 for `d > 32`) & Beta-Bernoulli / Linear Gaussian Thompson Sampling.
- `conformal.cm`: `O(log N)` Dual Indexed Heap / Quantized Fenwick Sliding Split Conformal Risk Control & adaptive $\lambda_t$.
- `pipeline.cm`: Integrated transactional antifraud evaluator (`std/stream` + `std/rules` + `std/classified` + `std/mlfraud`), using `FraudPipelineCtx` or 2-stage calls to obey `max_params <= 6`.
- `export_abi.cm`: `@export(symbol: "...")` freestanding C11 entrypoints for `--emit-lib` / `--emit-c-lib`.

**Common 64-Byte (8 × 8-byte BE Slots) Slab Header:**

| Slot | Offset | Meaning |
|---|---|---|
| `0` | `0` | Magic + format version (component-specific 32-bit magic `0x4D46....` + version `1`) |
| `1` | `8` | Seed / key tag (`0..2^62 - 1`) or PRNG state |
| `2` | `16` | Dimension / width / precision / arms parameter `p0` |
| `3` | `24` | Depth / rows / bins / capacity parameter `p1` |
| `4` | `32` | Window size / bucket duration `p2` |
| `5` | `40` | Monotonic event count or active epoch/bucket index (saturates at `2^62`) |
| `6` | `48` | Last watermark / timestamp (`ms`, `0..2^42 - 1`, or `-1` none) |
| `7` | `56` | Bad-config / fault flag (`0` = valid, `> 0` = refused fail-closed) |

---

### 2.3 Component Algorithms & Adversarial Invariants

#### Component A: Streaming Half-Space Trees & Compact Isolation Forest (`hstree.cm`)

1. **Sizing & Defaults**:
   - **HSTree**: `n_trees = 25`, `depth = 8` ($2^{h+1} - 1 = 511$ nodes/tree, total `12,775` nodes), `window_size W = 256` events, `n_features F <= 64`. Slab: `204.5 KB`.
   - **Compact iForest**: `n_trees = 64` (up to `128`), `max_depth = 8`, `psi = 256`. Slab: `~205 KB`.
2. **Epoch-Stamped Lazy Counter Reset (Eliminating Window-Flip p999 Stalls)**:
   - Bulk-zeroing $T \cdot 2^h$ nodes on every $W$-event boundary creates severe latency spikes. Instead, each HSTree node occupies **16 bytes** (`Word 0` + `Word 1`):
     - `Word 0` (8 B BE, positive `[0..2^62 - 1]`): `r_mass` (18 bits, cap `262143`) | `l_mass` (18 bits, cap `262143`) | `node_epoch` (10 bits, $\lfloor \text{events}/W \rfloor \bmod 1024$) | `feat` (16 bits). Total `62` bits $< 2^{62}$.
     - `Word 1` (8 B BE): `float_bits(split_threshold)` (with `-0.0` canonicalized to `+0.0`).
   - **Lazy Rotation Invariant**: When traversing node $u$ at `cur_epoch`:
     - `node_epoch == cur_epoch` $\Rightarrow$ keep `r_mass`; increment `l_mass = min(l_mass + 1, 262143)`.
     - `node_epoch == (cur_epoch - 1) mod 1024` $\Rightarrow$ `r_mass = l_mass`, `l_mass = 1`, `node_epoch = cur_epoch`.
     - `node_epoch` $\ge 2$ epochs old $\Rightarrow$ `r_mass = 0`, `l_mass = 1`, `node_epoch = cur_epoch`.
     - Any node unvisited during `cur_epoch - 1` had `l_mass == 0`, so this lazy rule is **mathematically equivalent** to bulk rotation while guaranteeing **strict $O(T \cdot h)$ worst-case latency (`~3.8 us`) on every event**.
3. **Bounded Explicit-Stack Construction & Finite Scoring**:
   - `hst_new` constructs trees iteratively using a bounded explicit loop stack (`depth <= 12`, zero recursion).
   - `hst_score_update` validates all $F$ features for finiteness (`x[i] - x[i] == 0.0`) **before** mutating any mass counter. Anomaly score $a_{\text{hst}}(x) = 1.0 - \min(M, S_{\max}) / S_{\max} \in [0.0, 1.0]$ where $S_{\max} = \text{float}(W \cdot T \cdot 2^h)$.
   - `iforest_score` walks up to `max_depth` and returns $2^{-\bar{h}(x)/c(\psi)} \in (0.0, 1.0]$.

#### Component B: Sliding-Window Count-Min Sketch & HyperLogLog++ (`sketch.cm`)

1. **CMS Conservative Update with `O(1)` Amortized Rollover (Zero p999 Bucket-Clear Spikes)**:
   - Supports `CMS_MODE_4BIT` (`32 KB`), `CMS_MODE_32BIT` (`128 KB`, default counts), and `CMS_MODE_64BIT` (`128 KB`, minor-unit monetary volume) across `B` sliding time buckets + `1` **spare bucket** (`B + 1` physical buckets in the ring!).
   - **Incremental Spare-Bucket Zeroing**: Rather than clearing all `d * w` counters (`32–128 KiB`) in a single `while` loop when crossing a `bucket_ms` boundary (which causes a `~30–60 us` p999 spike in bounds-checked Caiman loops), `cms_observe_cu` clears `stride = ceil(words_per_bucket / min_events_per_bucket)` words (or calls an L0 `bytes_zero(st, off, len)` `memset` helper when available, `~1.5 us` for `64 KiB`) on the next spare bucket on every event, finishing before rotation—plus a bounded catch-up if time jumps across multiple empty buckets.
   - **Conservative Update**: sums active buckets $T_r = \sum_{b \in \text{active}} M[b, r, c_r]$, sets $T_{\text{new}} = \text{sat\_add}(\min_r T_r, \Delta)$, and increments only $M[b_{\text{cur}}, r, c_r]$ by $\text{sat\_sub}(T_{\text{new}}, T_r)$.
2. **Sliding-Window HLL++ with Pre-Merged History Sketch (`O(1)`/`O(m)` Query)**:
   - Merging $B$ buckets of $m$ registers on every query takes $O(B \cdot m)$ (`~100–200 us`), blowing the latency budget.
   - **Mandatory Invariant**: Maintain one **pre-merged `history_sketch` region** (`m` 6-bit registers packed 10 per 8-byte word) covering the $B - 1$ closed buckets:
     - When a bucket rolls (or incrementally across events alongside spare-bucket clearing), `history_sketch` is refreshed against the remaining closed buckets.
     - Per-event `hll_observe` updates only the single active bucket (`~0.25 us`) and invalidates a 1-bit `est_dirty` flag.
     - `hll_estimate` merges only `max(history_sketch[j], active_bucket[j])` in a single $O(m)$ pass (`~4.0 us` at $p=10, m=1024$; `~0.1 us` cached when `!est_dirty`), using a static 64-entry `float_from_bits((1023 - r) << 52)` power-of-two lookup table (`0` `num_pow` calls), HLL++ empirical bias correction, and Linear Counting fallback when $V > 0$.

#### Component C: Online Feature Drift Detectors (`drift.cm`)

Tracked per feature $f \in [0, F)$ ($F \le 32$, default $F = 16$, total `~42 KB`):
1. **Streaming PSI (`K = 10` fixed quantile bins)**: binary search over $9$ edges (`<= 4` comparisons, `~0.08 us/feature`); smooths $q_k = \max(c_k / N_{\text{obs}}, 10^{-6})$ and enforces baseline $p_k \ge 10^{-6}$.
2. **P² Streaming Quantile Sketch**: exact $O(1)$ 5-marker update (`~0.15 us/feature`) with piecewise parabolic interpolation and linear monotonicity fallback.
3. **Bounded-Ring Two-Sample KS (`N_ref = 128, N_cur = 128`)**: fixed sorted reference array + circular current ring + single shared `1 KB` scratch sort buffer (`0` allocs), evaluated on-demand or every $M$-th event (`~2.0 us/feature`).

#### Component D: Contextual Bandits (`bandit.cm`) — Stability & Dimension Ceiling

1. **Pure-Caiman Dimension Cap vs Stage-F1 SIMD Fallback (Adversarial Latency Correction)**:
   - Because Caiman MIR C codegen (`prototype/src/cgen_mir.rs`, `cgen.rs`) emits per-element bounds checks (`rt_vec_oob` / `rt_bytes_chk`) and does not yet emit `restrict` on `var`/`borrow` buffers, unvectorized matrix-vector loops run at ~`2.5–4 ns/iter`. At `A = 8, d = 64`, `8 * 64^2 = 32,768` MACs + `8,192` matrix updates take `~100–165 us`, breaking `< 50 us` and failing `< 200 us` at `d >= 96`.
   - **Mandatory Bounds**:
     - **Pure Caiman (`PC`) default**: `d <= 16` (`A = 4` default: `~2.2 us` select + update, `9.6 KB` slab) and hard pure-Caiman cap **`d <= 32`** (`< 50 us` SLA).
     - **High-dimensional (`d > 32`)**: route through a **`[foreign.MlFraudSimd]` C11 Stage-F1 BLAS-2 kernel** (`cm_linucb_score_update`, `c_sources = ["cm_mlfraud_simd.c"]`) with a bit-exact pure-Caiman stand-in body (`caiman-proto --foreign-audit`: `0` without stand-in), or hoist loop bounds checks + `restrict` in MIR C codegen (`O11`).
2. **LinUCB Numerical Stability Invariants (Covariance Collapse Prevention)**:
   - Naive Sherman-Morrison (`A_inv - (v v^T) / (1 + x^T v)`) suffers asymmetry drift, subtractive cancellation (`x^T A_inv x < 0` $\Rightarrow$ `sqrt(neg) = NaN`), and discounted-bandit `gamma^{-t}` overflow (`+Inf`).
   - **Mandatory Guards**:
     1. **L2 feature norm clipping**: enforce $\|x\|_2 \le R_{\max}$ (reject `NaN`/`Inf` before any state update).
     2. **Variance non-negativity & singularity guard**: require $\gamma = 1.0 + x^T v > 10^{-12}$ (else `Err(FraudErr::NonFinite)` without mutating $A_a^{-1}$) and compute $\sigma_a^2 = \max(0.0, \sum_j x_j v_j)$ before `sqrt`.
     3. **Symmetrization + Cholesky Stability**: either maintain lower-triangular Cholesky factor $L_a$ ($A_a = L_a L_a^T$) with positive rank-1 Givens update + triangular solve ($O(d^2)$, subtraction-free positive definiteness!), OR maintain $A_a^{-1}$ + $A_a$ with mandatory symmetrization $A_a^{-1}[i,j] = A_a^{-1}[j,i] = 0.5(M_{ij} + M_{ji})$ every update/64 steps + periodic incremental Cholesky re-inversion (1 row/step or every $K=256$ updates).
     4. **Discounted trace ceiling**: for $\gamma_{\text{decay}} < 1$, cap diagonal entries of $A_a^{-1} \le 1.0 / \lambda_{\min}$ so unchosen arms never overflow to `+Inf`.
     5. **`-ffp-contract=off` & `#pragma STDC FP_CONTRACT OFF`**: mandatory so `O(d^2)` dot products never drift by FMA contraction.
3. **Thompson Sampling (`ts_beta_*`, `ts_lin_*`)**:
   - Uses deterministic Xorshift64 + Polar Marsaglia $\mathcal{N}(0, 1)$ (bounded `iter < 64` loop for `G7`) + Marsaglia-Tsang Gamma(`alpha, 1`), using only `std/num` `num_ln`, `num_pow`, and `sqrt` (`0` trig calls).

#### Component E: Split Conformal Risk Control (`conformal.cm`) — `O(log N)` Windowed Quantile

- **Eliminating `O(N^2)` Sort**: `std/mltrain/factor_conformal.cm` uses an `O(N^2)` insertion sort unsuitable for streaming windows.
- **Mandatory Data Structure**:
  - For sliding windows `N <= 4096` (`default W_cal = 512`, max `4096`): store residuals inside the pre-allocated `Bytes` slab as either:
    1. **Dual Indexed Heap** (`max_h` of size $k = \lceil (n+1)(1-\alpha) \rceil$ and `min_h` of size $n - k$, backed by `ring_vals`, `ring_heap_id`, `ring_heap_pos`, `max_h`, `min_h` packed into the slab with deterministic `(score, seq_id)` tie-breaking), giving **`O(log N)`** (`<= 24` comparisons, **`< 0.5 us`**) per ring eviction + insert and **`O(1)`** $\hat{q}_t$ lookup; **OR**
    2. **Quantized Fenwick Tree** (`B = 1024..4096` fixed bins on `[0.0, 1.0]`) for `O(log B)` update + binary lifting quantile read (`< 0.3 us`).
  - **Safety Margin Floor (`std/mlseq/conformal.cm` invariant)** & **Adaptive $\lambda_t$**:
    $$m_{\text{req}} = \max\left(0.08, \frac{2.5}{\text{float}(n_{\text{bad}} + 1)}\right), \qquad \lambda_{t+1} = \text{clamp}\big(\lambda_t + \eta \cdot (\alpha_{\text{risk}} - L_t), \; \lambda_{\min}, \; \lambda_{\max}\big)$$
    Returns `AbstainReview` whenever $|C(x)| \neq 1$ or $\text{margin} < m_{\text{req}}$ (never silent auto-approve).

### 2.4 Public Caiman API & `@export` C-ABI Signatures (`std/mlfraud`)

All functions obey `max_params <= 6` and `0` post-init allocations:

```caiman
// std/mlfraud/types.cm
enum FraudErr { BadConfig, BadState, ShapeMismatch, NonFinite, InvalidParam, CapacityFull, OutOfRange, AuditRefused }
impl Error for FraudErr { code: "E_MLFRAUD", retryable: false, personal: false }
enum FraudAction { Approve, StepUp, Block, AbstainReview }

struct HstCfg { n_trees: Int, depth: Int, window_size: Int, n_features: Int, seed: Int }
struct HstOut { score: Float, mean_depth: Float, warm: Bool, epoch: Int }
struct CmsCfg { depth: Int, width: Int, n_buckets: Int, bucket_ms: Int, mode: Int, seed: Int }
struct CmsOut { estimate: Int, bucket_id: Int, saturated: Bool }
struct HllCfg { precision_p: Int, n_buckets: Int, bucket_ms: Int, seed: Int }
struct HllOut { cardinality: Float, raw_zero_regs: Int, used_linear_count: Bool }
struct DriftCfg { n_features: Int, n_bins: Int, win_size: Int, ks_alpha: Float }
struct DriftOut { max_psi: Float, max_ks: Float, worst_feature: Int, drifted: Bool }
struct BanditCfg { n_arms: Int, d_ctx: Int, alpha_ucb: Float, lambda_reg: Float, decay: Float, seed: Int }
struct BanditOut { arm: Int, ucb_score: Float, mean_est: Float, uncertainty: Float }
struct RiskCtrlCfg { alpha: Float, alpha_risk: Float, eta: Float, lambda_init: Float, win_cap: Int, n_bad: Int }
struct ConformalOut { action: FraudAction, qhat: Float, lambda_cur: Float, margin: Float, set_size: Int }
struct FraudDecision {
    action: FraudAction, risk_score: Float, hst_anomaly: Float, cms_velocity: Int,
    hll_cardinality: Float, drift_alert: Bool, bandit_arm: Int, conformal_margin: Float,
}
```

**Core Pure-Caiman Entrypoints:**
- **HSTree / iForest (`hstree.cm`)**: `hst_slab_bytes`, `hst_new`, `hst_score_update`, `hst_score_readonly`, `iforest_new`, `iforest_score`
- **Sketches (`sketch.cm`)**: `cms_slab_bytes`, `cms_new`, `cms_observe_cu`, `cms_query`, `hll_slab_bytes`, `hll_new`, `hll_observe`, `hll_estimate`
- **Drift (`drift.cm`)**: `drift_slab_bytes`, `drift_new`, `drift_observe`, `drift_evaluate`, `drift_p2_quantile`
- **Bandits (`bandit.cm`)**: `linucb_slab_bytes`, `linucb_new`, `linucb_select`, `linucb_update`, `ts_beta_new`, `ts_beta_select`, `ts_beta_update`
- **Conformal (`conformal.cm`)**: `riskctrl_slab_bytes`, `riskctrl_new`, `riskctrl_observe_cal`, `riskctrl_decide`
- **PII-Safe Pipeline (`pipeline.cm`)**: `fraud_hash_classified_id(id: borrow Classified[Str], audit: Channel[RevealEntry], principal: Int, object: Int, reason: Int, key: borrow SeKey): Result[FraudErr, Int] with Suspend`, plus 2-step `fraud_extract_features` + `fraud_score_and_act` (each $\le 6$ parameters).

**Freestanding `--emit-c-lib` C-ABI Entrypoints (`export_abi.cm`):**
```caiman
@export(symbol: "cm_mlfraud_hst_step")
pub fn mlfraud_hst_step_c(hst_slab: var Bytes, feat_be: borrow Bytes, n_feat: Int, out_be: var Bytes): Int

@export(symbol: "cm_mlfraud_cms_observe")
pub fn mlfraud_cms_observe_c(cms_slab: var Bytes, key_hi: Int, key_lo: Int, ts_ms: Int, delta: Int): Int

@export(symbol: "cm_mlfraud_hll_step")
pub fn mlfraud_hll_step_c(hll_slab: var Bytes, key_hi: Int, key_lo: Int, ts_ms: Int): Float

@export(symbol: "cm_mlfraud_drift_step")
pub fn mlfraud_drift_step_c(drift_slab: var Bytes, feat_be: borrow Bytes, n_feat: Int, eval_now: Bool, out_be: var Bytes): Int

@export(symbol: "cm_mlfraud_linucb_select")
pub fn mlfraud_linucb_select_c(bandit_slab: var Bytes, ctx_be: borrow Bytes, n_ctx: Int, out_be: var Bytes): Int

@export(symbol: "cm_mlfraud_linucb_update")
pub fn mlfraud_linucb_update_c(bandit_slab: var Bytes, arm: Int, ctx_be: borrow Bytes, n_ctx: Int, reward: Float): Int

@export(symbol: "cm_mlfraud_riskctrl_decide")
pub fn mlfraud_riskctrl_decide_c(conf_slab: var Bytes, probs_be: borrow Bytes, n_arms: Int, out_be: var Bytes): Int
```

### 2.5 `--emit-c-lib` Concurrency & Zero-Copy ABI Prerequisites

Source inspection of `prototype/src/cgen.rs`, `prototype/src/main.rs`, `runtime/rt_pool.h`, `runtime/rt_alloc.h`, and `runtime/rt_main.h` demonstrates that current `--emit-c-lib` output is **single-threaded prototype code** that cannot yet serve multi-threaded C/Go/Rust/mobile hosts calling `std/mlfraud` `@export` entrypoints concurrently:
1. `cm_runtime_init()` uses a non-atomic `static int cm_runtime_initialized` flag, and `rt_init_process()` mutates process-wide `stdout` buffering (`setvbuf`) and installs process-wide `SIGTERM`/`SIGPIPE` handlers.
2. `rt_bytes_new`/`rt_str_new` mutate unsynchronized process-global `rt_blocks`, `rt_pool[]`, `rt_sb`, and `rt_tasks[rt_cur]`.
3. `var Bytes` marshaling allocates a fresh `rt_bytes`, `memcpy`s the entire `1.6–2.0 MB` state slab on entry, `memcpy`s it back on exit, and frees it—causing 2 heap allocations + ~`4 MB` `memcpy` per call.
4. `rt_fail_s` calls `exit(1)` inside the host process on invalid input lengths or non-UTF-8 strings.
5. `--emit-c-lib` omits `#pragma STDC FP_CONTRACT OFF` and package `c_sources` link manifests.

**Mandatory `--emit-c-lib` Hardening Contract (required before multi-threaded `std/mlfraud` C-library deployment):**
- **Thread-safe library initialization**: `cm_runtime_init()` MUST use C11 `call_once` / `pthread_once` (or atomic CAS), and library mode MUST NOT alter host `stdout` buffering (`setvbuf`) or install `SIGTERM`/`SIGPIPE` handlers.
- **Zero-global-state pure library mode / TLS error slot**: `@export` functions without `rt_bytes_push_*`/resize/scheduler effects MUST emit zero accesses to `rt_blocks`, `rt_pool`, `rt_sb`, or `rt_tasks`, returning typed status codes via a thread-local (`_Thread_local`) or caller-owned error slot instead of calling `exit(1)` (`rt_fail_s`).
- **Zero-copy non-owning `rt_bytes` view for fixed-cap `borrow`/`var Bytes`**: When an `@export` function only indexes/mutates fixed-capacity `Bytes` in-place (all `std/mlfraud` `@export` functions), the C wrapper MUST pass a stack-local non-owning `rt_bytes` view (`{ .data = (uint8_t*)p, .len = p_n, .cap = p_n, .owned = 0 }`) rather than `rt_bytes_new` + `memcpy` + `rt_bytes_free`.
- **Mandatory FP & `c_sources` metadata**: `--emit-c` and `--emit-c-lib` MUST emit `#pragma STDC FP_CONTRACT OFF` at the top of generated `.c` files and bundle/manifest any Stage-F1 `c_sources` (`cm_mlfraud_simd.c`, `cm_embed_simd.c`, `cm_mlnn_simd.c`) alongside `-ffp-contract=off`.

### 2.6 Memory & Latency Budget (`< 50–200 us` Target)

| Stage / Component | Default Sizing | Slab Size | Post-Init Allocs | Hot-Path Ops/Event | Est. Latency (C `-O2 -ffp-contract=off`) |
|---|---|---|---|---|---|
| `std/stream` (`se_apply`) | `4096` keys, `13` buckets | `1,605.9 KB` | `0` | 1 hash + 13-slot ring | `~1.2 us` |
| `std/rules` (`rl_eval`) | `<= 16` rules, `<= 4` conds | `4.4 KB` | `0` | $\le 64$ integer compares | `~0.4 us` |
| `sketch.cm` (CMS + SW-HLL++) | CMS `d=4, w=1024, B=8+1, 32b`; HLL `p=10, B=8` | `144.1 KB` + `7.4 KB` | `0` | 4 hashes + inc clear + 1 CLZ | `~0.9 us` (cached HLL) |
| `hstree.cm` (HSTree) | `T=25, h=8, W=256` | `204.5 KB` | `0` | `200` float compares + epoch tag | `~3.8 us` |
| `hstree.cm` (Compact iForest, opt.) | `T=64, psi=256` | `~205.0 KB` | `0` | `~512` tree hops + 1 `num_pow` | `~5.5 us` |
| `drift.cm` (PSI + P² + KS) | `F=16, K=10, N=128` | `~42.0 KB` | `0` | 16 bin-search + P²; KS every 32nd | `~1.6 us` (avg), `~34 us` (KS tick) |
| `std/mlscore` / `std/mlnn` (Supervised) | `64`-tree GBDT or `ResRanker` | `~60.0 KB` | `0` | `~512` hops or `3k` FLOPs | `~4.0–15.0 us` |
| `bandit.cm` (LinUCB + Update) | `A=4` arms, `d=16` (`<=32` PC) | `9.6 KB` | `0` | `~1,150` select + `~800` update FLOPs | `~2.2 us` (`< 35 us` at `d=32`) |
| `conformal.cm` (Dual-Heap Risk Ctrl) | `W_cal=512` (max `4096`), `A=4` | `~24.5 KB` | `0` | `O(log N)` heap update + `O(1)` read | `~1.2 us` |
| **Total Fast Path (no iForest/KS tick)** | — | **`~2.10 MB`** | **`0`** | — | **`~15.3–26.3 us`** |
| **Total Worst-Case Path (iForest + KS + Update)** | — | **`~2.30 MB`** | **`0`** | — | **`~54.8–65.8 us`** |

---

## Part 3 — `std/tensor` (`std/dlpack` + `std/arrow` + `std/gpu`): Native GPU Boundary via `caiman bind` (`B-2375`) + Stage F3/F4

### 3.1 `caiman bind` Architecture (`+0` Keywords, `0` Python, `0` Build-Host GPU SDKs)

Native tensor interchange and accelerator execution are delivered as Layer-2 std packages (`std/dlpack/`, `std/arrow/`, `std/gpu/`, extending `std/onnx/` and `std/embed_int8/`) generated and verified by `caiman bind` (`relay-protocol/work/B-2375/SPEC.md`):

1. **`caiman bind inspect <header.h>`**: Parses pinned C11 ABI headers (`caiman.lock` SHA-256 verified) to scaffold a `.cbind.toml` contract.
2. **`caiman bind generate <contract.cbind.toml>`**: Deterministically emits:
   - `[foreign.X]` manifest entries (`link` — omitted when no `-l<name>` flags are needed, per `prototype/src/pkg.rs:483-487` — `header`, `c_sources`) alongside top-level `caiman.toml` keys (`opaque`, `classified_fields`, per `prototype/src/pkg.rs:409-410, 480`),
   - A **C11 ABI-checked shim** (`cm_<pkg>.c`) with compile-time `_Static_assert`s (`sizeof`, `offsetof`, field widths per `docs/design/FFI_DESIGN.md` §18 D4), `dlopen`/`dlsym` vtable loading (matching `std/onnx/cm_onnx.c`), and generation-tagged control blocks,
   - A **typed Caiman wrapper module** (`.cm`) mapping C status codes to `Result[E, T]`, wrapping raw pointers in Stage-F2 `@foreign resource type ... closes ...` handles, routing synchronous vs `blocking: true` Stage-F3 calls, providing optional pure-Caiman stand-in bodies, and enforcing `Classified[T]` / `opaque` boundaries,
   - Optional **`isolation = "worker"`** supervised IPC worker harness for crash-prone third-party C/C++ drivers returning `Err(ForeignCrashed)` on `SIGSEGV`/`SIGABRT`.
3. **`caiman bind test --sanitize`**: Runs boundary/null/empty-slice/unaligned/cancel-unwind harnesses under ASan + UBSan + LSan (`-fsanitize=address,undefined -fno-sanitize-recover=all`, `ASAN_OPTIONS=detect_leaks=1`) against mock `dlopen` shared libraries in `scratch/` so CI passes on every Tier-1 host (`aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu`) with **zero GPU hardware or SDK installed**.

### 3.2 Exact `.cbind.toml` & `[foreign.X]` Contracts

#### (a) DLPack ABI (`std/dlpack/` — `DLManagedTensorVersioned` v1.0 + v0.8 Box)

Because `DLTensor` contains raw pointers (`void *data`, `int64_t *shape`, `int64_t *strides`) and `DLManagedTensor[Versioned]` contains a `deleter` function pointer, **Rule O3 (`docs/design/FFI_DESIGN.md` §5, `E1505`) forbids passing `DLTensor` directly across `@foreign`**. `DLDevice` and `DLDataType` cross as `@repr(c)` scalar value structs, while `DLManagedTensorVersioned` (and legacy v0.8 `DLManagedTensor`) are wrapped behind a Stage-F2 `@foreign` handle.

```toml
# dlpack.cbind.toml -> generates std/dlpack/caiman.toml + cm_dlpack.c + dlpack.cm
[contract]
package = "dlpack"
layer = 2
depends = ["std"]
shared = ["std"]
header = "vendor/dlpack/dlpack.h"   # pinned via caiman.lock (sha256sum)
isolation = "inproc"

[repr_c.DLDevice]
ctype = "DLDevice"
fields = [
  { name = "device_type", type = "Int32" },  # kDLCPU=1, kDLCUDA=2, kDLCUDAHost=3, kDLVulkan=7, kDLMetal=8
  { name = "device_id",   type = "Int32" },
]

[repr_c.DLDataType]
ctype = "DLDataType"
fields = [
  { name = "code",  type = "UInt8" },        # kDLInt=0, kDLUInt=1, kDLFloat=2, kDLBfloat=4, kDLBool=6
  { name = "bits",  type = "UInt8" },
  { name = "lanes", type = "UInt16" },
]

[handle.DlTensorHandle]
closer = "cm_dlpack_release"
error = "DlPackError"
reason = "enqueues or runs DLManagedTensorVersioned::deleter once when released via thread-safe atomic control block"
```

Generated `[foreign.DlPack]` manifest (`link` is omitted when no `-l<name>` flags are needed, since `prototype/src/pkg.rs:483-487` rejects empty `link = []` lists):
```toml
[foreign.DlPack]
header = "vendor/dlpack/dlpack.h"
c_sources = ["cm_dlpack.c"]
```

**Mandatory DLPack ABI & Thread-Safety Invariants (`cm_dlpack.c`):**
1. **`_Static_assert` Verification**: asserts `sizeof(DLDevice) == 8`, `sizeof(DLDataType) == 4`, exact `offsetof` for all fields, and `DLPACK_MAJOR_VERSION == 1`.
2. **Unified v1.0 / v0.8 Envelope (`cm_dlpack_box`)**: distinguishes `DLManagedTensorVersioned *v1` (`version` + `flags`) from legacy `DLManagedTensor *v0`.
3. **Inbound Validation**: `cm_dlpack_adopt_v1` checks `m != NULL`, `m->version.major == DLPACK_MAJOR_VERSION`, `0 <= ndim <= 16`, non-NULL `shape` when `ndim > 0`, non-negative `strides` (when non-NULL) and overflow-safe `byte_offset` + extent calculation (`__builtin_mul_overflow`), and enforces `DLPACK_FLAG_BITMASK_READ_ONLY` (rejecting any mutable `var` view or in-place write when set!).
4. **Device Separation**: `DeviceTensor` vs `HostTensor` are strictly typed; CPU copy (`dlpack_copy_cpu_bytes`) rejects non-CPU device types (`kDLCUDA`, `kDLMetal`, `kDLVulkan`) with `Err(DlPackError::DeviceMismatch)` instead of dereferencing device pointers on CPU.
5. **Thread-Safe Atomic-RC Deleter Decoupled from `rt_blocks`/Arenas**: Outbound DLPack export allocates a C11 `cm_gpu_buf` control block (`atomic_int refcnt`, C `malloc`/`free` or device allocator—**never** `rt_blocks`, `rt_pool`, or lexical/arena `Bytes`), sets `DLPACK_FLAG_BITMASK_READ_ONLY` when immutable, and installs `cm_dlpack_caiman_deleter`. Because foreign C++ / Python / CUDA threads may invoke `deleter` on any OS thread long after a Caiman lexical block exits (`DECISIONS 116.183` D5), `cm_dlpack_caiman_deleter` touches **only** atomic C11 refcounts and never accesses `rt_task` or `rt_blocks`.

#### (b) Apache Arrow C Data Interface & C Device Data Interface (`std/arrow/`, Stage F4)

Per `docs/design/VALUE_LAYOUT.md` L6 and `docs/design/FFI_DESIGN.md` §14, Stage F4 exchanges Arrow buffers zero-copy via `ArrowSchema`, `ArrowArray`, `ArrowDeviceArray`, and `ArrowDeviceArrayStream`.

```toml
# arrow_c.cbind.toml -> generates std/arrow/caiman.toml + cm_arrow.c + arrow.cm
[contract]
package = "arrow"
layer = 2
depends = ["std", "dlpack"]
shared = ["std", "dlpack"]
header = "vendor/arrow/abi.h"        # pinned in caiman.lock
isolation = "inproc"

[handle.ArrowSchemaHandle]
closer = "cm_arrow_schema_release"
error = "ArrowError"
reason = "calls ArrowSchema::release(schema) if non-NULL and frees box"

[handle.ArrowArrayHandle]
closer = "cm_arrow_array_release"
error = "ArrowError"
reason = "calls ArrowArray::release(array) if non-NULL and frees box"

[handle.ArrowDeviceArrayHandle]
closer = "cm_arrow_device_array_release"
error = "ArrowError"
reason = "retires or releases ArrowDeviceArray::array via atomic-RC / deferred-reclaim queue and frees box"

[handle.ArrowDeviceStreamHandle]
closer = "cm_arrow_device_stream_release"
error = "ArrowError"
reason = "calls ArrowDeviceArrayStream::release(stream) if non-NULL and frees box"
```

**Mandatory Arrow Stage F4 Invariants (`cm_arrow.c`):**
1. **`_Static_assert` ABI Guard**: asserts `sizeof(struct ArrowSchema) == 72`, `sizeof(struct ArrowArray) == 80`, `sizeof(struct ArrowDeviceArray) == 128` (LP64: `ArrowArray` 80 B + `device_id` 8 B + `device_type` 4 B + 4 B pad + `sync_event` 8 B + `reserved[3]` 24 B = 128 B) and exact `offsetof` for `format`, `n_buffers`, `buffers`, `release`, `device_id`, `device_type`, `sync_event`.
2. **Boundary & Alignment Validation**: inbound `ArrowArray` / `ArrowDeviceArray` checks `offset >= 0`, `length >= 0`, `buffers[i] != NULL` whenever `length > 0` and buffer index `i` is required (handling valid `buffers[0] == NULL` when `null_count == 0`!), and checks 64-byte alignment (`((uintptr_t)ptr & 63) == 0`, copying once to a 64-byte-aligned C11 staging buffer if an external producer supplies unaligned host data).
3. **Thread-Safe `release` & Zero-Copy `ArrowDeviceArray` ↔ `DLTensor` Bridge**: exported Arrow buffers reference atomic-RC `cm_gpu_buf` control blocks (never `rt_blocks` pointers), and `arrow_device_array_to_dlpack` bridges dense numeric GPU columns to `DlTensorHandle` zero-copy while propagating `sync_event`.
4. **Stream Pull**: `cm_arrow_stream_next` treats `out.array.release == NULL` as the Arrow C spec end-of-stream sentinel (`None`), and extracts `stream->get_last_error(stream)` into a C-owned string copied to `Str` (`docs/design/FFI_DESIGN.md` §18 D5) on error.

#### (c) Six Native Backend Adapters (`0` Mandatory Build-Host GPU SDKs)

All six adapters follow the `std/onnx/cm_onnx.c` pattern (`DECISIONS 119.2`): `link = "dl"` (Linux) or `link` omitted when no `-l<name>` flags are needed (macOS), `header = "dlfcn.h"`, `c_sources = ["cm_<backend>.c"]`. Missing shared libraries return `Err(GpuError::LibraryNotFound)` or `Err(GpuError::BackendUnavailable)` cleanly under Tier-1 parity (`DECISIONS 118.64` ruling 3). Every adapter ships a C11 mock library (`mock_<backend>.c`) compiled into `scratch/` for `caiman bind test --sanitize`.

| Backend | `[foreign.X]` Manifest | Loaded Library (`dlopen` override + defaults) | Handles (`closes:`) | Synchronous (F2) vs Pool (`blocking: true` F3) | Key Zero-Copy / ABI & Hardening Contract |
|---|---|---|---|---|---|
| **GGML** | `[foreign.Ggml]`<br>`link = "dl"`<br>`header = "dlfcn.h"`<br>`c_sources = ["cm_ggml.c"]` | `CAIMAN_GGML_LIB`, `libggml.so` / `.dylib` / `libggml-base.so` | `GgmlBackend`, `GgmlBuffer`, `GgmlContext` | **F2:** `init`, `new_tensor`, `tensor_set/get`<br>**F3 (`blocking: true`):** `cm_ggml_graph_compute_id` | Bridges `ggml_tensor->data` + `ne[4]`/`nb[4]` to `DlTensorHandle` (`F32`, `F16`, `Q4_0`, `Q8_0`); `isolation = "worker"` optional for untrusted GGUF files. |
| **ONNX Runtime** *(extends `std/onnx`)* | `[foreign.Onnx]` *(extends `std/onnx/caiman.toml`)* | `CAIMAN_ORT_LIB`, existing `std/onnx` probe list | `OrtSession`, `OrtIoBinding`, `OrtDeviceValue` | **F2:** `CreateIoBinding`, `BindInput`, `BindOutputToDevice`, `CreateTensorWithDataAsOrtValue`<br>**F3 (`blocking: true`):** `cm_onnx_run_binding_id` | Adds `OrtIoBinding` to eliminate per-call `malloc`+`memcpy` bounce; caches `dlopen`/`OrtEnv` safely with atomic refcount; validates finiteness before `to_int` in OCR decoding; preserves `Classified[Str]` (`E0406`/`E1002`). |
| **FAISS / USearch** | `[foreign.VecIdx]`<br>`link = "dl"`<br>`header = "dlfcn.h"`<br>`c_sources = ["cm_vecidx.c"]` | `CAIMAN_FAISS_LIB` / `CAIMAN_USEARCH_LIB` | `VectorIndex` | **F2:** `vidx_dim`, `vidx_len`, `vidx_save/load`<br>**F3 (`blocking: true`):** `cm_vidx_add_batch`, `cm_vidx_search_batch` | Wraps HNSW (`USearch`) / IVF-PQ (`FAISS` C API) behind F3; accepts `int8`/`f16`/`f32` (`std/embed_int8` compatible); supports `Classified[Int]` doc IDs / `opaque` results for biometric/PII corpora. |
| **cuBLAS / CUDA** | `[foreign.Cuda]`<br>`link = "dl"`<br>`header = "dlfcn.h"`<br>`c_sources = ["cm_cuda.c"]` | `CAIMAN_CUDA_LIB` (`libcuda.so.1` / `libcudart.so`), `CAIMAN_CUBLAS_LIB` | `DeviceContext`, `DeviceStream`, `DeviceTensor`, `ReadOnlyTensor`, `PinnedHostBuffer`, `InFlightTicket`, `CommandBatch`, `ClassifiedDeviceTensor` | **F2 (non-blocking enqueue):** `cuCtxCreate`, `cuMemAllocAsync`, `cuMemcpyHtoDAsync`, `cublasSgemm_v2`, `cuEventRecord`<br>**F3 (`blocking: true`):** `cm_cuda_event_wait_id` | F3 workers **must** call `cuCtxSetCurrent(job->cu_ctx)` per job; `DeviceStream` binds `cublasSetStream_v2`; returns `BackendUnavailable` on macOS / non-NVIDIA Linux (`118.64`). |
| **Apple Metal / Accelerate** | `[foreign.Metal]`<br>`header = "dlfcn.h"`<br>`c_sources = ["cm_metal.c"]` | `Metal.framework`, `Accelerate.framework`, `libobjc.A.dylib` via `dlopen` | `DeviceContext`, `DeviceTensor`, `PinnedHostBuffer`, `InFlightTicket`, `ClassifiedDeviceTensor` | **F2:** `newBufferWithLength`, `commit`, `vDSP_mmul` (short)<br>**F3 (`blocking: true`):** `cm_mtl_wait_completed_id`, `BNNSGraphContextExecute` | Uses C11 `objc_msgSend` via `dlsym` (`0` `.m` compile flags). Uses `MTLResourceStorageModeShared` ONLY for non-classified `PinnedHostBuffer`; `ClassifiedDeviceTensor` mandates `MTLStorageModePrivate`. `#ifndef __APPLE__` returns `BackendUnavailable`. |
| **Vulkan Compute** | `[foreign.Vulkan]`<br>`link = "dl"`<br>`header = "dlfcn.h"`<br>`c_sources = ["cm_vulkan.c"]` | `CAIMAN_VULKAN_LIB`, `libvulkan.so.1` / `libMoltenVK.dylib` | `DeviceContext`, `DeviceStream`, `DeviceTensor`, `InFlightTicket`, `ClassifiedDeviceTensor` | **F2:** `vkAllocateMemory`, `vkBindBufferMemory`, `vkQueueSubmit`<br>**F3 (`blocking: true`):** `cm_vk_wait_fence_id` | Cross-platform Tier-1 GPU compute (`aarch64-linux-gnu`, `x86_64-linux-gnu`, `aarch64-macos` via MoltenVK). Internal `pthread_mutex_t` serializes `vkQueueSubmit` per host-sync spec. |

### 3.3 Complexity Ratchet (`+0` Delta Verification)

| Existing Mechanism | Compiler Location | GPU / Tensor FFI Reuse | Reused Error Code |
|---|---|---|---|
| `@foreign(lib:, reason:, symbol:, closes:)` + `[foreign.X]` | `prototype/src/types.rs` | Registers DLPack/Arrow/GPU handles and C11 shims | `E0707`, `E1502`, `E1505` |
| `@foreign(..., blocking: true, deadline: N)` (`B-974`) | `lanes/queue/316-ffi-f3-blocking-pool.md` (`relay-protocol/work/B-974/SPEC.md`) | Offloads blocking GPU fence waits, VRAM zeroization waits, GGML/ORT/FAISS runs to OS pool | `E0803`, `E0301`, `E1102` |
| `resource type H closes GpuError { }` + `with h = expr` | `prototype/src/cgen.rs`, `prototype/src/cgen_mir.rs` | Linear VRAM/stream/context/ticket ownership & `on_unwind` cleanup | `E0107`, `E0501`, `E0502`, `E0503`, `E0403` |
| `own` moves + `borrow` (`E0118`) | `prototype/src/types.rs` | `DeviceTensor` $\to$ `InFlightTicket` $\to$ `DeviceTensor` state transitions & sync borrow checks | `E0102`, `E0118`, `E0103`, `E0105` |
| `opaque = [...]` + `caiman.lock` + `Classified[T]` | `prototype/src/types.rs`, `prototype/src/audit.rs` | Hides `ClassifiedHostTensor` / raw metadata, pins ABI headers, enforces PII taint | `E0706`, `E0406`, `E1002`, `E1401` |

---

## Part 4 — Compile-Time VRAM Memory & Concurrency Safety Model (Zero-GC)

### 4.1 Stage-F2 `@foreign` Handle Hierarchy

Inspection of `prototype/src/cgen.rs:9026-9045` and `prototype/src/cgen_mir.rs:7704` establishes why GPU handles **must** be Stage-F2 `@foreign resource type` declarations rather than pure-Caiman `resource type` structs: on non-`@foreign` resources, `.close()` and `with` exit only clear the local variable binding and do not run a custom C destructor on normal exit. Only `@foreign(..., closes: c_fn) resource type H closes E { }` triggers `handle_close_code` (`c_fn(p)`) on **all four** exit paths: explicit `.close()`, `with` exit, `?`/`return`, and riverflow cancellation `on_unwind`.

```caiman
enum GpuError {
    LibraryNotFound, BackendUnavailable, OutOfVram, DeviceLost,
    ShapeMismatch, DTypeMismatch, InvalidAlignment, Timeout,
    QueueFull, Cancelled, ForeignCrashed, AuditRefused, InvalidInput,
}
impl Error for GpuError { code: "gpu", retryable: false, personal: false }

// 1. Device / Context (owns atomic child refcount so context outlives children even if closed first)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: clears user bit on cm_gpu_ctx; destroys driver context when atomic child refcount reaches 0", closes: cm_gpu_ctx_close)
resource type DeviceContext closes GpuError { }

// 2. Command Stream / Queue (holds atomic ref on parent cm_gpu_ctx)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: retires stream to deferred-reclaim queue until last fence signals", closes: cm_gpu_stream_close)
resource type DeviceStream closes GpuError { }

// 3. Mutable Idle GPU Tensor (Ready state; tracks per-stream dependency fence slots)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: frees VRAM immediately if idle, or enqueues (ptr, deleter, fences) into deferred-reclaim queue if unsignaled", closes: cm_gpu_tensor_close)
resource type DeviceTensor closes GpuError { }

// 4. Immutable Shared Weights Tensor (atomic refcount; safe concurrent read across streams)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: atomically decrements ReadOnlyTensor refcount; defers VRAM free until last referencing fence signals", closes: cm_gpu_ro_close)
resource type ReadOnlyTensor closes GpuError { }

// 5. Pinned / Page-Locked Host DMA Buffer (non-classified only; never shared for Classified)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: unpins/frees DMA buffer immediately if idle, or defers until DMA fence signals", closes: cm_gpu_pinned_close)
resource type PinnedHostBuffer closes GpuError { }

// 6. Linear In-Flight GPU Operation Ticket (Busy state; consumes moved tensors/buffers)
@foreign(lib: Gpu, reason: "O(1) non-blocking unwind close: transitions moved buffers to Retired and enqueues them with fence events onto deferred-reclaim queue (NEVER blocks shard)", closes: cm_gpu_ticket_close)
resource type InFlightTicket closes GpuError { }

// 7. Multi-Tensor Command Batch Builder (avoids handles-in-structs E1505)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: retires bound tensors to deferred-reclaim queue if aborted before submit", closes: cm_gpu_batch_close)
resource type CommandBatch closes GpuError { }

// 8. Classified VRAM Tensor (private non-host-mappable VRAM; mandatory zero-on-free)
@foreign(lib: Gpu, reason: "O(1) non-blocking close: schedules stream-ordered VRAM zero-fill + deferred free/zeroize before allocator reuse (never leaks plaintext VRAM)", closes: cm_gpu_classified_tensor_close)
resource type ClassifiedDeviceTensor closes GpuError { }
```

### 4.2 Honest `borrow` (`E0118`) vs Linear `own` State-Transition Analysis

| Safety Property | Enforced by `borrow` + `E0118` (`R-VAR-4`)? | Compiler Reality (`prototype/src/types.rs`) |
|---|---|---|
| No aliasing of `borrow` + `var`/`move` within one synchronous call (`tensor_upload_sync`) | **YES (`E0118`, `E1409`)** | `lent_roots`, `view_lends`, and `lent_check` keep borrowed roots live until the end of the call expression. |
| No aliasing between a live `let` borrow and a subsequent mutation/move before last use | **YES (`E0118`)** | Two-pass liveness rejects mutating/moving while a `borrow` view still has a later read on any CFG path. |
| `borrow` cannot escape into structs, enums, channels, or spawned riverflows | **YES (`E0103`, `E0105`)** | Second-class borrows have no heap or cross-call storage. |
| **Preventing Caiman from reading, mutating, or closing a buffer AFTER `gpu_enqueue(...)` returns while GPU DMA/kernel is still in flight** | **NO — `borrow` expires at `;`!** | Caiman intentionally has **no Rust-style `'a` lifetimes** (`DECISIONS 41.2`). Once `gpu_enqueue` returns, `types.rs` sees zero active borrows, so the next line could write or `.close()` the buffer, causing a GPU UAF! |

**Exact Solution (`+0` Checker Rules): Linear State-Transition (`own` Move-In / Move-Out) + Handle Shell-Detach Invariant + Multi-Tensor `CommandBatch`:**
1. **Handle Shell-Detach Invariant (`+0` `E1505` changes)**: Because `@foreign` C functions forbid taking a `resource type H` by value (`E1505`), safe Caiman wrappers (`gpu_upload_async`, `gpu_batch_bind_rw`) declare `own t: DeviceTensor` on their Caiman `fn` signature (parameter modes belong on `fn` declarations, never on call-site arguments), pass `t` as `borrow` into an internal `@foreign` C helper that detaches `cm_gpu_buf*` (nulling `t->inner`) into the `CommandBatch` or `InFlightTicket`, and immediately execute `discard t.close()` in Caiman so `cm_gpu_tensor_close` frees only the empty outer Caiman shell. Any subsequent Caiman access to the moved binding fails compilation with **`E0102` (use after move)**.
2. **Multi-tensor kernels (`CommandBatch`)**: Since `docs/design/FFI_DESIGN.md` §18 Rule 1 forbids handles inside structs/`Vec`, `gpu_batch_begin(stream)` creates a `CommandBatch` handle; `gpu_batch_bind_rw(batch, t)` and `gpu_batch_bind_ro(batch, w)` detach/move `t` into the C batch array (consuming `t` via `E0102`) and atomically increment `w`'s `ReadOnlyTensor` refcount; `gpu_batch_submit(batch)` moves `batch` into an `InFlightTicket`.
3. **Reclaim on `gpu_await` (`Stage F3`)**: `gpu_await_batch(ticket)` moves `ticket`, detaches a generation-tagged `ticket_id: Int` on the scheduler thread, suspends the riverflow in **Stage F3 (`blocking: true`)** until the GPU fence completes (or times out), and returns the completed `CommandBatch` handle so `gpu_batch_take(batch, slot)` hands back each `DeviceTensor` cleanly before `discard ticket.close()`.
4. **Parent `DeviceContext` Refcounting**: Every child increments `ctx->refcnt` atomically on creation and decrements on close; even if `ctx.close()` runs early, the driver `CUcontext`/`MTLDevice`/`VkDevice` survives until the last child closes.

### 4.3 CRITICAL INVARIANT: Non-Blocking `O(1)` `close()` & `on_unwind` + Deferred VRAM Reclamation

Caiman's cooperative scheduler (`runtime/rt_sched.h`) runs **one thread per shard**, and `rt_next_unwind` runs `on_unwind` with a finite operation budget (`rt_tick` $\to$ `longjmp(rt_abandon_jb, 1)` on timeout) while Stage-F2 C closers `void fn(void*)` execute synchronously on the shard thread.

**Hard Rule:** **`close()` and `on_unwind` MUST be `O(1)` non-blocking on the cooperative scheduler thread! They MUST NEVER call `cudaStreamSynchronize`, `cuEventSynchronize`, `vkWaitForFences`, `vkQueueWaitIdle`, or `[MTLCommandBuffer waitUntilCompleted]` inside `on_unwind` or any `closes:` C closer.** Blocking inside `close()`/`on_unwind` freezes every riverflow on the shard (and budgeted `on_unwind` timeout abandonment leaks VRAM).

**Two-Path Synchronization & Reclamation Architecture:**

1. **Normal Path (`gpu_await*` / `gpu_classified_close_sync` via Stage F3 `blocking: true`, `B-974`)**:
   - All blocking GPU fence waits (and synchronous VRAM zeroization verification) execute inside the **Stage F3 OS worker pool (`blocking: true, deadline: N`)** using generation-tagged `ticket_id` (`Int64`, zero `borrow Handle` across F3, `E1505`-clean), OR via reactor-registered completion fds (`eventfd` / `kqueue` / `VK_KHR_external_fence_fd` / CUDA host callback signaling a pipe).
   - **CUDA TLS Rule**: F3 workers bind `cuCtxSetCurrent(job->cu_ctx)` at the start of every CUDA F3 job (`O4`).
   - **Non-Cancellation & Orphan Reclamation (`R-CAN-3`, `B-974` D4–D6)**: On riverflow cancel or `deadline` expiry (`Err(GpuError::Timeout)`), the F3 slot marks `ticket_id` as **orphaned**; the F3 worker leaves VRAM alive until the hardware fence actually signals, and only then releases/zeroizes it—guaranteeing **zero GPU UAF across cancellations and timeouts**. F3 workers never touch `rt_blk`, `rt_alloc`, `rt_task`, or `rt_host_close`.
2. **Emergency / Unawaited Path (`with` early exit, `.close()`, or `on_unwind` while fences are unsignaled)**:
   - Every `DeviceTensor` / `ClassifiedDeviceTensor` / `PinnedHostBuffer` tracks a small fixed array of active **`(stream_id, fence_event)` dependencies** updated on every `gpu_*` op (covering multi-stream reads/writes, e.g., tensor closed while another stream still reads it).
   - When `cm_gpu_*_close` runs on the shard thread:
     - **Fast path (all fences already signaled via non-blocking `cuEventQuery` / `vkGetFenceStatus` / `MTLCommandBuffer::status`)**: if `zeroize_flag` is zero, free immediately in `O(1)`; if `zeroize_flag` is set, push to the async zeroize+free path below.
     - **Deferred path (any fence unsignaled OR `zeroize_flag` set)**: transition the control block to `Retired` and either:
       - **Stream-ordered async path** (CUDA `cudaMemsetAsync` + `cudaFreeAsync` after `cudaStreamWaitEvent` across dependent streams), **OR**
       - **C-side Deferred-Reclaim Queue**: push `(ptr, deleter, fence_events[0..k], zeroize_flag)` into a lock-free / mutex-guarded C11 queue in `O(1)`. An F3 reaper job, shard idle poll hook, or process shutdown drains entries **only after** all recorded `fence_events` have signaled (executing VRAM zeroization first when `zeroize_flag` is set).

### 4.4 `Classified[T]`, Non-Host-Mappable VRAM & Taint Propagation (`+0` Compiler Changes)

1. **Host Decoded Outputs (`Classified[Str]` / `Classified[Int]`)**: Inference decoders (`gpu_ocr_decode`, `gpu_biometric_match_id`) return `Result[GpuError, Classified[Str]]` / `Classified[Int]`, enforced by `E0406` (`log`/`print`/`__unit`/`__bench`), `E1002` (`disk_write`), and `E1401` (`==`). Unwrapping requires `cls_reveal_*` (`with Suspend`) over an audited `Channel[RevealEntry]` (`Err(GpuError::AuditRefused)` on full channel).
2. **Classified Host Envelope (`unique type ClassifiedHostTensor`)**: Declared as `unique type ClassifiedHostTensor { buf: Bytes, audit_tag: Classified[Int] }` (since it holds `buf: Bytes`, a plain `struct` triggers `E0109`) and listed in `opaque = ["ClassifiedHostTensor"]` in `caiman.toml`. Because `holds_wrapper` (`prototype/src/types.rs:11703`) walks struct fields recursively and `opaque` forbids field extraction (`E0706`), `ClassifiedHostTensor` inherits full `E0406`/`E1002`/`E1401` protection with `+0` compiler modifications (`O6`). Host staging buffers use `explicit_bzero` / `memset_s` before free and `MADV_DONTDUMP` (`mlock` where permitted) so secrets never land in core dumps or swap.
3. **Private Non-Host-Mappable VRAM (`ClassifiedDeviceTensor`)**:
   - **NEVER** allocates `MTLStorageModeShared` or `cudaMallocManaged` (which live in host-mappable DRAM exposed to swap/core dumps). Uses strictly **private device memory** (`MTLStorageModePrivate` on Apple Silicon, discrete non-host-mapped `CUdeviceptr` / `DEVICE_LOCAL_BIT` without `HOST_VISIBLE_BIT` on CUDA/Vulkan).
   - **Taint Propagation**: Every GPU kernel signature taking `borrow ClassifiedDeviceTensor` or `own ClassifiedDeviceTensor` **requires its output tensor to be `ClassifiedDeviceTensor`** (typed API boundary, `+0` checker rules) and forbids `dlpack_export` or `copy_to_host` into raw `Bytes`/`Str`/`DeviceTensor` without an audited reveal/redaction boundary (`E0406`/`E1002`/`E1401`).
   - **VRAM Scrubbing Before Pool Reuse**: Before returning pages to the driver/pool allocator, the deferred-reclaim / F3 close path executes `cuMemsetD8Async(dev_ptr, 0, len, stream)` + fence wait (CUDA), `MTLBlitCommandEncoder::fillBuffer(..., 0)` + completion (Metal), or `vkCmdFillBuffer(..., 0)` + fence wait (Vulkan). GPU kernels consuming `ClassifiedDeviceTensor` append a post-kernel threadgroup/shared-memory zeroing epilogue where hardware permits, and multi-tenant GPU sharing requires explicit isolation policy.
4. **`caiman --audit` Visibility (`prototype/src/audit.rs`)**: Every `@foreign` GPU function, `closes:` closer, `opaque` / `classified_fields` boundary, and `cls_reveal_*` site is emitted deterministically in `--audit` and `--audit --json`.

---

## Part 5 — Open Decisions (`O1`–`O12`) & Verification Plan

### 5.1 Open Decisions (`O1`–`O12`)

| ID | Question | Options | Trade-offs | Recommendation | Reversal Trigger |
|---|---|---|---|---|---|
| **O1** | **DLPack ABI version:** v0.8 (`DLManagedTensor`) vs v1.0 (`DLManagedTensorVersioned`)? | **(A)** v0.8 only<br>**(B)** v1.0 canonical + v0.8 inbound shim adapter<br>**(C)** v1.0 only | (A) lacks `flags` (`READ_ONLY`, `IS_COPIED`). (C) breaks older C runtimes emitting v0.8. (B) enforces v1.0 `READ_ONLY` safety while accepting v0.8 producers via `cm_dlpack_box`. | **(B) v1.0 canonical (`DLManagedTensorVersioned`) + v0.8 inbound shim adapter.** | If all target runtimes standardize strictly on v1.0 or dual-box logic introduces ABI maintenance bugs. |
| **O2** | **Async in-flight GPU buffer safety:** linear `own` ticket consumption vs runtime stream refcounting behind `borrow`? | **(A)** Runtime refcounting behind `borrow`<br>**(B)** Linear `own` state-transition (`DeviceTensor` $\to$ `InFlightTicket` $\to$ `DeviceTensor`) + `ReadOnlyTensor` atomic refcount | (A) cannot prevent CPU/GPU data races on `PinnedHostBuffer` after `gpu_enqueue` returns. (B) enforces exclusive ownership at compile time (`E0102`/`E0107`) with `+0` checker changes. | **(B) Linear `InFlightTicket` state-transition + `CommandBatch` + `ReadOnlyTensor` atomic refcount.** | If linear `InFlightTicket` threading adds >30% boilerplate in real kernels, explore scoped `gpu_with_stream` helpers or post-v1 region lifetimes. |
| **O3** | **Tier-1 GPU compute baseline:** Metal native + CUDA + Vulkan fallback vs Vulkan-only? | **(A)** Vulkan-only (MoltenVK on macOS)<br>**(B)** Vulkan cross-platform Tier-1 baseline + native Metal on macOS (`Private` for Classified, `Shared` for Pinned) + `dlopen` CUDA/cuBLAS | (A) loses Apple Silicon `Accelerate`/`BNNS` and native Metal. (B) provides Tier-1 parity across Linux (`aarch64`/`x86_64`) and macOS plus NVIDIA acceleration when present. | **(B) Vulkan Tier-1 baseline + native Metal on macOS + `dlopen` CUDA/cuBLAS.** | If MoltenVK vs Metal divergence causes Tier-1 test parity failures, standardize `std/gpu` conformance on Vulkan + CPU fallback. |
| **O4** | **Stage F3 thread affinity for CUDA TLS contexts:** stateless F3 pool (`cuCtxSetCurrent` per job) vs thread-affine worker? | **(A)** Stateless `B-974` pool + `cuCtxSetCurrent(job->cu_ctx)` per CUDA job<br>**(B)** Pin each `DeviceContext` to a dedicated OS thread | (A) works with `B-974` unmodified (`0` runtime changes); CUDA Driver API supports context migration. (B) is needed only if a library breaks across thread hops. | **(A) Stateless `B-974` pool + explicit `cuCtxSetCurrent` per CUDA job.** | If profiling shows `cuCtxSetCurrent` >5% of short kernel waits or a driver crashes across OS thread hops (`docs/design/FFI_DESIGN.md` §8). |
| **O5** | **VRAM zeroize-on-free policy:** always zeroize all `DeviceTensor`s vs distinct `ClassifiedDeviceTensor`? | **(A)** Zeroize every `DeviceTensor`<br>**(B)** Distinct `ClassifiedDeviceTensor` (always zeroized + private VRAM) vs plain `DeviceTensor` (fast free) | (A) adds an extra GPU `memset` + fence wait on public models. (B) keeps public inference zero-overhead while guaranteeing compile-time separation (`E1401`) and mandatory scrubbing for secrets. | **(B) Distinct `ClassifiedDeviceTensor` + plain `DeviceTensor`.** | If a strict compliance profile mandates scrubbing all GPU memory, gate with manifest/env flag `CAIMAN_GPU_ZERO_ON_FREE=1`. |
| **O6** | **Extending `Classified[T]` to `Bytes` & `DeviceTensor`:** `opaque` wrapper + `ClassifiedDeviceTensor` vs widening `types.rs`? | **(A)** Keep `types.rs` unchanged (`Classified[Int\|Str]`), use `opaque ClassifiedHostTensor` + `ClassifiedDeviceTensor`<br>**(B)** Widen `classified_payload` in `types.rs` | (A) requires `+0` compiler changes today (`E0406`/`E1002`/`E0706` work now). (B) improves ergonomics across packages but changes `types.rs`, `cgen_mir.rs`, and `std/classified.cm`. | **(A) for pre-v1 / `B-2375` (`+0` compiler delta); revisit (B) if >2 std packages duplicate the wrapper.** | If `std/crypto`, `std/tls`, and `std/gpu` all duplicate `opaque { buf: Bytes, tag: Classified[Int] }`, open a dedicated lane to admit `Classified[Bytes]`. |
| **O7** | **Canonical hybrid tabular + tensor interchange:** Arrow vs DLPack? | **(A)** DLPack only<br>**(B)** Arrow only<br>**(C)** Arrow for columnar/tabular/strings/nulls + zero-copy `ArrowDeviceArray` $\leftrightarrow$ `DLTensor` bridge | (A) cannot express nulls, UTF-8 string columns, or schemas. (B) lacks native adoption in GPU tensor kernels compared to DLPack. (C) covers both cleanly over one `cm_gpu_buf` control block. | **(C) Dual boundary: Arrow for columnar ETL + DLPack for dense N-D tensor kernels, bridged zero-copy.** | If maintaining two shims duplicates >50% of device/sync logic, unify behind one internal `cm_gpu_buf` header and thin adapters. |
| **O8** | **Tensor shape & dtype validation:** compile-time N-D dependent types vs FFI boundary checks? | **(A)** Const-generic N-D shapes (`Tensor[F32, 4, 128]`) in `types.rs`<br>**(B)** Dynamic boundary validation (`Result[GpuError, ...]`) | (A) violates `DECISIONS 119.1` ("deep N-D tensor type systems stay post-v1") and bloats `docs/spec/CORE_CALCULUS.md`. (B) matches `std/onnx` and dynamic batching with `+0` ratchet cost. | **(B) Dynamic shape/dtype metadata validation at the FFI boundary.** | Post-v1 only (`103.23` / `119.1`): if Caiman adds native GPU kernel compilation, revisit const-ranked `Tensor[T, R]` shapes. |
| **O9** | **`--emit-c-lib` bundling with GPU/DLPack symbols:** keep `@export` F1 CPU-only vs direct DLPack ABI? | **(A)** Keep `@export` strictly F1-pure CPU (`docs/spec/STD_EXPORT_C_LIB.md`)<br>**(B)** Extend `@export` to accept `DlTensorHandle` / `ArrowDeviceArray` | (A) preserves freestanding `.a` exports (`0` GPU/scheduler coupling). (B) breaks freestanding guarantees and pulls F4/F5 release-callback hazards into static `.a` libs. | **(A) Keep `@export` strictly F1-pure CPU; bridge GPU/DLPack via host-side C shims or `std/` packages.** | If embedded/mobile callers need zero-copy Metal/NNAPI output from a Caiman `.a` lib without `var Bytes`, design a dedicated `@export(abi: dlpack)` mode. |
| **O10** | **Untrusted C/C++ ML engine fault isolation (`B-2375`):** `inproc` `dlopen` vs `isolation = "worker"`? | **(A)** `inproc` only (`SIGSEGV` aborts host)<br>**(B)** `inproc` default for audited C11 kernels (`dlpack`, `arrow`, `embed_int8`) + opt-in `isolation = "worker"` (`Err(ForeignCrashed)`) | (A) risks broker outage on untrusted GGUF/ONNX parsers or driver bugs. (B) gives zero IPC overhead on hot paths while isolating crash-prone engines via supervised worker + shm / Arrow IPC. | **(B) Dual mode in `.cbind.toml`: `inproc` default, `isolation = "worker"` opt-in.** | If cross-process GPU handles (CUDA IPC / DMA-BUF / `IOSurface`) prove too non-portable, restrict `isolation = "worker"` to CPU shared-memory Arrow/DLPack buffers. |
| **O11** | **LinUCB pure-Caiman `d <= 32` cap vs Stage-F1 SIMD BLAS-2 fallback (new from audit):** how should `std/mlfraud/bandit` support `d > 32`? | **(A)** Uncapped pure-Caiman `Vec`/`Bytes` loops (risks `100–300+ us` at `d >= 64` from per-element `rt_vec_oob` / `rt_bytes_chk` and missing `restrict`)<br>**(B)** Cap pure-Caiman LinUCB to `d <= 32` (`< 50 us`, default `d = 16` `< 5 us`) and provide `[foreign.MlFraudSimd]` C11 Stage-F1 BLAS-2 kernel (`cm_linucb_score_update` + bit-exact `.cm` stand-in) for `d > 32` | (A) misses the `< 50–200 us` SLA on high-dimensional contexts (`d >= 64`) until MIR C codegen gains loop bounds-check hoisting and `restrict`. (B) guarantees `< 50 us` across all dimensions while preserving 0-diff stand-in parity and `--emit-c-lib` C11 portability. | **(B) Cap pure-Caiman LinUCB at `d <= 32` (default `d = 16`) + Stage-F1 C11 SIMD BLAS-2 fallback (`d > 32`) with bit-exact `.cm` stand-in.** | When MIR C codegen implements loop-invariant bounds-check hoisting + `restrict` and benchmarks confirm pure-Caiman `d = 64, A = 8` stays `< 50 us` on Tier-1 hosts. |
| **O12** | **`std/mlfraud` C-ABI zero-copy `rt_bytes` view & thread-safe `--emit-c-lib` mode (new from audit):** require hardening before multi-threaded C/Go/mobile use? | **(A)** Ship `std/mlfraud` `@export` over current single-threaded `--emit-c-lib` (`2x memcpy` + global `rt_blocks`)<br>**(B)** Gate multi-threaded `@export` production use on fixing `--emit-c-lib` (`call_once` init, no `stdout`/signal hijack, TLS error slot without `exit(1)`, zero-copy non-owning `rt_bytes` view for fixed-cap `borrow`/`var Bytes`, `#pragma STDC FP_CONTRACT OFF` + `c_sources` manifest) | (A) breaks `< 50 us` (copies `1.6–2 MB` twice per call) and causes `SIGSEGV`/heap corruption under concurrent pthreads/Go cgo callers. (B) unlocks true `0`-alloc `< 50 us` thread-safe embedded libraries across C, Go, Rust, and mobile hosts. | **(B) Gate multi-threaded `--emit-c-lib` `std/mlfraud` deployment on the zero-copy + thread-safe runtime ABI prerequisites (§2.5).** | Never waived for multi-threaded callers; single-threaded embedded callers may use `--emit-c-lib` early only with explicit single-thread caller contract. |

---

### 5.2 Verification & Gate Plan

Every implementation lane delivering `std/mlfraud`, `std/dlpack`, `std/arrow`, `std/gpu`, `--emit-c-lib` hardening, or `caiman bind` (`B-2375`) over `B-974` must pass:

1. **Ratchet & Non-Importer Identity**: `tools/complexity_ratchet.py` confirms `+0` keywords, `+0` contextual words, `+0` error codes, `+0` grammar productions; `cargo test --test emit_c_identity` stays byte-identical for non-importing programs.
2. **`std/mlfraud` Verification Matrix (`T1`–`T6`)**:
   - **T1 (Unit & Edge Bounds)**: `CAIMAN_LINT=deny caiman-proto test std/mlfraud/*.cm --engine both --sanitize` covering empty, 1-element, `max_cap`, `NaN`/`±Inf`, negative timestamps, `2^62` counter saturation, forged slab headers, and `max_params <= 6`.
   - **T2 (Bit-Exact Parity)**: AST interpreter vs `--run-c --from-mir` (`-O2 -ffp-contract=off`) vs seeded Python 3 stdlib oracle across a 2,000-event transactional event stream (`max_diff == 0` bits on trees/sketches/LinUCB/conformal; $\le 4\text{ ULP}$ on `num_ln`/`num_pow`).
   - **T3 (Zero Post-Init Alloc)**: `CAIMAN_STATS=1` at `n = 10` vs `n = 5,000` events asserts **`alloc_grow == 0`** and identical `peak_live_bytes`.
   - **T4 (`--emit-c-lib` Standalone & Concurrent C11 Driver)**: `ar rcs libmlfraud.a` + multi-threaded C11 pthreads stress harness under ASan/UBSan/LSan (`detect_leaks=1`), verifying `0` leaks, `0` races, `0` `exit(1)` aborts on malformed inputs, and bit-exact parity.
   - **T5 (PII & Safety Compile-Fail)**: `Classified[Str]` PAN to `print`/`log` (`E0406`), `disk_write` (`E1002`), full `DropNewest` audit (`Err(FraudErr::AuditRefused)`), `E0113` slab checks.
   - **T6 (Latency Bench)**: `caiman-proto bench` (`-O2 -ffp-contract=off`) confirming fast path `< 50 us` and worst-case path `< 200 us` with full provenance.
3. **`std/tensor` & `std/gpu` Sanitizer + Tier-1 Gate**:
   - `caiman bind test --sanitize` running mock shared libraries (`mock_dlpack`, `mock_arrow`, `mock_cuda`, `mock_metal`, `mock_vulkan`, `mock_ggml`, `mock_vidx`) under ASan + UBSan + LSan (`0` leaks, `0` UAF across async unwind, multi-stream deferred reclaim, timeout orphan reclamation, and `ClassifiedDeviceTensor` zero-on-free).
   - Compile-fail tests for `E0107` (unclosed tensor/ticket/context), `E0102` (use of `DeviceTensor` after move into `InFlightTicket`/`CommandBatch`), `E0118` (aliased synchronous borrow), `E0406`/`E1002`/`E0706` (`ClassifiedHostTensor`), and `E0803`/`E1505` (Stage-F3 missing deadline or `borrow Handle` in `blocking: true`).
   - **Tier-1 Parity (`DECISIONS 118.64`)**: serialized via `python3 tools/host_lease.py`, both `bash tools/macos_check.sh` (`MACOS: PASS` with Homebrew LLVM clang LSan) and Linux arm64 VM `pre_push.sh` (`PRE-PUSH: PASS`), plus explicit assertions that probing an OS-absent backend returns `Err(GpuError::BackendUnavailable)`.
