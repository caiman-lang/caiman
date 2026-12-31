# std/mltrain: native ML training & opaque split firewall (B-2380)

Status: current
Area: spec
Covers: std/mltrain/caiman.toml, std/mltrain/splits.cm, std/mltrain/lbfgs.cm, std/mltrain/train_io.cm, std/mltrain/online_linear.cm, std/mltrain/factor_conformal.cm, prototype/tests/mltrain_pkg.rs

`std/mltrain/` is a layer-2 package (`package = "mltrain"`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`) providing deterministic, pure-Caiman ML training algorithms and a compile-time opaque split firewall (`opaque = ["TrainSplit", "CalSplit", "HoldoutSplit"]`). Every numerical operation uses IEEE-754 `+ - * /`, comparisons, `sqrt`, `abs`, `floor`, `ceil`, `round`, `float`, `to_int`, and `std/num.cm` in fixed loop order so the AST interpreter and `--run-c --from-mir` (`-ffp-contract=off`) produce bit-identical models and outputs.

Scoring & inference contract: [STD_MLSCORE.md](STD_MLSCORE.md). Scalar math: [STD_NUM.md](STD_NUM.md).

## 1. Opaque split firewall, PRNG, and exact Float serialization (`splits.cm`)

`std/mltrain/caiman.toml` marks `TrainSplit`, `CalSplit`, and `HoldoutSplit` as `opaque`:

- Outside `mltrain`, struct literals, field reads, and destructuring of `TrainSplit`, `CalSplit`, or `HoldoutSplit` fail compilation with **`E0706`** (`R-VIS-6`).
- `split_partition(n_rows, train_pct, cal_pct, seed)` returns `Result[TrainError, SplitBundle]` (a transparent wrapper `{ train: TrainSplit, cal: CalSplit, holdout: HoldoutSplit }`), validating `n_rows >= 3`, `train_pct >= 1`, `cal_pct >= 1`, `train_pct + cal_pct < 100`, and non-empty split counts (`Err(TrainError::EmptySplit)` otherwise).
- Every trainer accepts only `borrow TrainSplit`; only `conformal_calibrate` accepts `borrow CalSplit`; no trainer or calibrator accepts `HoldoutSplit` (passing the wrong split type fails compilation with **`E1401`**). `split_holdout_len` and `split_holdout_row` expose holdout row indices strictly for downstream evaluation (e.g. `std.mlscore`).
- **Overflow-safe PRNG:** `mlt_rng_seed`, `mlt_rng_next`, and `mlt_rng_float01` implement a 32-bit Xorshift generator over `[1, 4294967295]` using masked shifts (`& 4294967295`, max intermediate `< 2^45 < 2^63 - 1`), folding any 64-bit `Int` seed without signed overflow traps.
- **Exact Float -> ASCII (`mlt_write_float`):** Emits finite IEEE-754 doubles in R-FLT-6 JSON number syntax (`0.0` / `-0.0`, exact integers `< 2^52`, and step-scaled 17-digit scientific notation) verified against `bytes_parse_float` so `std.mlscore` (`ml_parse`) recovers bit-identical `Float` values across all engines (returning `false` on `NaN` or `±Inf`).

## 2. Online & linear trainers (`online_linear.cm`, internal `lbfgs.cm`)

All trainers validate shapes, `TrainSplit` bounds, and finiteness (`TrainError::{InvalidShape, EmptySplit, InvalidParam, NonFinite}`), and train strictly over rows in `TrainSplit`:

| Trainer | Objective & Update | Link / Export |
|---|---|---|
| `ftrl_train_sparse` | Sparse FTRL-Proximal with L1 (`\|z_j\| <= l1 -> w_j = 0`) and L2 regularization over `SparseData` | `link = 1` (`sigmoid`) |
| `adagrad_train_dense`, `adagrad_train_sparse` | Per-feature accumulated squared gradient (`lr / (sqrt(G_j) + eps)`) logistic loss with L2 | `link = 1` (`sigmoid`) |
| `pegasos_ngram_features`, `pegasos_train_texts`, `pegasos_train_dense` | Primal Pegasos squared-hinge SVM (`y in {-1.0, +1.0}`) with seeded row shuffle, `eta_t = 1 / (lambda * t)`, L2 ball projection, and FNV-1a 32-bit masked (`& 2147483647`) L2-normalized byte n-grams | `link = 0` (`identity`) |
| `lbfgs_train_pointwise` | L-BFGS (two-loop recursion `history <= 10`, Armijo backtracking line search) for L2-regularized binary log-loss | `link = 1` (`sigmoid`) |
| `lbfgs_train_ranknet` | L-BFGS pairwise RankNet log-loss within `qid` query groups for pairs `y[i] > y[j]` | `link = 0` (`identity`) |
| `lbfgs_train_listnet` | L-BFGS listwise ListNet Plackett-Luce softmax cross-entropy over query groups with an explicit `NULL` slot (`null_bias`, target `p_null = 1.0` when group relevance sum `S == 0.0`, else `p_c = y_c / S`) | `link = 0` (`identity`), canonical export `bias = m.bias - m.null_bias` |

- `linear_predict_row(m, x, off)` evaluates `bias` (or `m.bias - m.null_bias` for `loss_kind == 2`) first, then `f = 0..n_features-1`, then `num_sigmoid` when `link == 1` — matching `std/mlscore.cm` evaluation order bit for bit.
- `linear_to_caiman_model(m)` emits `caiman-model 1` text (`max_diff == 0.0` vs `ml_parse` + `ml_score`).
- `linear_to_json(m)` emits compact JSON via `std.json` + `mlt_write_float`.

## 3. Factorization, deep, contrastive & conformal trainers (`factor_conformal.cm`, internal `train_io.cm`)

- **Order-2 Factorization Machines (`fm_train`, `fm_predict_row`, `fm_to_json`):** `w0 + sum_i w_i x_i + 0.5 * sum_f ((sum_i v_{i,f} x_i)^2 - sum_i (v_{i,f} x_i)^2)` with seeded initialization and SGD updates (`link = 1` for `[0, 1]` targets, `link = 0` otherwise).
- **Wide & Deep ReLU (`widedeep_train`, `widedeep_predict_row`, `widedeep_to_json`):** Wide linear layer + 1-hidden-layer ReLU MLP trained jointly via seeded SGD + L2 (`link = 0` or `1`).
- **Subword InfoNCE `int8` quantizer (`infonce_train_quantize`, `infonce_embed_int8`, `infonce_to_json`):** Trains L2-normalized in-batch InfoNCE contrastive projection over matching `(anchor, positive)` pairs (`TrainError::InvalidShape` on row/feature mismatch), quantizes weights per row symmetrically to `[-127, 127]` (`scales[r] = max(|W[r,:]|) / 127.0`), and `infonce_embed_int8` outputs quantized `out_q` in `[-127, 127]` plus `act_scale` (`NaN` on invalid slice/non-finite input).
- **Split Conformal calibrator (`conformal_calibrate`, `conformal_accept`, `conformal_to_json`):** Accepts `borrow CalSplit`, computes non-conformity residuals `|y_i - s_i|`, counts `n_bad` (`y_i <= 0.0`), derives empirical finite-sample quantile `qhat` at `ceil((n_cal + 1) * (1 - alpha))`, and enforces safety floor `margin = max(0.08, 2.5 / (n_bad + 1))`. `conformal_accept(th, score)` holds iff `(1.0 - score) <= th.qhat && score >= th.margin`.

## 4. Verification

All files enforce `[limits]` (`max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`) under `CAIMAN_LINT=deny` without `// allow:` directives:

- `CAIMAN_LINT=deny caiman-proto test std/mltrain/{splits,online_linear,factor_conformal}.cm` (both AST interpreter and C engines)
- `caiman-proto bench std/mltrain/{splits,online_linear,factor_conformal}.cm`
- `cargo test --test mltrain_pkg` (`E0706` + `E1401` compile-fail firewall, interpreter vs `--run-c` vs `--run-c --from-mir` byte-exact parity under ASan+UBSan+LSan, `max_diff == 0` vs `std.mlscore`, and conformal margin floor)
