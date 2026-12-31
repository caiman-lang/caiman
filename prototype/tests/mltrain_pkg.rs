//! Milestone 1 (`B-2380`) integration tests for `std/mltrain/`:
//! 1. Compile-time `HoldoutSplit` / `CalSplit` / `TrainSplit` firewall (`E0706` opaque, `E1401` type mismatch).
//! 2. Differential parity across AST interpreter, `--run-c`, and `--run-c --from-mir` under ASan+UBSan+LSan
//!    for all 8 trainers, exact `mlt_write_float`, `caiman-model 1` + `std.mlscore` (`max_diff == 0`), and conformal margin.
//! 3. `CAIMAN_LINT=deny` hygiene across `std/mltrain/*.cm` and zero compiler warnings.

mod common;

use common::{output_within, scaled};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_caiman-proto");

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("repo root").to_path_buf()
}

fn scratch_dir(sub: &str) -> PathBuf {
    let d = repo().join("scratch/mltrain_pkg").join(sub);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("scratch dir");
    d
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn report(o: &Output) -> String {
    format!("exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}", o.status.code(), text(&o.stdout), text(&o.stderr))
}

fn configured_cmd(args: &[&str], lint_deny: bool, with_san: bool) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    cmd.env("CAIMAN_STD_ROOT", repo().join("std"));
    if lint_deny {
        cmd.env("CAIMAN_LINT", "deny");
    }
    if with_san {
        if cfg!(target_os = "macos") {
            let llvm_clang = Path::new("/opt/homebrew/opt/llvm/bin/clang");
            let shim_dir = repo().join("tools/macos/bin");
            if llvm_clang.exists() && shim_dir.exists() {
                let cur_path = std::env::var("PATH").unwrap_or_default();
                cmd.env("PATH", format!("{}:{}", shim_dir.display(), cur_path));
            }
        }
        cmd.env("CAIMAN_CFLAGS", "-O0 -fsanitize=undefined,address -fno-sanitize-recover=all -Wall -Werror");
        cmd.env("ASAN_OPTIONS", "detect_leaks=1");
    }
    cmd
}

fn run_cmd(args: &[&str], lint_deny: bool, with_san: bool) -> Output {
    let mut cmd = configured_cmd(args, lint_deny, with_san);
    output_within(&mut cmd, scaled(180), &format!("caiman-proto {}", args.join(" "))).unwrap_or_else(|e| panic!("{e}"))
}

fn assert_no_san_or_warn(o: &Output, label: &str) {
    let err = text(&o.stderr);
    assert!(!err.contains("AddressSanitizer"), "{label}: ASan report:\n{}", report(o));
    assert!(!err.contains("LeakSanitizer"), "{label}: LSan report:\n{}", report(o));
    assert!(!err.contains("runtime error:"), "{label}: UBSan report:\n{}", report(o));
    assert!(!err.contains("warning["), "{label}: compiler warning:\n{}", report(o));
}

fn write_app_pkg(dir: &Path, main_src: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("app dir");
    std::fs::write(dir.join("caiman.toml"), "package = \"app\"\nlayer = 3\ndepends = [\"std\", \"mltrain\"]\nexposes = [\"main\"]\nshared = [\"std\"]\n").unwrap();
    let p = dir.join("main.cm");
    std::fs::write(&p, main_src).unwrap();
    p
}

