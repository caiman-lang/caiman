# ML_SCORER_DESIGN: a native scorer for linear, logistic, softmax and tree-ensemble models, the model file format, the score API and float parity

Status: current
Area: stdlib
Covers: std/num.cm, docs/spec/STD_NUM.md, docs/plans/FULL_SCOPE.md, docs/spec/STD_BUILTINS.md

**Date:** 2026-10-30. **Supersedes:** none. Written by goal writer W6 (docs/plans/V1_GOAL_COVERAGE.md section 4.3, row N8, B-969 second half) for goal 339. DECISIONS.md wins any conflict. Lane 339 built this and recorded the choices as DECISIONS 117.339; the authority for the format, the API and the evaluation order is now docs/spec/STD_MLSCORE.md, and the differences between this note and what was built are in section 7. Scope: inference only (DECISIONS 103.23 keeps training, GPU and tensor types out); the runtime-binding tier (ONNX or a GBDT C API, row N9) needs an installed library and is the owner's decision (B-732), so it is not here. Unverified claims are marked.

## 1. What exists (found by name)

- `std/num.cm` (lane 306, on main): `num_exp`, `num_ln`, `num_log2`, `num_log10`, `num_pow`, `num_powi`, `num_tanh`, `num_sigmoid` and the vector helpers `nv_sum`, `nv_sum_kahan`, `nv_dot`, `nv_matvec`, `nv_softmax`, `nv_argmax` over `Vec[Float]`, written with `+ - * /`, comparisons, `floor` and `sqrt` only. Because every operation is an IEEE operation, the interpreter and C give the same bits (lane 306 C4: 300 inputs, byte-equal text). Worst measured relative error against correctly rounded references: exp 1.95e-16, sigmoid 2.21e-16, tanh 2.22e-16 (docs/spec/STD_NUM.md section 1). Zero fused multiply-add instructions at gcc's default flags on this x86-64 host; 85 fused with `-march=native`, and then 294 of 2,700 output lines differ (lane 306 handoff, B-1012: the row asks for `-ffp-contract=off` in the C step; cgen's, not this lane's).
- Float text and parsing: `bytes_parse_float(b, off, n)` (R-FLT-8) reads the JSON number grammar (`-? (0|[1-9][0-9]*) (. [0-9]+)? ([eE][+-]?[0-9]+)?`), gives `1e999` as infinity and does not read `NaN`, `inf`, a leading `+`, `.5` or `1.` (probe p10 of W5). Printing a `Float` gives the shortest text that reads back as the same number, so equal text is equal bits. There is no builtin that reads the bits of a `Float` (B-1013), so a `Float` cannot be stored in a `Bytes`: floats live in `Vec[Float]`.
- Records: a `unique type` of `Vec` fields can be built by a constructor function from finished vectors and passed as `borrow`; `vec_push` on a field of a record is E0113 (probe p07, this writer). Probe p05 (main release binary): such a record, a linear scorer and a tree scorer give the same six lines on the interpreter and in C, both as a nested std package and as a flat std file.
- `std/text.cm` (lane 304, on main), `io_file_read_path(path, max)`, `tx_*` helpers in std/data.cm for lines and fields.
- Installed here (probed 2026-10-30): Python 3 with the standard library only. numpy, scikit-learn, xgboost, lightgbm and onnxruntime are all absent. So the oracle for the scorer is a plain Python reference written for this work, not a library, and **parity with a real library is unverified** (section 5).
- Backlog: B-969's first half (math and vectors) is done by lane 306; B-1015 lists optional functions left out (sin, cos, expm1, log1p, hypot, cumsum, erf), none needed by this scorer.

## 2. The model file: a text format, one line per fact

Why text: floats cannot live in a `Bytes` (section 1), so a binary format would need a bit-cast builtin first; decimal text parsed with `bytes_parse_float` is exact (round to nearest) and gives the same double on both engines; a text file is diffable, reviewable and hashable (a model file is data that decides money, and goal 340's lock idea applies to it: keep the file's SHA-256 next to it). Alternatives: JSON (works over std/jsonstream but doubles the parsing cost and the code for no gain in a format that is lines of numbers); importing LightGBM, XGBoost or ONNX files directly (each is its own format and library; an exporter script from the library to this format is a follow-up, section 5); a binary file (needs B-1013).

```
caiman-model 1
kind trees                    # linear | trees
features 3
outputs 1
link sigmoid                  # identity | sigmoid | softmax
compare f32                   # f64 (default) | f32, trees only
base 0.125                    # outputs numbers; the starting value of each output
trees 2
tree 0 nodes 3                # tree <output index> nodes <N>
n 0 split 1 lt 0.5 1 2 l      # n <id> split <feature> <lt|le> <threshold> <left> <right> <missing: l|r>
n 1 leaf 0.75
n 2 leaf -0.5
tree 0 nodes 1
n 0 leaf 0.25
end
```
A linear model has `weights` lines instead of trees: `w <output> v1 .. vF` (one line per output, in order), `bias v1 .. vK`, and optionally `center v1 .. vF` and `scale v1 .. vF` (the features are `(x - center) / scale`, a division, not a multiplication by a reciprocal). A `#` starts a comment to the end of the line; blank lines are allowed; LF or CRLF.

