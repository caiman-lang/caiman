# std/mlscore: a native scorer for linear, logistic, softmax and tree-ensemble models, in pure Caiman (lane 339)

Status: current
Area: spec
Covers: std/mlscore.cm, prototype/tests/ml_339.rs, prototype/tests/ml_339, prototype/tests/testing/std/mlscore_339_f32.cm, prototype/tests/testing/std/mlscore_339_parse.cm, prototype/tests/testing/std/mlscore_339_score.cm, examples/ml_score_demo.cm

`std/mlscore.cm` is one flat file in package `std` (`import std.mlscore;`, plus `import std.num;` for `nv_argmax` and the other vector helpers). It reads a model from a text file of one fact per line and scores a feature vector with it, with the same bits on the interpreter and in C. It is the first tier of ML scoring (B-969 second half, V1_GOAL_COVERAGE row N8): inference only, no training, no GPU, no tensors (DECISIONS 103.23). Decision record: DECISIONS 117.339. Design: docs/design/ML_SCORER_DESIGN.md. Math: docs/spec/STD_NUM.md.

**Not built:** the runtime-binding tier (ONNX or a GBDT C API; row N9, B-732, owner-gated: it needs an installed library); an exporter from scikit-learn, XGBoost or LightGBM to this format; training; calibration (Platt, isotonic: a post-processing step the caller writes with `num_sigmoid`); categorical splits, linear trees and missing-value modes beyond one direction per node; a binary float format (needs a `Float` bit builtin, explicitly deferred to B-1013). `bench/core/mlscore_bench.cm` carries the `ml_score` bench row (B-1158); no cross-engine speed claim is made.

## 1. The model file

Text, ASCII tokens and numbers with valid UTF-8 allowed inside `#` comments, one fact per line. Why text: a `Float` cannot be stored in a `Bytes` (a binary float format needs a `Float` bit builtin, deferred to B-1013), decimal text read by `bytes_parse_float` is exact (round to nearest) and gives the same double on both engines, and a text file can be diffed, reviewed and hashed. A line holds tokens separated by spaces or tabs; `#` starts a comment to the end of the line; blank lines are allowed; the line ends with LF or CRLF; the last line needs no LF. Keywords are lower case and appear once, in the order below. A number is a JSON number (`-? (0|[1-9][0-9]*) (. [0-9]+)? ([eE][+-]?[0-9]+)?`) and finite; an integer is digits only without a leading zero.

| Line | Meaning |
| --- | --- |
| `caiman-model 1` | the first line of the file (not a comment or a blank line); a comment may follow on the same line |
| `kind linear` or `kind trees` | the model shape |
| `features F` | number of features, at most 65,536 |
| `outputs K` | number of outputs, 1 to 1,024; for a linear model also at most 16,777,216 (2^24) in all for `features * outputs` (the weights, 128 MiB as `Float`): the `outputs` line is the fault line of a header above it |
| `link identity` or `sigmoid` or `softmax` | `sigmoid` needs `outputs 1`, `softmax` needs at least 2 |
| `weights` | linear only; followed by one `w <o> v1 .. vF` line for each output `o` from 0, in order |
| `bias v1 .. vK` | linear only; after the `w` lines |
| `center v1 .. vF` | linear only, optional, after `bias` |
| `scale v1 .. vF` | linear only, optional, after `center`; no value may be 0 |
| `compare f32` or `compare f64` | trees only, optional, after `link`; `f64` is the default |
| `base v1 .. vK` | trees only; the starting value of each output |
| `trees T` | trees only, at most 65,536 |
| `tree <o> nodes N` | start of a tree whose leaves add to output `o`; N from 1, at most 1,048,576 nodes in all trees |
| `n <id> split <f> <lt\|le> <t> <left> <right> <l\|r>` | node `id` sends a row left when `x[f] < t` (`lt`) or `x[f] <= t` (`le`), else right; the last token is the direction of a NaN feature |
| `n <id> leaf <v>` | node `id` is a leaf with value `v` |
| `end` | the last line with content; later lines may only be blank or comments |

Rules, all checked while reading and none after allocating: node ids run 0 to N-1 once each in order; a node's children have an id above the node's and below N (so a tree cannot loop, and the last node is a leaf); a split's feature is below `features`; a tree's output index is below `outputs`; the counts declared (`trees`, `nodes`, the number of `w` rows, the numbers on a line) equal what follows. The reader grows its vectors only as lines arrive, so a header that declares 10^12 nodes over a 100-line file costs the 100 lines (and is refused at once above the limit). A line is at most 4,194,304 bytes. Outside a `#` comment, every byte must be printable ASCII, a tab, or a CR just before the LF: a NUL byte, a non-ASCII byte (128 or more) outside `#` comments, or a CR that is not directly before an LF (a CR at the very end of the file included) is `Syntax`. Inside a `#` comment, valid UTF-8 sequences (RFC 3629: 2–4 bytes with no overlong encodings, no UTF-16 surrogates, and no code points above `U+10FFFF`) are accepted alongside printable ASCII and tabs, while invalid UTF-8 sequences, NUL, other control bytes, and binary headers remain `Syntax`. The CR of a CRLF and every UTF-8 byte count toward the line limit of 4,194,304 bytes; the LF does not.

