# std/mlseq: Pure-Caiman sequence decoding, rankers, and split conformal risk control

Status: current
Area: stdlib
Covers: std/mlseq/caiman.toml, std/mlseq/viterbi.cm, std/mlseq/rankers.cm, std/mlseq/conformal.cm, prototype/tests/mlseq_pkg.rs

`std/mlseq` is a layer-2 nested standard package (`depends = ["std"]`, `shared = ["std"]`) providing pure-Caiman sequence decoding (Linear-Chain CRF + Viterbi in IEEE-754 `Float` log-domain and integer `milliLog2` fixed-point), dense/residual/factorization rankers (`MLP2`, `Wide-and-Deep`, `O(k * d)` `FM2`), and Split Conformal Risk Control prediction sets and abstention. It uses only deterministic IEEE-754 operations and `std.num`, runs identically on the interpreter and `--emit-c --from-mir` (`-ffp-contract=off`), performs zero heap allocations after caller workspace warmup, and returns typed `Result[MlSeqError, ...]` on every malformed or out-of-range input with zero panics.

Package limits (`std/mlseq/caiman.toml`): `max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`. Per B-2379, `std/mlseq/*.cm` carries no `// core:` entries and makes no changes to `std/caiman.toml` or `CORE_MAP.json`.

## 1. Error Type (`std/mlseq/viterbi.cm`)

All three modules import `viterbi` and return `Result[MlSeqError, ...]`:

```
enum MlSeqError {
    EmptyInput,
    ShapeMismatch,
    NonFinite,
    InvalidParam,
    OutOfRange,
    AllForbidden,
    Overflow,
}
```

`impl Error for MlSeqError { code: "E_MLSEQ", retryable: false, personal: false }`

| Variant | When returned |
| --- | --- |
| `EmptyInput` | `n_states <= 0`, `d_in <= 0`, `d_hidden <= 0`, `d_out <= 0`, or empty `emissions` / `scores` / `x` / `span_scores` |
| `ShapeMismatch` | Vector length does not match `n_steps * n_states`, `n_states * n_states`, `Mlp2Spec`, `WideDeepSpec`, `Fm2Cfg`, or link constraints (`sigmoid` needs `d_out == 1`, `softmax` needs `d_out >= 2`) |
| `NonFinite` | `NaN` or `+Inf` anywhere (and `-Inf` outside allowed transition/init mask positions), or intermediate/final `Float` arithmetic produces a non-finite value |
| `InvalidParam` | Unknown link code, `k < 0` or `k > 16` in `FM2`, `temperature <= 0.0`, `conformal_lambda` outside `[0.0, 1.0]`, `n_bad < 0`, or `max_seg_len <= 0` |
| `OutOfRange` | `is_probs = true` in conformal with any probability or `null_logit` outside `[0.0, 1.0]` |
| `AllForbidden` | Every state or path at a Viterbi/de-gluing step is forbidden by `mask`, `-Inf`, or `MLSEQ_FIXED_FORBIDDEN` |
| `Overflow` | Integer `i64` addition or sentinel boundary (`<= MLSEQ_FIXED_FORBIDDEN`) would overflow in fixed-point Viterbi / de-gluing, or parameter count multiplication overflows `Int` |

## 2. Public Types and Constants

### `std/mlseq/viterbi.cm`
- `MLSEQ_FIXED_FORBIDDEN: Int = -4611686018427387904` (`-2^62`, forbidden state/transition sentinel in `milliLog2`)
- `unique type CrfModel { n_states: Int, init_scores: Vec[Float], transitions: Vec[Float], mask: Vec[Int] }`

### `std/mlseq/rankers.cm`
- `MLSEQ_LINK_IDENTITY: Int = 0`, `MLSEQ_LINK_SIGMOID: Int = 1`, `MLSEQ_LINK_SOFTMAX: Int = 2`
- `MLSEQ_FM2_MAX_K: Int = 16`
- `struct Mlp2Spec { d_in: Int, d_hidden: Int, d_out: Int, link: Int }`
- `struct WideDeepSpec { d_in: Int, d_out: Int, link: Int }`
- `struct Fm2Cfg { w0: Float, k: Int, link: Int }`

### `std/mlseq/conformal.cm`
- `MLSEQ_CONFORMAL_MIN_MARGIN: Float = 0.08`
- `MLSEQ_CONFORMAL_BOUND_NUM: Float = 2.5`
- `struct ConformalCfg { null_logit: Float, temperature: Float, conformal_lambda: Float, n_bad: Int, is_probs: Bool }`
- `enum ConformalDecision { Singleton(Int), MultiSet(Int), Abstain }`

## 3. Public APIs