Rules and limits (all checked while reading, none after allocating): the first line is exactly `caiman-model 1`; a keyword appears once and in the order above; features at most 65,536, outputs at most 1,024 (and, for a linear model, features times outputs at most 16,777,216, 2^24 weights, so a header cannot ask for 512 MiB of weights), trees at most 65,536, nodes at most 1,048,576 in all, a line at most 4,194,304 bytes; a number must match the JSON grammar and be finite (`nan`, `inf`, `+1`, `.5`, `1.`, hexadecimal and `1e999` are refused); a node's children must have a larger id than the node (so a tree cannot loop), must be below N, and node ids are 0 to N-1 once each in order; a split's feature is below `features`; a tree's output index is below `outputs`; a tree has at least one node; `softmax` needs at least 2 outputs and `sigmoid` exactly 1; the declared counts must equal what follows and `end` must be the last non-blank line. The reader grows its vectors only as lines arrive, so a header that declares 10^12 nodes over a 100-line file costs 100 lines of memory, not a trillion slots. An error is a value with the 1-based line number, never a stop.

## 3. The score API

A model is a `unique type Model` of `Vec` fields, built once by `ml_parse` (a constructor from finished vectors, probe p05) and passed as `borrow Model`. Names are the lane's to confirm.

- `ml_parse(text: borrow Bytes): Result[MlError, Model]`; `ml_check(text: borrow Bytes): Int` (0 or the line of the first fault, for a message); `enum MlError { Syntax, Version, Unsupported, Limit, Shape, Value }` with `impl Error` (code "ml", not retryable, not personal).
- `ml_features(m)`, `ml_outputs(m)`.
- `ml_score(m: borrow Model, x: borrow Vec[Float], out: var Vec[Float]): Int` writes `outputs` numbers into `out` (cleared first) and returns a status: 0 ok, 1 wrong feature count, 2 a non-finite feature in a linear model, 3 a feature outside the float32 range in `compare f32` mode, 4 a non-finite result (overflow); on a non-zero status `out` is left empty. No allocation after `out` has its capacity. `ml_score1(m, x): Float` is the single-output form (NaN on a non-zero status); `ml_class(m, x): Int` is the argmax of the outputs (-1 on a non-zero status); `ml_score_rows(m, rows: borrow Vec[Float], n: Int, out: var Vec[Float]): Int` scores `n` row-major rows.
- Evaluation order is part of the contract, because it decides the last bit. Linear: `s_o = bias_o`, then for `f` from 0 to F-1, `s_o = s_o + w[o][f] * x'[f]`. Trees: `s_o = base_o`, then every tree of output `o` in file order adds its leaf. Link: identity; sigmoid is `num_sigmoid(s)`; softmax is `nv_softmax` (subtract the maximum, `num_exp`, divide by the sum in output order). A split sends the row left when `x < t` (`lt`) or `x <= t` (`le`); a NaN feature goes the way the node's `missing` field says. Traversal is a loop bounded by the node count of the tree, never recursion (a 100,000-node chain must not overflow the stack).
- `compare f32`: the feature is rounded to the nearest float32 (ties to even) before the comparison, and every threshold is rounded the same way when the file is read; leaf values and sums stay doubles. Section 4 shows the rounding is possible in Caiman with only `+ - *`.

## 4. Float parity: what is exact, what is bounded, what is not claimed

| Comparison | Claim | Evidence |
| --- | --- | --- |
| interpreter against C | bit-equal (same IEEE operations in the same order) | lane 306 C4; probe p05 prints the same six lines on both |
| linear margin and tree sum against a plain Python reference (same order, doubles) | bit-equal (expected; the evidence so far is thin) | probe p05 prints the tree values (equal, but trivial: they are leaf values) and three sigmoids of linear margins (two equal to Python, one 1 unit off, which is the `exp` error, not the sum); CPython multiplies and adds as separate IEEE operations, so the same order must give the same bits; goal 339 C1 is the real test, on margins printed before the link |
| sigmoid and softmax against Python's `math.exp` | within 4 units in the last place, threshold 2.2e-15 relative (set before the work) | probe p05: one of three sigmoids differs by one unit (0.6046790847140094 against 0.6046790847140093); STD_NUM.md gives 2.2e-16 for `num_sigmoid` against correctly rounded values |
| float32 rounding against `struct.pack('f')` | equal, 0 differences in 4,007 cases | probe p06 below |
| a build with fused multiply-add | **not bit-equal**; the lane records the count | lane 306: 0 fused instructions at default flags, 85 with `-march=native`; B-1012 |
| against scikit-learn, XGBoost, LightGBM | **not claimed, unverified** | none installed (section 1) |

