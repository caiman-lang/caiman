# Score a row with a tree ensemble and two neural rankers on both engines

Status: current
Area: recipes
Covers: examples/recipes, std/mltrees/tree_fmt.cm, std/mlnn/ranker64.cm, std/mlnn/layers.cm, tools/check_recipes.py
Tags: ml, trees, neural, float, determinism
Goal: score one row with a tree ensemble and two neural rankers and get the same bits on both engines
Guide: 2, 6, 8
Wrong: examples/recipes/045-zero-alloc-tabular-and-neural-ml-scoring.wrong.cm

## Program

The features come from the library's own generator (`tf_rng_seed`, `tf_rng_next`, `tf_rng_float01`), so nothing depends on a clock or on an OS random source. The ensemble is written by hand in the format `tf_score_row` reads: tree 0 splits feature 0 at `0.5` into two leaves, tree 1 is a single leaf, and a node with a negative feature is a leaf whose value is its threshold. `tf_score_row` writes into an output vector the caller owns.

`mlnn_ranker64_score` and `mlnn_wide_deep_res2_score` take a workspace created once (`mlnn_ranker64_ws_new`, `mlnn_workspace_new`) and an output vector. The recipe calls the first one twice to show that a reused workspace returns the same probability. The weights are small constant vectors, so no model file is read.

The point is the floats: the interpreter and the C engine print the same 17-digit values, which is what a bit-identical scorer means here, and the checker compares the two runs byte for byte. Allocation counters are not printed by a program; they come from the test harness with `CAIMAN_STATS=1`, so this recipe says nothing about them.

Source: `examples/recipes/045-zero-alloc-tabular-and-neural-ml-scoring.cm`
```
// Recipe 045: score a row with a tree ensemble and with two neural rankers, and print the same bits on both engines.
// The features come from the library's own generator, the models are constants, and no file, clock or OS random
// source is read.
import std.data;
import std.num;
import std.mltrees.tree_fmt;
import std.mlnn.layers;
import std.mlnn.ranker64;

pub fn main() {
    // 1. Eight deterministic features from the tree library's generator.
    var state = tf_rng_seed(42);
    var x: Vec[Float] = [];
    var i = 0;
    while i < 8 {
        state = tf_rng_next(state);
        vec_push(x, tf_rng_float01(state));
        i = i + 1;
    }
    print("rng_state", state, "x0", x[0]);

    // 2. A hand-built ensemble: tree 0 splits feature 0 at 0.5 into two leaves, tree 1 is a single leaf.
    //    A node with a negative feature is a leaf, and its value is the node's threshold.
    let ens = TreeEnsemble {
        n_features: 2, n_outputs: 1, link: 0, base: [0.0],
        tree_out: [0, 0], tree_off: [0, 3, 4],
        feat: [0, -1, -1, -1], thresh: [0.5, 1.0, -1.0, 0.25],
        left: [1, 0, 0, 0], right: [2, 0, 0, 0], miss_dir: [0, 0, 0, 0],
    };
    var out: Vec[Float] = [];
    let st = tf_score_row(ens, x, 0, out);
    print("tree_status", st, "tree_score", out[0]);

    // 3. The 64-feature ranker, with the workspace it owns.
    let rk = MlnnResRanker64 {
        d_feat: 64, act: MlnnAct::Gelu,
        w0: vec_fill(2048, 0.02), b0: vec_fill(32, 0.0),
        ln0_g: vec_fill(32, 1.0), ln0_b: vec_fill(32, 0.0),
        ln1_g: vec_fill(32, 1.0), ln1_b: vec_fill(32, 0.0),
        w1: vec_fill(1024, 0.02), b1: vec_fill(32, 0.0),
        ln2_g: vec_fill(32, 1.0), ln2_b: vec_fill(32, 0.0),
        w2: vec_fill(512, 0.02), b2: vec_fill(16, 0.0),
        ln3_g: vec_fill(16, 1.0), ln3_b: vec_fill(16, 0.0),
        w3: vec_fill(256, 0.02), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 0.1), b_deep_out: 0.0,
        w_wide: vec_fill(64, 0.05), b_wide: 0.0, null_logit: -0.5, temp: 1.0,
    };
    var ws = match mlnn_ranker64_ws_new(8) { Ok(w) => w, Err(_) => { print("ws failed"); return {}; } };
    var ws2 = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { print("ws2 failed"); return {}; } };
    var cands = vec_fill(128, 0.0);
    var j = 0;
    while j < 128 { cands[j] = 0.05 * float((j % 7) - 3); j = j + 1; }
    var probs = vec_fill(3, 0.0);
    let n = match mlnn_ranker64_score(cands, 2, 64, rk, ws, probs) { Ok(k) => k, Err(_) => -1 };
    let p0 = probs[0];
    print("ranker64_n", n, "p0", probs[0], "p1", probs[1], "pnull", probs[2]);
    // The same call again on the reused workspace: the answer must not move.
    discard mlnn_ranker64_score(cands, 2, 64, rk, ws, probs);
    print("ranker64_stable", probs[0] == p0);

    // 4. The wide-and-deep Res2 ranker over four features.
    let rk2 = MlnnResRanker {
        d_feat: 4, w1: vec_fill(128, 0.05), b1: vec_fill(32, 0.0),
        w2: vec_fill(512, 0.02), b2: vec_fill(16, 0.0),
        w3: vec_fill(256, 0.02), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 0.1), b_deep_out: 0.0,
        w_wide: vec_fill(4, 0.1), b_wide: 0.0, null_logit: 0.0, temp: 1.0,
    };
    let cands2: Vec[Float] = [2.5, 2.0, 1.0, 0.7, -1.0, -0.5, -0.4, -0.2];
    var probs2: Vec[Float] = [];
    let n2 = match mlnn_wide_deep_res2_score(cands2, 2, 4, rk2, ws2, probs2) { Ok(k) => k, Err(_) => -1 };
    print("res2_n", n2, "p0", probs2[0], "p1", probs2[1], "pnull", probs2[2]);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/045-zero-alloc-tabular-and-neural-ml-scoring.expected`