### Sequence Decoding (`viterbi.cm`)
| Function | Signature Summary | Purpose |
| --- | --- | --- |
| `mlseq_crf_new` | `(n_states, init_scores, transitions, mask) -> Result[MlSeqError, CrfModel]` | Validates and builds a reusable Linear-Chain CRF model (`-Inf` allowed in `init_scores` and `transitions`) |
| `mlseq_crf_viterbi_f64` | `(crf, emissions, ws_f, path_ws) -> Result[MlSeqError, Float]` | CRF Viterbi log-domain decoding with start potentials, hard masks, and workspace reuse |
| `mlseq_viterbi_f64` | `(n_states, emissions, transitions, mask, ws_f, path_ws) -> Result[MlSeqError, Float]` | Stateless IEEE-754 log-domain Viterbi with `mask[p*S+c] == 0` / `-Inf` forbidden transitions |
| `mlseq_viterbi_fixed` | `(n_states, emissions, transitions, mask, ws_scores, path_ws) -> Result[MlSeqError, Int]` | Fixed-point `milliLog2` (`Int`, 0 floats, overflow-safe) trellis Viterbi |
| `mlseq_deglue_viterbi_fixed` | `(max_seg_len, span_scores, ws_dp, splits_out) -> Result[MlSeqError, Int]` | Fixed-point `milliLog2` (`Int`, 0 floats, overflow-safe) noisy-channel / de-gluing segmentation Viterbi |

### Rankers (`rankers.cm`)
| Function | Signature Summary | Purpose |
| --- | --- | --- |
| `mlseq_mlp2_param_len` | `(spec) -> Result[MlSeqError, Int]` | Validates `Mlp2Spec` and returns packed `[W1, b1, W2, b2]` length |
| `mlseq_mlp2_pack` | `(w1, b1, w2, b2, params_out) -> Result[MlSeqError, Int]` | Validates finiteness/shapes and packs MLP2 weights into `params_out` |
| `mlseq_mlp2_score` | `(spec, params, x, ws_hidden, out) -> Result[MlSeqError, Int]` | 2-layer ReLU MLP (`x -> W1*x + b1 -> ReLU -> W2*h + b2 -> link`) into `out` |
| `mlseq_widedeep_score` | `(spec, wide_params, x, deep_out, out) -> Result[MlSeqError, Int]` | Wide-and-Deep residual (`wide_w*x + wide_b + deep_out -> link`) into `out` |
| `mlseq_widedeep_scalar` | `(wide_w, wide_b, x, deep_out, link) -> Result[MlSeqError, Float]` | Scalar Wide-and-Deep residual with optional sigmoid link (0 allocations) |
| `mlseq_fm2_score` | `(cfg, w, v, x, ws) -> Result[MlSeqError, Float]` | `O(k * d)` Order-2 Factorization Machine (`k <= 16`) with optional sigmoid link |

### Split Conformal Risk Control (`conformal.cm`)
| Function | Signature Summary | Purpose |
| --- | --- | --- |
| `mlseq_conformal_margin_req` | `(n_bad) -> Result[MlSeqError, Float]` | Computes required calibration margin `max(0.08, 2.5 / float(n_bad + 1))` |
| `mlseq_conformal_margin_ok` | `(margin, n_bad) -> Result[MlSeqError, Bool]` | Checks `margin >= max(0.08, 2.5 / float(n_bad + 1))` |
| `mlseq_conformal_set` | `(cfg, scores, probs_ws, set_out) -> Result[MlSeqError, Float]` | Computes temperature-scaled probabilities (with `null_logit`), prediction set `set_out`, and top-1 margin |
| `mlseq_conformal_abstain` | `(cfg, scores, probs_ws, set_out) -> Result[MlSeqError, ConformalDecision]` | Returns `Singleton(idx)` if `|C|==1` and calibration margin holds, `MultiSet(sz)` if `|C|>1`, else `Abstain` |
| `mlseq_conformal_should_abstain` | `(d) -> Bool` | Returns `false` only for `ConformalDecision::Singleton(_)` |

## 4. Zero-Allocation Workspace Contract

Every inference routine avoids internal temporary `Vec` literals and clears/reuses caller-supplied `var Vec[...]` workspaces (`vec_clear` preserves capacity; `vec_push` up to that capacity and `vec_pop` perform zero `rt_vec_grow` calls):
- `mlseq_viterbi_f64` / `mlseq_crf_viterbi_f64` / `mlseq_viterbi_fixed`: `ws_f` / `ws_scores` requires `2 * n_states` capacity; `path_ws` requires `n_steps * (n_states + 1)` capacity during forward pass and pops the `n_steps * n_states` backpointers before returning `vec_len(path_ws) == n_steps`.
- `mlseq_deglue_viterbi_fixed`: `ws_dp` requires `2 * (n + 1)` capacity; `splits_out` requires `n` capacity.
- `mlseq_mlp2_score`: `ws_hidden` requires `d_hidden` capacity; `out` requires `d_out` capacity.
- `mlseq_widedeep_score`: `out` requires `d_out` capacity.
- `mlseq_fm2_score`: `ws` requires `2 * k` capacity.
- `mlseq_conformal_set` / `mlseq_conformal_abstain`: `probs_ws` and `set_out` require `K` capacity.