#[test]
fn compile_fail_e0706_opaque_splits_cannot_be_forged_or_opened() {
    let base = scratch_dir("e0706");
    let cases: [(&str, &str); 6] = [
        ("forge_train", "import std.mltrain.splits;\npub fn main() {\n    let s = TrainSplit { rows: [0], n_rows: 1, seed: 1, tag: 1 };\n    print(split_train_len(s));\n}\n"),
        ("forge_cal", "import std.mltrain.splits;\npub fn main() {\n    let s = CalSplit { rows: [0], n_rows: 1, seed: 1, tag: 2 };\n    print(split_cal_len(s));\n}\n"),
        ("forge_holdout", "import std.mltrain.splits;\npub fn main() {\n    let s = HoldoutSplit { rows: [0], n_rows: 1, seed: 1, tag: 3 };\n    print(split_holdout_len(s));\n}\n"),
        ("read_holdout_field", "import std.mltrain.splits;\npub fn main() {\n    match split_partition(10, 60, 20, 1) {\n        Ok(b) => { let SplitBundle { train, cal, holdout } = b; print(holdout.n_rows); }\n        Err(_) => { exit(1); }\n    }\n}\n"),
        ("read_train_rows", "import std.mltrain.splits;\npub fn main() {\n    match split_partition(10, 60, 20, 1) {\n        Ok(b) => { let SplitBundle { train, cal, holdout } = b; print(vec_len(train.rows)); }\n        Err(_) => { exit(1); }\n    }\n}\n"),
        ("destructure_holdout", "import std.mltrain.splits;\npub fn main() {\n    match split_partition(10, 60, 20, 1) {\n        Ok(b) => { let SplitBundle { train, cal, holdout } = b; let HoldoutSplit { rows, n_rows, seed, tag } = holdout; print(n_rows); }\n        Err(_) => { exit(1); }\n    }\n}\n"),
    ];
    for (name, body) in cases {
        let p = write_app_pkg(&base.join(name), body);
        let out = run_cmd(&[p.to_str().unwrap()], false, false);
        assert_ne!(out.status.code(), Some(0), "{name}: expected compile failure\n{}", report(&out));
        assert!(text(&out.stderr).contains("E0706"), "{name}: expected E0706\n{}", report(&out));
    }
}

