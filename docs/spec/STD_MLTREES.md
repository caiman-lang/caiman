# std/mltrees: pure-Caiman tree ensembles, ranking, OOF stacking, and DBSCAN medoids

Status: current
Area: spec
Covers: std/mltrees/caiman.toml, std/mltrees/tree_fmt.cm, std/mltrees/gbdt_lambdamart.cm, std/mltrees/rf_stack_dbscan.cm, prototype/tests/mltrees_pkg.rs

`std/mltrees` is a layer-2 pure-Caiman package (`depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`) for deterministic tree-ensemble training, learning-to-rank, out-of-fold stacking, and density clustering. It trains models using only IEEE-754 arithmetic, `std/num.cm`, and overflow-safe 32-bit Xorshift PRNGs so the AST interpreter and compiled C (`--run-c` and `--run-c --from-mir`) produce identical results bit for bit. Trained ensembles export directly to `caiman-model 1` text (`docs/spec/STD_MLSCORE.md`) so `ml_parse` and `ml_score` match `trees_score_row` with `max_diff == 0.0`.

## Quick terms

- **GBDT (Gradient Boosted Decision Trees):** Builds small trees one after another where each tree corrects the previous trees' errors using both first derivatives (gradients) and second derivatives (Hessians, Newton step).
- **LambdaMART & NDCG@k:** A tree booster for search ranking. Within each query group (`qid`), it weights item pairs `(i, j)` with `rel[i] > rel[j]` by `|delta NDCG|` (how much swapping their positions changes Normalized Discounted Cumulative Gain at cutoff `k`).
- **CART Random Forest & OOB:** Trains independent decision trees on bootstrap samples (random draws with replacement). Out-of-bag (**OOB**) accuracy evaluates each training row only on trees that did not draw that row, then keeps rows whose OOB agreement confidence meets `oob_threshold` (default `0.70`).
- **Grouped K-Fold & OOF stacking:** Splits rows by `group_id` so every row of the same group lands in the same fold (zero group leakage). Out-of-fold (**OOF**) stacking scores each fold using a model trained only on the other `K - 1` folds.
- **DBSCAN & medoids:** Groups points within Euclidean radius `eps` that have at least `min_pts` neighbors, marks isolated points as `-1` (noise), and selects each cluster's **medoid** (the actual cluster point with minimum total distance to all other points in that cluster).

## 1. Package layout and limits (`std/mltrees/caiman.toml`)

- `std/mltrees/caiman.toml`: `package = "mltrees"`, `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, `[limits]` (`max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`).
- `std/mltrees/tree_fmt.cm`: shared types (`TreeError`, `TreeData`, `RankTreeData`, `TreeEnsemble`, `TfSplitSpec`), overflow-safe PRNG (`tf_rng_seed`, `tf_rng_next`, `tf_rng_float01`), bit-exact `Float -> ASCII` writer (`tf_write_float`, verified against `bytes_parse_float`), deterministic sorting/partitioning (`tf_heapsort_pairs`, `tf_sort_int_pairs`, `tf_partition_rows`), ensemble scorer (`tf_score_row`), and `caiman-model 1` exporter (`tf_to_caiman_model`).
- `std/mltrees/gbdt_lambdamart.cm`: `GbdtCfg`, `LambdaMartCfg`, `gbdt_train`, `lambdamart_train`, `lambdamart_ndcg_at_k`, `trees_score_row`, `trees_to_caiman_model`.
- `std/mltrees/rf_stack_dbscan.cm`: `RfCfg`, `RfTrained`, `GroupedFolds`, `DbscanCfg`, `DbscanResult`, `rf_train_oob`, `rf_to_caiman_model`, `rf_filter_clean_rows`, `grouped_kfold_assign`, `grouped_oof_rf_stack`, `dbscan_cluster_medoids`.

All public functions carry `// core:` annotations under `std.tree_fmt.*`, `std.gbdt_lambdamart.*`, and `std.rf_stack_dbscan.*`.

## 2. Shared types and `caiman-model 1` contract (`std/mltrees/tree_fmt.cm`)

```text
enum TreeError { InvalidShape, InvalidParam, NonFinite, LimitExceeded, Serialize }
unique type TreeData { x: Vec[Float], y: Vec[Float], n_rows: Int, n_features: Int }
unique type RankTreeData { x: Vec[Float], rel: Vec[Float], qid: Vec[Int], n_rows: Int, n_features: Int }
unique type TreeEnsemble {
    n_features: Int, n_outputs: Int, link: Int, base: Vec[Float],
    tree_out: Vec[Int], tree_off: Vec[Int], feat: Vec[Int],
    thresh: Vec[Float], left: Vec[Int], right: Vec[Int], miss_dir: Vec[Int],
}
```

- **Node layout:** Tree `t` occupies `tree_off[t] .. tree_off[t + 1]` in the flat node vectors (`feat`, `thresh`, `left`, `right`, `miss_dir`). Leaf nodes have `feat == -1`, `left == -1`, `right == -1`, and leaf value in `thresh`. Split nodes use strict `<` (`lt`) with `id < left < N` and `id < right < N`, and `miss_dir` (`0` = `'l'`, `1` = `'r'`).
- **Bit-exact export (`tf_to_caiman_model` / `trees_to_caiman_model`):** Writes `caiman-model 1`, `kind trees`, `compare f64`, `base`, and each tree's nodes using `tf_write_float` (which rounds to a 17-digit JSON number verified by `bytes_parse_float(buf, 0, len) == Some(ax)`). Leaves already include learning-rate or `1 / n_trees` scaling, so `std/mlscore.cm` `ml_score` evaluates identically to `trees_score_row` with `max_diff == 0.0`.