Probe p06 (lanes/queue/w6-probes/p06_round_f32.cm.txt, main release binary): a function `f32_round` built from Veltkamp splitting (`c = x * 536870913.0; c - (c - x)`) for the normal float32 range, an add-and-subtract of `1.5 * 2^-97` for the float32 subnormal band (the grid is 2^-149), and a guard that sends `|x| >= 2^128 - 2^103` to infinity (the exact tie rounds to even, which is infinity) agrees with `struct.pack('f')` on 4,007 inputs: 3,000 random doubles with exponents from -170 to 130, 1,000 exact ties at random exponents (the cases where the tie rule matters) and 7 boundary values. The interpreter and C print byte-equal text. A sign of zero is not kept (a tiny negative gives +0.0), which no comparison sees. This replaces a bit-cast builtin for the one use the scorer has; if a builtin lands (B-1013) it should replace this function.

What the real libraries do, for the exporter that is a follow-up (unverified, from the libraries' documentation as remembered): scikit-learn converts the features to float32 and compares them with a double threshold with `<=`; XGBoost compares float32 values with `<` and adds float32 leaf values in float32; LightGBM compares doubles with `<=` and has missing-value modes this format does not carry. So `compare f32` reproduces the routing of the first two, and the sums are doubles where XGBoost's are float32: expect a difference in the last digits of a float32 sum (about 1e-7 relative) that a parity claim against XGBoost would have to measure. The lane makes no such claim.

## 5. Out of scope, in order of when they matter

1. An exporter (Python, one file per library) that writes this format from a fitted scikit-learn, XGBoost or LightGBM model, and a comparison against the real library: needs the library installed, which is the owner's (B-732).
2. Tier 2, a runtime binding (ONNX or a GBDT C API) through F2 and F3: row N9, owner-gated.
3. Missing-value modes beyond a per-node direction (LightGBM zero-as-missing), categorical splits, linear trees, multi-class trees laid out per class (here a class is a set of trees with that output index), model averaging, calibration (Platt and isotonic are a post-processing step the caller writes with `num_sigmoid` and a table).
4. Training, GPU, tensors with shapes, autodiff (DECISIONS 103.23).

## 6. Tests the lane writes (so the goal's checks mean something) and reversal triggers

- A Python generator (standard library only, seeded) writes models of every kind with the reference scorer's outputs; the Rust test compares by parsing the printed numbers, since Caiman prints a small number positionally and Python in scientific form (probe p06).
- The malformed-file corpus is written by hand, one file per rule of section 2, with the expected line number.
- Reversal triggers: the f32 rounding fails the band check after two fixes (then `compare f32` refuses inputs outside the normal range with status 3 and the check judges only the normal range); the Model record cannot be built from vectors on a later compiler (then a `Bytes` layout with integer-scaled floats is the fallback, with the loss of exact round trip stated); the owner wants one format for several runtimes (then the binding tier decides the format, not this note).
- Open questions for the owner: none blocks this work; whether a real library is installed for an exporter and a parity run (B-732) decides whether "parity with XGBoost" is ever claimed.

## 7. What lane 339 built, and where it differs from this note (DECISIONS 117.339, docs/spec/STD_MLSCORE.md)

- The names and signatures of section 3 stand. `ml_score1` answers NaN also for a model with other than one output. `ml_score_rows` answers status 1 for a model with 0 features and `n` above 0.
- The file format of section 2 stands with these fixes: `weights` is a line of its own before the `w` rows; the order is `weights`, `w` rows, `bias`, `center`, `scale`, `end`; a zero in `scale` is refused (`Value`); `compare` comes before `base`; the first line must be physical line 1; a file that ends before `end` is a `Syntax` fault on the line after the last; a wrong count of numbers on any line is `Shape`; a byte of 128 or more is refused everywhere (a UTF-8 comment is refused), so no UTF-8 validator is needed.
- The `Model` record holds five Vec fields (`hdr`, `fl`, `trees`, `nodes`, `nval`) and a tree node is one `Int`. The first layout, three Ints per node, put the memory check of the goal (a truthful 92-node file against the same file with a header of 10^12 nodes, at most 4,096 bytes apart) at 12,447 bytes; the packed node gives 2,592.
- Section 4 said the sum parity was expected and thinly evidenced. It is measured now: see section 6 of the spec (100 models, 5,000 rows, 0 differences in margins and identity outputs, worst relative error 3.85e-16 for sigmoid and softmax outputs, interpreter and C byte-equal). A build with fused multiply-add is not bit-equal in the last bit of a linear margin (a record for B-1012 in the spec); the float32 rounding is written so that fusing does not change it.
- Still true and still not claimed: parity with scikit-learn, XGBoost or LightGBM; no library is installed.