**Faults.** `ml_parse` answers `Err(MlError)` and `ml_check` gives the 1-based line of the first fault; neither stops the program on any input.

| `MlError` | When |
| --- | --- |
| `Syntax` | a wrong first line, a keyword unknown, repeated or out of order, a missing or extra token, a malformed integer, a bad byte, a missing `end` (the line after the last), text after `end` |
| `Version` | `caiman-model` followed by an integer other than 1 |
| `Unsupported` | a `kind`, `link` or `compare` value that this version does not know |
| `Limit` | features, outputs, trees, nodes in all, `features * outputs` of a linear model, or a line over its limit |
| `Shape` | a count that does not match (numbers on a line, `w` rows, trees, nodes), a child, feature or output index out of range, a node id out of order, a tree of 0 nodes, outputs 0, `sigmoid` with other than 1 output, `softmax` with fewer than 2 |
| `Value` | a token that is not a finite JSON number (`nan`, `inf`, `+1`, `.5`, `1.`, `0x10`, `01`, `1e999`), or a 0 in `scale` |

## 2. The API

| Function | Result |
| --- | --- |
| `ml_parse(text: borrow Bytes): Result[MlError, Model]` | the model, or the class of the first fault; `Model` is a `unique type` of `Vec` fields (passed as `borrow Model`) |
| `ml_check(text: borrow Bytes): Int` | 0, or the 1-based line of the first fault |
| `ml_features(m)`, `ml_outputs(m)` | the declared counts |
| `ml_score(m, x: borrow Vec[Float], out: var Vec[Float]): Int` | clears `out`, writes `outputs` numbers into it, returns the status below; allocates nothing once `out` has its capacity |
| `ml_score1(m, x): Float` | the output of a one-output model; NaN on a non-zero status or when the model has another number of outputs; allocates a small vector |
| `ml_class(m, x): Int` | the index of the largest output (the first on a tie), -1 on a non-zero status; a one-output model gives 0 (compare the output with a cut yourself); allocates a small vector |
| `ml_score_rows(m, rows, n, out): Int` | scores `n` rows held row-major in `rows` into `out` (`n * outputs` numbers), bit for bit as `ml_score` does row by row; status 1 when the shape of the input is wrong: `n` is negative, `rows` does not hold `n * features` numbers, or the model has no features and `n` is above 0 (with 0 features the length of `rows` cannot certify `n`, so `n` cannot be checked and no `n * outputs` slots are made for a caller-chosen `n`); otherwise the status of the first failing row; `out` is empty on a non-zero status |
| `ml_f32_round(x: Float): Float` | the nearest float32 as a `Float` (section 5) |