## 3. GBDT and LambdaMART (`std/mltrees/gbdt_lambdamart.cm`)

| Function | Signature summary | Contract & limits |
| --- | --- | --- |
| `gbdt_train` | `(data: borrow TreeData, cfg: GbdtCfg): Result[TreeError, TreeEnsemble]` | 2nd-order Newton GBDT. Binary log-loss (`multiclass == false`, `link = sigmoid`) or OvR multiclass (`multiclass == true`, `K >= 2` inferred from integer labels `0..K-1`, `link = softmax`). Enforces `1 <= max_depth <= 4`, `1 <= n_trees <= 64`, and `n_trees * K <= 64` (`TreeError::LimitExceeded` if exceeded). Evaluates both `NaN -> l` and `NaN -> r` at every split (tie -> `'l'`). |
| `lambdamart_train` | `(data: borrow RankTreeData, cfg: LambdaMartCfg): Result[TreeError, TreeEnsemble]` | Pairwise LambdaMART grouped by `qid`, weighting pairs with `rel[i] > rel[j]` by `|delta NDCG@ndcg_k| * rho_ij`. Enforces `1 <= n_trees <= 64`, `1 <= max_depth <= 4`, `ndcg_k >= 1`, finite `rel >= 0.0`. Exports `outputs 1`, `link identity`, `base 0.0`. |
| `lambdamart_ndcg_at_k` | `(scores: borrow Vec[Float], rel: borrow Vec[Float], qid: borrow Vec[Int], k: Int): Float` | Mean `NDCG@k` across all query groups (`NaN` on invalid shapes, `k < 1`, or non-finite inputs). |
| `trees_score_row` | `(ens: borrow TreeEnsemble, x: borrow Vec[Float], off: Int, out: var Vec[Float]): Int` | Scores row `x[off..off+n_features)` into `out` in exact `std/mlscore.cm` order (`0` ok, `1` bad slice, `4` non-finite margin). |
| `trees_to_caiman_model` | `(ens: borrow TreeEnsemble): Result[TreeError, Bytes]` | Emits `caiman-model 1` text (`max_diff == 0.0` vs `ml_score`). |

## 4. CART RF + OOB, Grouped 5-Fold OOF, and DBSCAN (`std/mltrees/rf_stack_dbscan.cm`)

| Function | Signature summary | Contract & limits |
| --- | --- | --- |
| `rf_train_oob` | `(data: borrow TreeData, cfg: RfCfg): Result[TreeError, RfTrained]` | Seeded bootstrap CART Random Forest (Gini impurity, feature subsampling `max_features`, explicit `NaN` routing `l`/`r`, `1 <= n_trees <= 64`, `1 <= max_depth <= 4`). Evaluates OOB accuracy on rows held out of each tree's bootstrap sample, sets `oob_passed = (oob_accuracy >= cfg.oob_threshold)`, and populates `clean_mask[r] = 1` when OOB agreement confidence `>= cfg.oob_threshold`. |
| `rf_to_caiman_model` | `(rf: borrow RfTrained): Result[TreeError, Bytes]` | Exports forest ensemble (`link identity`, leaves scaled by `1 / n_trees`) to `caiman-model 1` (`max_diff == 0.0` vs `ml_score`). |
| `rf_filter_clean_rows` | `(data: borrow TreeData, rf: borrow RfTrained): TreeData` | Returns a compact `TreeData` containing only rows with `clean_mask[r] == 1`. |
| `grouped_kfold_assign` | `(group_ids: borrow Vec[Int], n_folds: Int, seed: Int): Result[TreeError, GroupedFolds]` | Deterministically shuffles unique groups (`>= n_folds` required) and assigns each group round-robin to folds `0..n_folds-1` with zero group leakage. |
| `grouped_oof_rf_stack` | `(data: borrow TreeData, folds: borrow GroupedFolds, cfg: RfCfg): Result[TreeError, Vec[Float]]` | Trains `n_folds` separate RF models (fold `k` trained exclusively on `fold_of_row[r] != k`) and returns out-of-fold predictions for every row. |
| `dbscan_cluster_medoids` | `(x: borrow Vec[Float], n_rows: Int, n_features: Int, cfg: DbscanCfg): Result[TreeError, DbscanResult]` | Rejects non-finite coordinates (`TreeError::NonFinite`), clusters by Euclidean distance `<= cfg.eps` and core count `>= cfg.min_pts` in deterministic BFS order (`-1` for noise), and selects each cluster's minimum-total-distance medoid (smallest row index on ties). |

## 5. Verification

- `caiman-proto --emit-c --lint-deny` and `CAIMAN_LINT=deny` pass with zero errors or warnings on all files in `std/mltrees/`.
- `caiman-proto test` (AST interpreter and C engines) and `caiman-proto bench` pass on `std/mltrees/tree_fmt.cm`, `std/mltrees/gbdt_lambdamart.cm`, and `std/mltrees/rf_stack_dbscan.cm`.
- `prototype/tests/mltrees_pkg.rs` passes (`cargo test --test mltrees_pkg`) with zero compiler warnings, ASan+UBSan+LSan leak-free (`detect_leaks=1`), and byte-identical stdout across the AST interpreter, `--run-c`, and `--run-c --from-mir`.