#[test]
fn compile_fail_e1401_holdout_cannot_reach_trainers_or_calibrator() {
    let base = scratch_dir("e1401");
    let hdr = "import std.mltrain.splits;\nimport std.mltrain.online_linear;\nimport std.mltrain.factor_conformal;\n";
    let calls: [(&str, &str); 14] = [
        ("ftrl_holdout", "let d = SparseData { row_ptr: [0, 1, 2, 3], col_idx: [0, 0, 0], vals: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard ftrl_train_sparse(d, holdout, FtrlCfg { l1: 0.1, l2: 0.1, alpha: 0.5, beta: 1.0, epochs: 1 });"),
        ("adagrad_dense_holdout", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard adagrad_train_dense(d, holdout, AdaGradCfg { lr: 0.1, eps: 1e-6, l2: 0.0, epochs: 1 });"),
        ("adagrad_sparse_holdout", "let d = SparseData { row_ptr: [0, 1, 2, 3], col_idx: [0, 0, 0], vals: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard adagrad_train_sparse(d, holdout, AdaGradCfg { lr: 0.1, eps: 1e-6, l2: 0.0, epochs: 1 });"),
        ("pegasos_texts_holdout", "let tx = bytes_from_str(\"abc\"); let offs: Vec[Int] = [0, 1, 2, 3]; let ys: Vec[Float] = [1.0, 1.0, -1.0]; discard pegasos_train_texts(tx, offs, ys, holdout, PegasosCfg { lambda: 0.1, epochs: 1, ngram_min: 1, ngram_max: 1, hash_dim: 4, seed: 1 });"),
        ("pegasos_dense_holdout", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, -1.0], n_rows: 3, n_features: 1 }; discard pegasos_train_dense(d, holdout, PegasosCfg { lambda: 0.1, epochs: 1, ngram_min: 1, ngram_max: 1, hash_dim: 4, seed: 1 });"),
        ("lbfgs_pt_holdout", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard lbfgs_train_pointwise(d, holdout, LbfgsCfg { l2: 0.1, max_iters: 5, history: 3, loss_kind: 0, list_k: 2 });"),
        ("lbfgs_rk_holdout", "let d = RankData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], qid: [1, 1, 1], n_rows: 3, n_features: 1 }; discard lbfgs_train_ranknet(d, holdout, LbfgsCfg { l2: 0.1, max_iters: 5, history: 3, loss_kind: 1, list_k: 2 });"),
        ("lbfgs_ln_holdout", "let d = RankData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], qid: [1, 1, 1], n_rows: 3, n_features: 1 }; discard lbfgs_train_listnet(d, holdout, LbfgsCfg { l2: 0.1, max_iters: 5, history: 3, loss_kind: 2, list_k: 2 });"),
        ("fm_holdout", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard fm_train(d, holdout, FmCfg { k_factors: 2, lr: 0.1, l2_w: 0.0, l2_v: 0.0, epochs: 1, seed: 1 });"),
        ("widedeep_holdout", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard widedeep_train(d, holdout, WideDeepCfg { hidden_dim: 2, lr: 0.1, l2: 0.0, epochs: 1, link: 1, seed: 1 });"),
        ("infonce_holdout", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [0.0, 0.0, 0.0], n_rows: 3, n_features: 1 }; discard infonce_train_quantize(d, d, holdout, InfoNceCfg { proj_dim: 2, lr: 0.1, temp: 0.2, epochs: 1, seed: 1 });"),
        ("conformal_holdout", "let s: Vec[Float] = [0.9, 0.8, 0.1]; let l: Vec[Float] = [1.0, 1.0, 0.0]; discard conformal_calibrate(s, l, holdout, 0.1);"),
        ("conformal_train", "let s: Vec[Float] = [0.9, 0.8, 0.1]; let l: Vec[Float] = [1.0, 1.0, 0.0]; discard conformal_calibrate(s, l, train, 0.1);"),
        ("trainer_cal", "let d = DenseData { x: [1.0, 1.0, -1.0], y: [1.0, 1.0, 0.0], n_rows: 3, n_features: 1 }; discard lbfgs_train_pointwise(d, cal, LbfgsCfg { l2: 0.1, max_iters: 5, history: 3, loss_kind: 0, list_k: 2 });"),
    ];
    for (name, stmt) in calls {
        let src = format!("{hdr}pub fn main() {{\n    match split_partition(3, 34, 33, 1) {{\n        Ok(b) => {{ let SplitBundle {{ train, cal, holdout }} = b; {stmt} }}\n        Err(_) => {{ exit(1); }}\n    }}\n}}\n");
        let p = write_app_pkg(&base.join(name), &src);
        let out = run_cmd(&[p.to_str().unwrap()], false, false);
        assert_ne!(out.status.code(), Some(0), "{name}: expected E1401\n{}", report(&out));
        assert!(text(&out.stderr).contains("E1401"), "{name}: expected E1401\n{}", report(&out));
    }
}

const E2E_PARITY_PROGRAM: &str = r#"import std.num;
import std.mlscore;
import std.mltrain.splits;
import std.mltrain.online_linear;
import std.mltrain.factor_conformal;

fn json_obj_framed(b: borrow Bytes): Bool {
    let n = bytes_len(b);
    n > 10 && widen(bytes_get(b, 0)) == 123 && widen(bytes_get(b, n - 1)) == 125
}

fn must_bytes(r: Result[TrainError, Bytes], tag: Str): Bytes {
    match r { Ok(b) => b, Err(_) => { print("ERR bytes", tag); exit(1); bytes_new(0) } }
}

fn must_lin(r: Result[TrainError, LinearWeights], tag: Str): LinearWeights {
    match r { Ok(m) => m, Err(_) => { print("ERR lin", tag); exit(1); LinearWeights { w: [], bias: 0.0, null_bias: 0.0, link: 0, n_features: 0, loss_kind: 0 } } }
}

fn check_mlscore_parity(m: borrow LinearWeights, xs: borrow Vec[Float], nf: Int, n_rows: Int, tag: Str) {
    let txt = must_bytes(linear_to_caiman_model(m), tag);
    let parsed = match ml_parse(txt) {
        Ok(pm) => pm,
        Err(_) => { print("ERR ml_parse", tag); exit(1); Model { hdr: [], fl: [], trees: [], nodes: [], nval: [] } }
    };
    var row: Vec[Float] = [];
    var out: Vec[Float] = [];
    var r = 0;
    while r < n_rows {
        vec_clear(row);
        var f = 0;
        while f < nf { vec_push(row, xs[r * nf + f]); f = f + 1; }
        let st = ml_score(parsed, row, out);
        if st != 0 || vec_len(out) != 1 { print("ERR ml_score", tag, st); exit(1); }
        let p_train = linear_predict_row(m, xs, r * nf);
        if p_train != out[0] { print("ERR parity", tag, r, p_train, out[0]); exit(1); }
        r = r + 1;
    }
    let jb = must_bytes(linear_to_json(m), tag);
    if !json_obj_framed(jb) { print("ERR json_framed", tag); exit(1); }
    print(tag, "parity=0", out[0]);
}

fn check_splits_and_floats() {
    match split_partition(24, 60, 20, 42) {
        Err(_) => { exit(1); }
        Ok(sb) => {
            let SplitBundle { train, cal, holdout } = sb;
            let nt = split_train_len(train);
            let nc = split_cal_len(cal);
            let nh = split_holdout_len(holdout);
            if nt + nc + nh != 24 || nt < 1 || nc < 1 || nh < 1 { exit(1); }
            var seen: Vec[Int] = [];
            var i = 0;
            while i < 24 { vec_push(seen, 0); i = i + 1; }
            i = 0;
            while i < nt { let r = split_train_row(train, i); seen[r] = seen[r] + 1; i = i + 1; }
            i = 0;
            while i < nc { let r = split_cal_row(cal, i); seen[r] = seen[r] + 1; i = i + 1; }
            i = 0;
            while i < nh { let r = split_holdout_row(holdout, i); seen[r] = seen[r] + 1; i = i + 1; }
            i = 0;
            while i < 24 { if seen[i] != 1 { print("ERR split overlap", i); exit(1); } i = i + 1; }
            print("splits_ok", nt, nc, nh);
        }
    }
    let extremes: Vec[Float] = [
        0.0, -0.0, 1.0, -1.0, 0.1, 0.3, 4503599627370495.0, 4503599627370496.0,
        4.9406564584124654e-324, 2.2250738585072014e-308, 1.7976931348623157e308
    ];
    var i = 0;
    while i < vec_len(extremes) {
        var b = bytes_new(0);
        if !mlt_write_float(b, extremes[i]) { exit(1); }
        match bytes_parse_float(b, 0, bytes_len(b)) {
            Some(v) => { if v != extremes[i] { print("ERR float rt", i); exit(1); } }
            None => { exit(1); }
        }
        i = i + 1;
    }
}

fn run_linear_models(train: borrow TrainSplit) {
    let sp = SparseData {
        row_ptr: [0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24],
        col_idx: [0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1],
        vals: [2.5, 0.01, 2.0, -0.01, 1.8, 0.02, 2.2, 0.0, 1.9, -0.02, 2.1, 0.01, -2.5, 0.01, -2.0, -0.01, -1.8, 0.02, -2.2, 0.0, -1.9, -0.02, -2.1, 0.01],
        y: [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        n_rows: 12, n_features: 2,
    };
    let dx: Vec[Float] = [2.5, 0.2, 2.0, -0.1, 1.8, 0.1, 2.2, 0.0, 1.9, -0.2, 2.1, 0.1, -2.5, 0.1, -2.0, -0.1, -1.8, 0.2, -2.2, 0.0, -1.9, -0.2, -2.1, 0.1];
    let dd = DenseData { x: dx, y: [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], n_rows: 12, n_features: 2 };
    let test_x: Vec[Float] = [2.4, 0.0, -2.4, 0.0, 0.1, 0.5];
    let mf = must_lin(ftrl_train_sparse(sp, train, FtrlCfg { l1: 0.3, l2: 0.01, alpha: 0.5, beta: 1.0, epochs: 30 }), "ftrl");
    if mf.w[1] != 0.0 || mf.w[0] <= 0.1 { print("ERR ftrl sparse", mf.w[0], mf.w[1]); exit(1); }
    check_mlscore_parity(mf, test_x, 2, 3, "ftrl");

    let ma_d = must_lin(adagrad_train_dense(dd, train, AdaGradCfg { lr: 0.5, eps: 1e-6, l2: 0.01, epochs: 30 }), "adagrad_dense");
    check_mlscore_parity(ma_d, test_x, 2, 3, "adagrad_dense");

    let ma_s = must_lin(adagrad_train_sparse(sp, train, AdaGradCfg { lr: 0.5, eps: 1e-6, l2: 0.01, epochs: 30 }), "adagrad_sparse");
    check_mlscore_parity(ma_s, test_x, 2, 3, "adagrad_sparse");

    let dx2: Vec[Float] = [2.5, 0.2, 2.0, -0.1, 1.8, 0.1, 2.2, 0.0, 1.9, -0.2, 2.1, 0.1, -2.5, 0.1, -2.0, -0.1, -1.8, 0.2, -2.2, 0.0, -1.9, -0.2, -2.1, 0.1];
    let peg_d = DenseData { x: dx2, y: [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0], n_rows: 12, n_features: 2 };
    let mp_d = must_lin(pegasos_train_dense(peg_d, train, PegasosCfg { lambda: 0.05, epochs: 40, ngram_min: 2, ngram_max: 3, hash_dim: 16, seed: 7 }), "pegasos_dense");
    if linear_predict_row(mp_d, test_x, 0) <= linear_predict_row(mp_d, test_x, 2) { exit(1); }
    check_mlscore_parity(mp_d, test_x, 2, 3, "pegasos_dense");

    let tx = bytes_from_str("alpha11111beta111111alpha22222beta222222alpha33333beta333333alpha44444alpha55555beta444444beta555555alpha66666beta666666");
    let offs: Vec[Int] = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
    let p_y: Vec[Float] = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, -1.0];
    let mp_t = must_lin(pegasos_train_texts(tx, offs, p_y, train, PegasosCfg { lambda: 0.05, epochs: 40, ngram_min: 2, ngram_max: 3, hash_dim: 24, seed: 9 }), "pegasos_text");
    var f_pos: Vec[Float] = [];
    var f_neg: Vec[Float] = [];
    discard pegasos_ngram_features(bytes_from_str("alpha11111"), 2, 3, 24, f_pos);
    discard pegasos_ngram_features(bytes_from_str("beta111111"), 2, 3, 24, f_neg);
    if linear_predict_row(mp_t, f_pos, 0) <= linear_predict_row(mp_t, f_neg, 0) { exit(1); }
    check_mlscore_parity(mp_t, f_pos, 24, 1, "pegasos_text");

    let ml_pt = must_lin(lbfgs_train_pointwise(dd, train, LbfgsCfg { l2: 0.01, max_iters: 40, history: 6, loss_kind: 0, list_k: 4 }), "lbfgs_pt");
    check_mlscore_parity(ml_pt, test_x, 2, 3, "lbfgs_pt");
}

fn run_ranking(train: borrow TrainSplit) {
    let rd = RankData {
        x: [3.0, 1.0, 1.5, 0.5, 0.2, 0.1, 2.8, 0.9, 1.2, 0.4, 0.1, 0.0, 0.0, 0.0, 0.1, 0.0, 0.2, 0.1, 2.5, 1.0, 1.0, 0.2, 0.0, 0.0],
        y: [2.0, 1.0, 0.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 2.0, 1.0, 0.0],
        qid: [1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4],
        n_rows: 12, n_features: 2,
    };
    let rtest: Vec[Float] = [3.0, 1.0, 0.1, 0.0];
    let mrk = must_lin(lbfgs_train_ranknet(rd, train, LbfgsCfg { l2: 0.01, max_iters: 40, history: 5, loss_kind: 1, list_k: 3 }), "lbfgs_ranknet");
    if linear_predict_row(mrk, rtest, 0) <= linear_predict_row(mrk, rtest, 2) { exit(1); }
    check_mlscore_parity(mrk, rtest, 2, 2, "lbfgs_ranknet");

    let mln = must_lin(lbfgs_train_listnet(rd, train, LbfgsCfg { l2: 0.01, max_iters: 40, history: 5, loss_kind: 2, list_k: 3 }), "lbfgs_listnet");
    if linear_predict_row(mln, rtest, 0) <= linear_predict_row(mln, rtest, 2) { exit(1); }
    check_mlscore_parity(mln, rtest, 2, 2, "lbfgs_listnet");
}

fn run_fm_wd(train: borrow TrainSplit) {
    let xor_d = DenseData {
        x: [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0],
        y: [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        n_rows: 12, n_features: 2,
    };
    match fm_train(xor_d, train, FmCfg { k_factors: 2, lr: 0.2, l2_w: 0.001, l2_v: 0.001, epochs: 80, seed: 7 }) {
        Err(_) => { exit(1); }
        Ok(fm) => {
            if !json_obj_framed(must_bytes(fm_to_json(fm), "fm")) { exit(1); }
            print("fm_pred", fm_predict_row(fm, [1.0, 1.0], 0), fm_predict_row(fm, [1.0, -1.0], 0));
        }
    }
    match widedeep_train(xor_d, train, WideDeepCfg { hidden_dim: 6, lr: 0.15, l2: 0.001, epochs: 120, link: 1, seed: 13 }) {
        Err(_) => { exit(1); }
        Ok(wd) => {
            if !json_obj_framed(must_bytes(widedeep_to_json(wd), "wd")) { exit(1); }
            print("wd_pred", widedeep_predict_row(wd, [1.0, 1.0], 0), widedeep_predict_row(wd, [1.0, -1.0], 0));
        }
    }
}

fn run_infonce_and_conformal(train: borrow TrainSplit, cal: borrow CalSplit, holdout: borrow HoldoutSplit) {
    let anc = DenseData { x: [1.0, 0.0, 0.0, 1.0, 1.0, 1.0, -1.0, 0.0, 0.0, -1.0, -1.0, -1.0, 0.5, 0.5, -0.5, 0.5, 0.8, 0.2, 0.2, 0.8, -0.8, -0.2, -0.2, -0.8], y: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], n_rows: 12, n_features: 2 };
    let pos = DenseData { x: [0.9, 0.1, 0.1, 0.9, 0.9, 0.9, -0.9, -0.1, -0.1, -0.9, -0.9, -0.9, 0.5, 0.4, -0.4, 0.5, 0.8, 0.1, 0.1, 0.8, -0.8, -0.1, -0.1, -0.8], y: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], n_rows: 12, n_features: 2 };
    match infonce_train_quantize(anc, pos, train, InfoNceCfg { proj_dim: 4, lr: 0.15, temp: 0.2, epochs: 30, seed: 5 }) {
        Err(_) => { exit(1); }
        Ok(qm) => {
            var qa: Vec[Int] = [];
            var qp: Vec[Int] = [];
            var qn: Vec[Int] = [];
            let sa = infonce_embed_int8(qm, [1.0, 0.0], 0, qa);
            let sp_s = infonce_embed_int8(qm, [0.9, 0.1], 0, qp);
            let sn_s = infonce_embed_int8(qm, [-1.0, 0.0], 0, qn);
            if !(sa > 0.0 && sp_s > 0.0 && sn_s > 0.0) { exit(1); }
            var d_pos = 0;
            var d_neg = 0;
            var i = 0;
            while i < 4 {
                if qa[i] < -127 || qa[i] > 127 || qp[i] < -127 || qp[i] > 127 { exit(1); }
                d_pos = d_pos + qa[i] * qp[i];
                d_neg = d_neg + qa[i] * qn[i];
                i = i + 1;
            }
            if d_pos <= d_neg { exit(1); }
            let bad_s = infonce_embed_int8(qm, [1.0], 0, qa);
            if bad_s == bad_s { exit(1); }
            if !json_obj_framed(must_bytes(infonce_to_json(qm), "infonce")) { exit(1); }
            print("infonce_ok", d_pos, d_neg);
        }
    }
    let sc12: Vec[Float] = [0.92, 0.88, 0.95, 0.91, 0.2, 0.1, 0.85, 0.9, 0.89, 0.93, 0.15, 0.87];
    let lb12: Vec[Float] = [1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0];
    match conformal_calibrate(sc12, lb12, cal, 0.1) {
        Err(_) => { exit(1); }
        Ok(th) => {
            let req_m = if 2.5 / float(th.n_bad + 1) > 0.08 { 2.5 / float(th.n_bad + 1) } else { 0.08 };
            if th.margin < req_m { exit(1); }
            if !json_obj_framed(must_bytes(conformal_to_json(th), "conformal")) { exit(1); }
            let h0 = split_holdout_row(holdout, 0);
            print("conformal_ok", th.margin, conformal_accept(th, 0.99), h0 >= 0);
        }
    }
}

pub fn main() {
    check_splits_and_floats();
    match split_partition(12, 67, 17, 19) {
        Err(_) => { exit(1); }
        Ok(sb) => {
            let SplitBundle { train, cal, holdout } = sb;
            run_linear_models(train);
            run_ranking(train);
            run_fm_wd(train);
            run_infonce_and_conformal(train, cal, holdout);
        }
    }
}
"#;

const JSON_EXPORT_VALID_PROGRAM: &str = r#"import std.json;
import std.mltrain.splits;
import std.mltrain.online_linear;
import std.mltrain.factor_conformal;

fn must_json(r: Result[TrainError, Bytes], tag: Str) {
    match r {
        Ok(b) => { if !js_valid(b) { print("ERR js_valid", tag); exit(1); } }
        Err(_) => { print("ERR bytes", tag); exit(1); }
    }
}

pub fn main() {
    match split_partition(12, 67, 17, 19) {
        Err(_) => { exit(1); }
        Ok(sb) => {
            let SplitBundle { train, cal, holdout } = sb;
            let _ = holdout;
            let dd = DenseData {
                x: [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0],
                y: [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                n_rows: 12, n_features: 2,
            };
            match adagrad_train_dense(dd, train, AdaGradCfg { lr: 0.5, eps: 1e-6, l2: 0.01, epochs: 10 }) {
                Ok(m) => { must_json(linear_to_json(m), "linear"); }
                Err(_) => { exit(1); }
            }
            match fm_train(dd, train, FmCfg { k_factors: 2, lr: 0.2, l2_w: 0.001, l2_v: 0.001, epochs: 20, seed: 7 }) {
                Ok(fm) => { must_json(fm_to_json(fm), "fm"); }
                Err(_) => { exit(1); }
            }
            match widedeep_train(dd, train, WideDeepCfg { hidden_dim: 4, lr: 0.15, l2: 0.001, epochs: 20, link: 1, seed: 13 }) {
                Ok(wd) => { must_json(widedeep_to_json(wd), "wd"); }
                Err(_) => { exit(1); }
            }
            match infonce_train_quantize(dd, dd, train, InfoNceCfg { proj_dim: 3, lr: 0.1, temp: 0.2, epochs: 10, seed: 5 }) {
                Ok(qm) => { must_json(infonce_to_json(qm), "infonce"); }
                Err(_) => { exit(1); }
            }
            match conformal_calibrate([0.9, 0.8, 0.95, 0.9, 0.2, 0.1, 0.85, 0.9, 0.89, 0.93, 0.15, 0.87], [1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0], cal, 0.1) {
                Ok(th) => { must_json(conformal_to_json(th), "conformal"); }
                Err(_) => { exit(1); }
            }
            print("json_exports_valid");
        }
    }
}
"#;

#[test]
fn differential_all_models_and_mlscore_exact_parity_interp_and_mir_c_sanitized() {
    let dir = scratch_dir("e2e_parity");
    let main_path = write_app_pkg(&dir.join("app"), E2E_PARITY_PROGRAM);
    let m = main_path.to_str().unwrap();

    let o_interp = run_cmd(&[m], true, false);
    assert_eq!(o_interp.status.code(), Some(0), "interp failed:\n{}", report(&o_interp));
    assert_no_san_or_warn(&o_interp, "interp");

    let o_c = run_cmd(&["--run-c", m], true, true);
    assert_eq!(o_c.status.code(), Some(0), "--run-c failed:\n{}", report(&o_c));
    assert_no_san_or_warn(&o_c, "--run-c");

    let o_mir = run_cmd(&["--run-c", "--from-mir", m], true, true);
    assert_eq!(o_mir.status.code(), Some(0), "--run-c --from-mir failed:\n{}", report(&o_mir));
    assert_no_san_or_warn(&o_mir, "--run-c --from-mir");

    let s_interp = text(&o_interp.stdout);
    let s_c = text(&o_c.stdout);
    let s_mir = text(&o_mir.stdout);
    assert_eq!(s_interp, s_c, "interp vs --run-c output mismatch:\ninterp:\n{s_interp}\n--run-c:\n{s_c}");
    assert_eq!(s_interp, s_mir, "interp vs --run-c --from-mir output mismatch:\ninterp:\n{s_interp}\n--from-mir:\n{s_mir}");
    assert!(s_interp.contains("ftrl parity=0"));
    assert!(s_interp.contains("lbfgs_listnet parity=0"));
    assert!(s_interp.contains("conformal_ok"));

    let jp = write_app_pkg(&dir.join("json_app"), JSON_EXPORT_VALID_PROGRAM);
    let jm = jp.to_str().unwrap();
    let j_interp = run_cmd(&[jm], true, false);
    assert_eq!(j_interp.status.code(), Some(0), "json interp failed:\n{}", report(&j_interp));
    assert_no_san_or_warn(&j_interp, "json interp");
    let j_mir = run_cmd(&["--run-c", "--from-mir", jm], true, true);
    assert_eq!(j_mir.status.code(), Some(0), "json --from-mir failed:\n{}", report(&j_mir));
    assert_no_san_or_warn(&j_mir, "json --from-mir");
    assert_eq!(text(&j_interp.stdout), text(&j_mir.stdout));
    assert!(text(&j_interp.stdout).contains("json_exports_valid"));
}

#[test]
fn conformal_margin_floor_holds_across_bad_counts() {
    let dir = scratch_dir("conformal_floor");
    let src = r#"import std.mltrain.splits;
import std.mltrain.factor_conformal;

pub fn main() {
    match split_partition(60, 10, 80, 7) {
        Err(_) => { exit(1); }
        Ok(sb) => {
            let SplitBundle { train, cal, holdout } = sb;
            var sc_zero: Vec[Float] = [];
            var lb_zero: Vec[Float] = [];
            var sc_many: Vec[Float] = [];
            var lb_many: Vec[Float] = [];
            var i = 0;
            while i < 60 {
                vec_push(sc_zero, 0.9);
                vec_push(lb_zero, 1.0);
                vec_push(sc_many, if i % 2 == 0 { 0.9 } else { 0.1 });
                vec_push(lb_many, if i % 2 == 0 { 1.0 } else { 0.0 });
                i = i + 1;
            }
            let th0 = match conformal_calibrate(sc_zero, lb_zero, cal, 0.1) { Ok(t) => t, Err(_) => { exit(1); ConformalThreshold { alpha: 0.0, qhat: 0.0, margin: 0.0, n_cal: 0, n_bad: 0 } } };
            let thm = match conformal_calibrate(sc_many, lb_many, cal, 0.1) { Ok(t) => t, Err(_) => { exit(1); ConformalThreshold { alpha: 0.0, qhat: 0.0, margin: 0.0, n_cal: 0, n_bad: 0 } } };
            if th0.n_bad != 0 || th0.margin < 2.5 { exit(1); }
            if thm.n_bad < 20 || thm.margin < 0.08 { exit(1); }
            print("margin_zero", th0.margin, "margin_many", thm.margin);
        }
    }
}
"#;
    let p = write_app_pkg(&dir.join("app"), src);
    let m = p.to_str().unwrap();
    let o_i = run_cmd(&[m], true, false);
    let o_m = run_cmd(&["--run-c", "--from-mir", m], true, true);
    assert_eq!(o_i.status.code(), Some(0), "{}", report(&o_i));
    assert_eq!(o_m.status.code(), Some(0), "{}", report(&o_m));
    assert_no_san_or_warn(&o_m, "conformal_floor");
    assert_eq!(text(&o_i.stdout), text(&o_m.stdout));
}

#[test]
fn std_mltrain_unit_tests_and_emit_c_lint_deny_pass() {
    let dir = scratch_dir("lint_emit");
    let p = write_app_pkg(&dir.join("app"), E2E_PARITY_PROGRAM);
    let c_out = dir.join("e2e.c");
    let emit = run_cmd(&["--emit-c", p.to_str().unwrap(), "-o", c_out.to_str().unwrap()], true, false);
    assert_eq!(emit.status.code(), Some(0), "--emit-c --lint-deny failed:\n{}", report(&emit));
    assert_no_san_or_warn(&emit, "--emit-c");

    for file in ["std/mltrain/splits.cm", "std/mltrain/online_linear.cm", "std/mltrain/factor_conformal.cm"] {
        let abs = repo().join(file);
        let t = run_cmd(&["test", abs.to_str().unwrap()], true, true);
        assert_eq!(t.status.code(), Some(0), "caiman-proto test {file} failed:\n{}", report(&t));
        assert_no_san_or_warn(&t, file);
    }
}