| Status of `ml_score` | Meaning |
| --- | --- |
| 0 | ok |
| 1 | the vector does not have `features` numbers |
| 2 | a NaN or an infinity among the features of a linear model |
| 3 | in a `compare f32` model, a feature of at least 2^128 - 2^103 in magnitude, an infinity included (NaN is not refused: it follows the node's direction); every feature is checked, used or not |
| 4 | a margin (the sum before the link) that is not finite |

On a non-zero status `out` is empty. A NaN feature in a tree model follows the node's `l` or `r`; an infinity in a tree model in the default `f64` mode is an ordinary number to compare. A model with 0 features scores one row with `ml_score` (an empty vector: the bias, or the base and the leaves, through the link); `ml_score_rows` on it answers 0 with an empty `out` for `n` 0 and an empty `rows`, and status 1 for every other `n` and every non-empty `rows`, because `n` cannot be checked against the length of `rows`.

The `std` package is held to its own `max_exposed = 1000` limit in `std/caiman.toml` (lane 340, ruling 118.7), so importing several `std` modules does not trip `W1501`. This file adds 9 public functions and 2 public types (`Model`, `MlError`): 11 items.

## 3. The evaluation order is the contract

It decides the last bit, so it is part of the interface. Every operation is an IEEE `+ - * /` or a comparison done in this order:

- **Linear.** For each output `o`: `s = bias[o]`; then for `f` from 0 to F-1, `s = s + w[o][f] * x'[f]`, where `x'[f] = (x[f] - center[f]) / scale[f]` when `center` and `scale` are present (a division, not a multiplication by a reciprocal); only `center` gives `x[f] - center[f]`, only `scale` gives `x[f] / scale[f]`. The product and the sum are two operations: a compiler that fuses them (B-1012) changes the last bit (section 6).
- **Trees.** For each output `o`: `s = base[o]`; then each tree whose output is `o`, in file order, adds its leaf: `s = s + leaf`. A tree is walked from node 0 by a loop bounded by the tree's node count, never by recursion.
- **Link.** `identity` leaves the margins; `sigmoid` is `num_sigmoid(s)`; `softmax` subtracts the largest margin, takes `num_exp` of each, divides each by their sum taken in output order (the order of `nv_softmax`).
- The status 4 check sees the margins before the link.

## 4. Worked models

These are run by `examples/ml_score_demo.cm`; its `.expected` file holds the outputs (the same bytes on both engines, ASan and UBSan clean, under `cargo test --test examples_std`).

A linear regression of three features (`linear_text` in the example):

```
caiman-model 1
kind linear
features 3
outputs 1
link identity
weights
w 0 1.5 -2 2.5
bias 0.25
end
```

Row `0.9, 0.1, 0.8` scores `((0.25 + 1.5 * 0.9) + (-2) * 0.1) + 2.5 * 0.8 = 3.4000000000000004` (the line `linear 0 3.4000000000000004` of the example).

A tree ensemble that compares in float32 and ends in a sigmoid (`trees_text`):

```
caiman-model 1
kind trees
features 3
outputs 1
link sigmoid
compare f32
base -0.25
trees 3
tree 0 nodes 3
n 0 split 1 lt 0.5 1 2 l
n 1 leaf -0.75
n 2 leaf 1.25
tree 0 nodes 5
n 0 split 0 le 0.65 1 2 r
n 1 leaf 0.5
n 2 split 2 lt 0.75 3 4 l
n 3 leaf -0.5
n 4 leaf 0.875
tree 0 nodes 1
n 0 leaf 0.125
end
```

Row 0 is `0.9, 0.1, 0.8`: feature 1 is 0.1 (below 0.5), so the first tree adds -0.75; feature 0 is 0.9 (above 0.65), so the second goes to node 2, where feature 2 is 0.8 (not below 0.75), so it adds 0.875; the third adds 0.125; the margin is `((-0.25 - 0.75) + 0.875) + 0.125 = 0` and the sigmoid is 0.5 (the line `trees 0 0.5`).

A model text with a bad number is refused with its line (`broken refused at line 7` in the example), a row of two features for a model of three gets status 1 and writes nothing (`short row status 1 outputs 0`).

## 5. The float32 comparison mode

`compare f32` makes a tree model route a row the way a model exported from a float32 library does. Each feature is rounded to the nearest float32 (ties to even) when a split looks at it, and each threshold is rounded the same way when the file is read; leaf values and sums stay doubles. A feature of at least 2^128 - 2^103 in magnitude (an infinity included) is status 3 and no output is written; NaN follows the node's direction.

`ml_f32_round(x)` does the rounding with `+ - *` and comparisons only (no builtin reads the bits of a `Float`, B-1013; a builtin that lands should replace it). NaN is returned as it is. At or above 2^128 - 2^103 in magnitude the result is an infinity (that value is the tie above the largest float32 and rounds to even, which is infinity). Below 2^-126 the grid is 2^-149 and `(x + m) - m` with `m = 1.5 * 2^-97` rounds onto it. Otherwise Veltkamp splitting: `c = x * 2^29 + x; c - (c - x)`. The product is written as a shift by a power of two plus an add so that it is exact, and a compiler that fuses the multiply and the add (`-ffp-contract=fast`) still gets the same value; `x * (2^29 + 1)` returned `x` unchanged for 15,702 of 20,298 test inputs in a fused build (a one-off probe of this lane, not kept as a test; the validator saw 15,400 of 17,683 inputs of its own). The `fma_record` test now checks that the fused build rounds all 20,298 inputs as `struct.pack('f')` does. A tiny negative number rounds to `+0.0`, which no comparison sees.

What this reproduces and what it does not, all **unverified against the libraries** (none is installed on the laptop; this is from the libraries' documentation as remembered): it reproduces the routing of scikit-learn's float32 features compared with a double threshold (the threshold is rounded too here, a difference only when a double threshold lies between two float32 values) and of XGBoost's float32 comparison with `<`. It does not reproduce XGBoost's float32 leaf sums (about 1e-7 relative on a sum) or LightGBM's missing-value modes; LightGBM compares doubles, which is the default mode here.

## 6. Float parity: what is measured, what is not claimed

The reference is a plain Python scorer written for this lane (`prototype/tests/ml_339/gen_models.py`, Python 3.14.8, standard library only, seed 339) that scores in the order of section 3 with ordinary `float` arithmetic and `math.exp`. numpy, scikit-learn, XGBoost, LightGBM and onnxruntime are absent: **parity with a real library is unverified and not claimed.** Thresholds were fixed before the work: margins and identity-link outputs bit-equal (0 differences); sigmoid and softmax outputs within 2.2e-15 relative (the error is taken over the larger of the reference and 2^-1022, so a subnormal result is not judged by its last bit). Provenance: compiler commit of this branch (base 8b1d772c), the interpreter of the debug build, C through `--emit-c` and gcc `-O2` (parity) or `-O0 -fsanitize=undefined,address` (the other checks), on a loaded laptop; the numbers say nothing about speed.

| Comparison | Claim | Evidence (run by `cargo test --test ml_339 <name> -- --nocapture`) |
| --- | --- | --- |
| interpreter against C | byte-equal output | `parity`: 100 models, 597,167 bytes of output; `f32`: 20,298 rounding cases and 1,000 routed rows; `malformed`: 113 files; `score`: the four bounds parts |
| margins and identity outputs against the reference | bit-equal | `parity`: 100 models (40 linear, 60 tree ensembles of which 15 compare in float32), 50 rows each, 34,028 values compared (statuses included), 0 mismatches |
| sigmoid and softmax outputs against the reference | within 2.2e-15 relative | `parity`: worst relative error 3.85e-16 (model m051 row 40 output 2); also each margin before the link is bit-equal |
| `ml_f32_round` against `struct.pack('f')` | equal | `f32`: 20,298 inputs (random doubles with exponents -170 to 130, exact ties and one unit either side, every power of two from 2^-149 to 2^127, the values around 2^-126 and 2^128 - 2^103, 0.0, -0.0, the infinities, NaN): 0 differences in the normal range (17,718 inputs) and 0 outside it (2,580) |
| float32 routing against the reference | equal | `f32`: 1,000 rows on, just above and just below thresholds, with NaN and out-of-range features: 0 mismatches, 25 rows with status 3 |
| a build with fused multiply-add | **not bit-equal** (a record for B-1012, not a requirement) | `fma_record`: 0 fused instructions at `-O2` and 0 of 34,028 values differing; with `-march=native -ffp-contract=fast` 15 fused instructions in the whole program and 4,686 values differing, all in the 40 linear models (largest relative difference 2.3e-13, from cancellation in the sums); the 60 tree models are unaffected; `ml_f32_round` differs from `struct.pack('f')` on 0 of 20,298 inputs in both builds |
| scikit-learn, XGBoost, LightGBM | **not claimed, unverified** | none installed |

Bounds and memory (`score`, `malformed`): a wrong feature count is status 1 and `out` is empty; a NaN or an infinity in a linear model is status 2; features of 1e308 with weights of 10 are status 4; a softmax over 1,000 outputs sums to 1 within 4.4e-13; a tree of 100,000 nodes with a split at every node is scored on both engines without a stack overflow; `ml_score_rows` over 1,000 rows equals 1,000 calls of `ml_score` bit for bit; 1,000 and 100,000 calls of `ml_score` with one reused `out` reach the same peak live bytes (888 and 888, C at `-O2`, `CAIMAN_STATS_JSON`); a header that declares 10^12 nodes over a 100-line file and the same file with a truthful header differ by 2,592 bytes of peak live bytes (bar 4,096); a file at exactly the limits (1,048,576 nodes in two trees, a 4,194,304-byte line, 65,536 features, 1,024 outputs, 65,536 trees) parses and one over is refused; a linear header of 16,384 features and 1,024 outputs (exactly 2^24 weights) passes the product rule and 16,385 by 1,024 is `Limit` at the `outputs` line (lane 421); 113 hand-written malformed files, 750 prefixes and byte changes of a valid model, none stops the program, 0 sanitizer reports.

## 7. What is not built, in order of when it matters

1. An exporter from scikit-learn, XGBoost and LightGBM to this format, and a parity run against the real library (needs the library installed: the owner's, B-732).
2. The runtime-binding tier (ONNX or a GBDT C API; row N9): owner-gated.
3. Categorical splits, linear trees, LightGBM missing-value modes beyond a direction per node, model averaging, calibration (Platt and isotonic are a post-processing step the caller writes with `num_sigmoid`).
4. A Float bit builtin (B-1013): it would replace `ml_f32_round` and allow a binary file.
5. The `-ffp-contract=off` flag outside the cc step of `--run-c` (B-1012, lane 501, DECISIONS 117.501): `--run-c` pins it (also under `CAIMAN_CFLAGS='-O2 -march=native'`, unless the caller names an `-ffp-contract=` option). A C file built by the caller's own `gcc` line for a target with FMA (`--emit-c` output, a script) is fused unless that line adds `-ffp-contract=off`, and then a linear margin is not bit-equal in the last bit.
6. A model hash and signature (goal 340's lock idea, lane 317's SHA-256).