On any `Err(...)`, output buffers (`out`, `path_ws`, `splits_out`, `set_out`) are cleared so callers never observe partial results.

## 5. Mathematical Evaluation Order

All floating-point operations evaluate left-to-right in strict IEEE-754 order with `-ffp-contract=off` (pinned by `caiman-proto test`, `caiman-proto bench`, and `mlseq_pkg.rs`):
- **Viterbi (`mlseq_viterbi_f64`, `mlseq_crf_viterbi_f64`)**: At `t = 0`, `ws_f[s] = init_scores[s] + emissions[s]` (or `emissions[s]`). At `t = 1..T-1` and state `cur`, candidates `prev_dp[p] + transitions[p*S + cur]` are evaluated for `p = 0..S-1` in ascending order; ties are broken deterministically in favor of the **lowest** state index via strict `>` (`cand > best_v` and `ws_f[s] > best_score`).
- **Fixed-point Viterbi (`mlseq_viterbi_fixed`, `mlseq_deglue_viterbi_fixed`)**: Uses checked `i64` addition (`_vt_fixed_add`) and sentinel checks (`> MLSEQ_FIXED_FORBIDDEN`), zero floats, and strict `>` tie-breaking in ascending index/segment-length order.
- **MLP2 (`mlseq_mlp2_score`)**: For hidden unit `h`, `z = b1[h]` then `z = z + W1[h*d_in + j] * x[j]` for `j = 0..d_in-1`, followed by `ReLU(z) = if z > 0.0 { z } else { 0.0 }`. Output unit `o` accumulates `s = b2[o]` then `s = s + W2[o*d_hidden + h] * hidden[h]` for `h = 0..d_hidden-1`, then applies `identity`, `num_sigmoid`, or `nv_softmax`.
- **Wide-and-Deep (`mlseq_widedeep_score`)**: Computes `s = wide_b[o] + sum_j wide_w[o*d_in + j] * x[j]`, adds `deep_out[o]`, then applies the link.
- **Order-2 FM (`mlseq_fm2_score`)**: Single `O(k * d)` pass over `i = 0..d-1` updating `lin = lin + w[i] * x[i]`, `s1[f] = s1[f] + v[i*k + f] * x[i]`, `s2[f] = s2[f] + (v[i*k + f] * x[i])^2`, followed by `pair_sum = sum_{f=0..k-1} (s1[f]*s1[f] - s2[f])` and `lin + 0.5 * pair_sum` (and optional `num_sigmoid`).
- **Conformal (`mlseq_conformal_set`, `mlseq_conformal_abstain`)**: When `is_probs == false`, forms softmax probabilities over `(scores[0..K-1], null_logit) / temperature` using `num_exp(z - max)`. Class `i` enters `set_out` iff `(1.0 - p_i) <= conformal_lambda && p_i > p_null`. Margin is `p_top1 - max(p_top2, p_null)` and singleton acceptance requires `margin >= max(0.08, 2.5 / float(n_bad + 1))`.

## 6. Verification

Verified on `aarch64-macos` with `caiman-proto` (`--lint-report`, `test --engine both --sanitize`, `bench --check-only`, `--emit-c --from-mir` at `MIR-O0`/`MIR-O1` compiled with Homebrew clang `-O0`/`-O2 -ffp-contract=off -fsanitize=undefined,address` and `ASAN_OPTIONS=detect_leaks=1`):
- `CAIMAN_LINT=deny caiman-proto test std/mlseq/{viterbi,rankers,conformal}.cm --engine both --sanitize`: 5/5 test units passed, 0 engine diffs, 0 lint violations across 56 functions and 3 files.
- `cargo test --test mlseq_pkg`: 3/3 tests passed (`package_tests_and_benches_pass_both_engines`, `bit_identical_interp_and_from_mir_sanitizers`, `zero_alloc_after_warmup_stats`).
- Bit-identity: interpreter stdout and `f64::to_bits()` match MIR-C (`MIR-O0`/`MIR-O1`, `cc -O0`/`-O2`) and independent Rust IEEE-754 references across all normal, masked, tie-breaking, fixed-point overflow, and NaN/Inf/malformed cases.
- Post-warmup heap allocations (`CAIMAN_STATS=1`, `cc -O2 -ffp-contract=off`): `n=5` and `n=2000` iterations across all 9 inference APIs yield identical `allocs=42`, `live=6`, `peak_live_bytes=2200`, `alloc_grow=0` (0 heap allocations per call after warmup).