```
rng_state 2431644334 x0 0.002643892541527748
tree_status 0 tree_score 1.25
ranker64_n 2 p0 0.38261403820382817 p1 0.38357176996522097 pnull 0.2338141918309509
ranker64_stable true
res2_n 2 p0 0.7594811557324228 p1 0.0917520617104 pnull 0.14876678255717735
```

## Why it is safe

- `tf_score_row` reads the ensemble and the row through `borrow` and writes only into the caller's output vector, which is why that vector is a `var`.
- Every feature comes from the seeded generator and every weight is a constant, so the program reads no clock, no file and no OS random source.
- The workspaces are created once and reused: the second `mlnn_ranker64_score` call answers the same probability, so a reused workspace does not drift.
- The floats are printed as the runtime formats them, and both engines format the same bits the same way; the recipe is the check that they do.

## Wrong attempt

`std/mlnn` has one workspace type per scorer. Passing the wide-and-deep workspace to the 64-feature ranker:

Wrong source: `examples/recipes/045-zero-alloc-tabular-and-neural-ml-scoring.wrong.cm`
```
// Recipe 045: score a row with a tree ensemble and with two neural rankers, and print the same bits on both engines.
// The features come from the library's own generator, the models are constants, and no file, clock or OS random
// source is read.
import std.data;
import std.num;
import std.mltrees.tree_fmt;
import std.mlnn.layers;
import std.mlnn.ranker64;

pub fn main() {
    // 1. Eight deterministic features from the tree library's generator.
    var state = tf_rng_seed(42);
    var x: Vec[Float] = [];
    var i = 0;
    while i < 8 {
        state = tf_rng_next(state);
        vec_push(x, tf_rng_float01(state));
        i = i + 1;
    }
    print("rng_state", state, "x0", x[0]);

    // 2. A hand-built ensemble: tree 0 splits feature 0 at 0.5 into two leaves, tree 1 is a single leaf.
    //    A node with a negative feature is a leaf, and its value is the node's threshold.
    let ens = TreeEnsemble {
        n_features: 2, n_outputs: 1, link: 0, base: [0.0],
        tree_out: [0, 0], tree_off: [0, 3, 4],
        feat: [0, -1, -1, -1], thresh: [0.5, 1.0, -1.0, 0.25],
        left: [1, 0, 0, 0], right: [2, 0, 0, 0], miss_dir: [0, 0, 0, 0],
    };
    var out: Vec[Float] = [];
    let st = tf_score_row(ens, x, 0, out);
    print("tree_status", st, "tree_score", out[0]);

    // 3. The 64-feature ranker, with the workspace it owns.
    let rk = MlnnResRanker64 {
        d_feat: 64, act: MlnnAct::Gelu,
        w0: vec_fill(2048, 0.02), b0: vec_fill(32, 0.0),
        ln0_g: vec_fill(32, 1.0), ln0_b: vec_fill(32, 0.0),
        ln1_g: vec_fill(32, 1.0), ln1_b: vec_fill(32, 0.0),
        w1: vec_fill(1024, 0.02), b1: vec_fill(32, 0.0),
        ln2_g: vec_fill(32, 1.0), ln2_b: vec_fill(32, 0.0),
        w2: vec_fill(512, 0.02), b2: vec_fill(16, 0.0),
        ln3_g: vec_fill(16, 1.0), ln3_b: vec_fill(16, 0.0),
        w3: vec_fill(256, 0.02), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 0.1), b_deep_out: 0.0,
        w_wide: vec_fill(64, 0.05), b_wide: 0.0, null_logit: -0.5, temp: 1.0,
    };
    var ws = match mlnn_ranker64_ws_new(8) { Ok(w) => w, Err(_) => { print("ws failed"); return {}; } };
    var ws2 = match mlnn_workspace_new(4) { Ok(w) => w, Err(_) => { print("ws2 failed"); return {}; } };
    var cands = vec_fill(128, 0.0);
    var j = 0;
    while j < 128 { cands[j] = 0.05 * float((j % 7) - 3); j = j + 1; }
    var probs = vec_fill(3, 0.0);
    let n = match mlnn_ranker64_score(cands, 2, 64, rk, ws2, probs) { Ok(k) => k, Err(_) => -1 };
    let p0 = probs[0];
    print("ranker64_n", n, "p0", probs[0], "p1", probs[1], "pnull", probs[2]);
    // The same call again on the reused workspace: the answer must not move.
    discard mlnn_ranker64_score(cands, 2, 64, rk, ws, probs);
    print("ranker64_stable", probs[0] == p0);

    // 4. The wide-and-deep Res2 ranker over four features.
    let rk2 = MlnnResRanker {
        d_feat: 4, w1: vec_fill(128, 0.05), b1: vec_fill(32, 0.0),
        w2: vec_fill(512, 0.02), b2: vec_fill(16, 0.0),
        w3: vec_fill(256, 0.02), b3: vec_fill(16, 0.0),
        w_deep_out: vec_fill(16, 0.1), b_deep_out: 0.0,
        w_wide: vec_fill(4, 0.1), b_wide: 0.0, null_logit: 0.0, temp: 1.0,
    };
    let cands2: Vec[Float] = [2.5, 2.0, 1.0, 0.7, -1.0, -0.5, -0.4, -0.2];
    var probs2: Vec[Float] = [];
    let n2 = match mlnn_wide_deep_res2_score(cands2, 2, 4, rk2, ws2, probs2) { Ok(k) => k, Err(_) => -1 };
    print("res2_n", n2, "p0", probs2[0], "p1", probs2[1], "pnull", probs2[2]);
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/045-zero-alloc-tabular-and-neural-ml-scoring.wrong.expected_err`
```
error[E1401]: type mismatch: expected MlnnRanker64Ws, found MlnnWorkspace at line 54
help: give a value of type MlnnRanker64Ws here, or change what it is used for
```

## Fix

Pass the workspace the ranker owns:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -51,7 +51,7 @@
     var j = 0;
     while j < 128 { cands[j] = 0.05 * float((j % 7) - 3); j = j + 1; }
     var probs = vec_fill(3, 0.0);
-    let n = match mlnn_ranker64_score(cands, 2, 64, rk, ws2, probs) { Ok(k) => k, Err(_) => -1 };
+    let n = match mlnn_ranker64_score(cands, 2, 64, rk, ws, probs) { Ok(k) => k, Err(_) => -1 };
     let p0 = probs[0];
     print("ranker64_n", n, "p0", probs[0], "p1", probs[1], "pnull", probs[2]);
     // The same call again on the reused workspace: the answer must not move.
```

## See also

- [Types, numbers and widths](../spec/LANGUAGE_GUIDE.md) (guide section 2)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Vectors, generics and maps](../spec/LANGUAGE_GUIDE.md) (guide section 8)
